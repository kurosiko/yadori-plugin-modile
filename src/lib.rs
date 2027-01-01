mod api;
pub mod html;
pub mod moodle;
pub mod tools;

use yadori_plugin_sdk::{CallContext, CallResult, ToolDef, ToolError, ToolHandler, export_plugin};

#[cfg(target_arch = "wasm32")]
struct WasiMoodleHttp;

#[cfg(target_arch = "wasm32")]
impl moodle::MoodleHttp for WasiMoodleHttp {
    fn post_form(&self, url: &str, form: &[(String, String)]) -> Result<(u16, Vec<u8>), String> {
        let encoded = moodle::encode_form(form);
        let headers = [("content-type", "application/x-www-form-urlencoded")];
        let resp =
            yadori_plugin_sdk::http::request("POST", url, &headers, Some(encoded.as_bytes()))?;
        Ok((resp.status, resp.body))
    }

    fn get_bytes(&self, url: &str) -> Result<moodle::HttpGetResponse, String> {
        let resp = yadori_plugin_sdk::http::request("GET", url, &[], None)?;
        Ok((resp.status, resp.headers, resp.body))
    }
}

#[cfg(target_arch = "wasm32")]
fn load_slot_credentials(slot: moodle::SiteSlot) -> moodle::MoodleCredentials {
    let (tok_key, user_key, pass_key) = slot.secret_keys();
    moodle::MoodleCredentials {
        token: yadori_plugin_sdk::secrets::get(tok_key),
        username: yadori_plugin_sdk::secrets::get(user_key),
        password: yadori_plugin_sdk::secrets::get(pass_key),
    }
}

pub struct ModilePlugin;

impl ToolHandler for ModilePlugin {
    fn list_tools() -> Vec<ToolDef> {
        tools::list_tools()
    }

    fn call_tool(
        name: String,
        arguments: String,
        _ctx: CallContext,
    ) -> Result<CallResult, ToolError> {
        #[cfg(target_arch = "wasm32")]
        {
            let raw_cfg = yadori_plugin_sdk::config::get();
            let config: moodle::ModileMultiConfig =
                serde_json::from_str(&raw_cfg).map_err(|_| {
                    ToolError::NotConfigured(
                        "configure at least one Moodle site base_url in plugin configuration"
                            .into(),
                    )
                })?;
            let http = WasiMoodleHttp;
            tools::dispatch_multi_site_tool(
                &name,
                &arguments,
                &config,
                load_slot_credentials,
                &http,
            )
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = (name, arguments);
            Err(ToolError::Internal(
                "host stub: use modile::tools::dispatch_multi_site_tool in native unit tests"
                    .into(),
            ))
        }
    }
}

export_plugin!(ModilePlugin);

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};

    use serde_json::{Value, json};
    use yadori_plugin_sdk::Content;

    use super::moodle::{
        ModileConfig, ModileMultiConfig, MoodleCredentials, MoodleError, MoodleHttp,
        SiteEntryConfig, SiteSlot, call_function, encode_form, resolve_token,
    };
    use super::tools::{
        dispatch_multi_site_tool, dispatch_tool, dispatch_tool_with_recovery, list_tools,
    };

    type FormPairs = Vec<(String, String)>;
    type MockResponder = Box<dyn Fn(&str, &[(String, String)]) -> Result<(u16, Vec<u8>), String>>;
    type MockGetResponder = Box<dyn Fn(&str) -> Result<super::moodle::HttpGetResponse, String>>;

    struct MockHttp {
        calls: RefCell<Vec<(String, FormPairs)>>,
        get_calls: RefCell<Vec<String>>,
        responder: MockResponder,
        get_responder: MockGetResponder,
    }

    impl MockHttp {
        fn new<F>(f: F) -> Self
        where
            F: Fn(&str, &[(String, String)]) -> Result<(u16, Vec<u8>), String> + 'static,
        {
            Self {
                calls: RefCell::new(Vec::new()),
                get_calls: RefCell::new(Vec::new()),
                responder: Box::new(f),
                get_responder: Box::new(|url| Err(format!("unexpected GET: {url}"))),
            }
        }

        fn with_get<F, G>(post: F, get: G) -> Self
        where
            F: Fn(&str, &[(String, String)]) -> Result<(u16, Vec<u8>), String> + 'static,
            G: Fn(&str) -> Result<super::moodle::HttpGetResponse, String> + 'static,
        {
            Self {
                calls: RefCell::new(Vec::new()),
                get_calls: RefCell::new(Vec::new()),
                responder: Box::new(post),
                get_responder: Box::new(get),
            }
        }
    }

    impl MoodleHttp for MockHttp {
        fn post_form(
            &self,
            url: &str,
            form: &[(String, String)],
        ) -> Result<(u16, Vec<u8>), String> {
            self.calls
                .borrow_mut()
                .push((url.to_string(), form.to_vec()));
            (self.responder)(url, form)
        }

        fn get_bytes(&self, url: &str) -> Result<super::moodle::HttpGetResponse, String> {
            self.get_calls.borrow_mut().push(url.to_string());
            (self.get_responder)(url)
        }
    }

    fn cfg() -> ModileConfig {
        ModileConfig {
            base_url: "https://moodle.example.edu/".into(),
            service: None,
        }
    }

    fn extract_text(res: &yadori_plugin_sdk::CallResult) -> &str {
        match &res.content[0] {
            Content::Text(s) => s,
            _ => panic!("expected text result"),
        }
    }

    #[test]
    fn manifest_matches_runtime_tools_secrets_and_write_ask_defaults() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        let manifest_tools = manifest["tools"].as_array().unwrap();
        let runtime_tools = list_tools();
        assert_eq!(runtime_tools.len(), 812);
        assert_eq!(manifest_tools.len(), 812);

        let manifest_names: BTreeSet<&str> = manifest_tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        let runtime_names: BTreeSet<&str> = runtime_tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(manifest_names, runtime_names);

        let read_count = runtime_tools
            .iter()
            .filter(|t| t.annotations.read_only)
            .count();
        let write_count = runtime_tools
            .iter()
            .filter(|t| !t.annotations.read_only)
            .count();
        assert_eq!(read_count, 352);
        assert_eq!(write_count, 460);

        // Validate tool naming invariants and site / all_sites schema props.
        for tool in &runtime_tools {
            assert!(
                !tool.name.is_empty() && tool.name.len() <= 39,
                "invalid tool len: {}",
                tool.name
            );
            assert!(
                format!("modile__{}", tool.name).len() <= 64,
                "public tool too long: {}",
                tool.name
            );
            assert!(
                tool.name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                "invalid chars in {}",
                tool.name
            );
            assert!(
                tool.name.as_bytes()[0].is_ascii_lowercase() && !tool.name.contains("__"),
                "invalid format in {}",
                tool.name
            );
            let schema: Value = serde_json::from_str(&tool.input_schema).unwrap();
            if tool.name == "list_sites" {
                assert!(!tool.annotations.open_world);
            } else {
                assert_eq!(schema["properties"]["site"]["type"], "string");
            }
            if tool.name == "list_upcoming_deadlines" {
                assert_eq!(schema["properties"]["all_sites"]["type"], "boolean");
            }
        }

        // All 12 slot-scoped secrets must be declared and optional.
        let secrets = manifest["secrets"].as_array().unwrap();
        assert_eq!(secrets.len(), 12);
        let declared_keys: BTreeSet<&str> = secrets
            .iter()
            .map(|s| {
                assert_eq!(s["required"], false);
                s["key"].as_str().unwrap()
            })
            .collect();
        for slot in [
            SiteSlot::Primary,
            SiteSlot::Site2,
            SiteSlot::Site3,
            SiteSlot::Site4,
        ] {
            let (t, u, p) = slot.secret_keys();
            assert!(declared_keys.contains(t));
            assert!(declared_keys.contains(u));
            assert!(declared_keys.contains(p));
        }

        assert_eq!(manifest["permissions"]["notifications"], false);
        for t in manifest_tools {
            let is_read = t["annotations"]["readOnlyHint"].as_bool().unwrap();
            let expected = if is_read { "allow" } else { "ask" };
            assert_eq!(t["default_policy"].as_str().unwrap(), expected);
        }
    }

    #[test]
    fn legacy_single_site_config_remains_compatible() {
        let multi: ModileMultiConfig =
            serde_json::from_str(r#"{"base_url":"https://moodle.example.edu"}"#).unwrap();
        let resolved = multi.resolve_site(None).unwrap();
        assert_eq!(resolved.slot, SiteSlot::Primary);
        assert_eq!(resolved.host().unwrap(), "moodle.example.edu");
        assert_eq!(resolved.config.service_shortname(), "moodle_mobile_app");
    }

    #[test]
    fn multi_site_routing_list_sites_and_secret_isolation() {
        let multi = ModileMultiConfig {
            default_site: Some("lab".into()),
            site_label: Some("main-uni".into()),
            base_url: Some("https://moodle-a.example.edu/".into()),
            service: None,
            site_2: Some(SiteEntryConfig {
                alias: Some("lab".into()),
                base_url: "https://moodle-b.example.edu/moodle".into(),
                service: Some("custom_ws".into()),
            }),
            site_3: None,
            site_4: None,
        };

        let secret_tok_a = "TOKEN_A_SENTINEL_111";
        let secret_tok_b = "TOKEN_B_SENTINEL_222";
        let secret_pass_b = "PASS_B_SENTINEL_333";

        let creds_map = BTreeMap::from([
            (
                SiteSlot::Primary,
                MoodleCredentials {
                    token: Some(secret_tok_a.into()),
                    username: None,
                    password: None,
                },
            ),
            (
                SiteSlot::Site2,
                MoodleCredentials {
                    token: Some(secret_tok_b.into()),
                    username: Some("student-b".into()),
                    password: Some(secret_pass_b.into()),
                },
            ),
        ]);
        let creds_for = |slot: SiteSlot| {
            creds_map.get(&slot).cloned().unwrap_or(MoodleCredentials {
                token: None,
                username: None,
                password: None,
            })
        };

        let http = MockHttp::new(|url, form| {
            let tok = form
                .iter()
                .find(|(k, _)| k == "wstoken")
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            if url.starts_with("https://moodle-a.example.edu/") {
                assert_eq!(tok, "TOKEN_A_SENTINEL_111");
                Ok((200, json!({ "site": "A" }).to_string().into_bytes()))
            } else if url.starts_with("https://moodle-b.example.edu/moodle/") {
                assert_eq!(tok, "TOKEN_B_SENTINEL_222");
                Ok((200, json!({ "site": "B" }).to_string().into_bytes()))
            } else {
                Err(format!("unexpected url: {url}"))
            }
        });

        // 1. list_sites never leaks secrets or URL paths and performs 0 HTTP calls.
        let listed =
            dispatch_multi_site_tool("list_sites", "{}", &multi, creds_for, &http).unwrap();
        let listed_text = extract_text(&listed);
        assert!(!listed_text.contains(secret_tok_a));
        assert!(!listed_text.contains(secret_tok_b));
        assert!(!listed_text.contains(secret_pass_b));
        assert!(!listed_text.contains("/moodle"));
        let listed_json: Value = serde_json::from_str(listed_text).unwrap();
        assert_eq!(listed_json["default_site"], "lab");
        assert_eq!(listed_json["sites"][0]["slot"], "primary");
        assert_eq!(listed_json["sites"][0]["alias"], "main-uni");
        assert_eq!(listed_json["sites"][0]["host"], "moodle-a.example.edu");
        assert_eq!(listed_json["sites"][0]["auth_mode"], "token");
        assert_eq!(listed_json["sites"][0]["is_default"], false);
        assert_eq!(listed_json["sites"][1]["slot"], "site_2");
        assert_eq!(listed_json["sites"][1]["alias"], "lab");
        assert_eq!(listed_json["sites"][1]["host"], "moodle-b.example.edu");
        assert_eq!(listed_json["sites"][1]["service"], "custom_ws");
        assert_eq!(listed_json["sites"][1]["auth_mode"], "token+password");
        assert_eq!(listed_json["sites"][1]["is_default"], true);
        assert_eq!(http.calls.borrow().len(), 0);

        // 2. No `site` arg -> routes to default_site ("lab" = site_2).
        let res_def =
            dispatch_multi_site_tool("get_site_info", "{}", &multi, creds_for, &http).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(extract_text(&res_def)).unwrap()["site"],
            "B"
        );

        // 3. Explicit alias "MAIN-UNI" (case-insensitive) -> routes to site A with token A only.
        let res_a = dispatch_multi_site_tool(
            "get_site_info",
            r#"{"site":"MAIN-UNI"}"#,
            &multi,
            creds_for,
            &http,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(extract_text(&res_a)).unwrap()["site"],
            "A"
        );

        // 4. Slot name "site_1" synonym routes to primary; "site_2" routes to site B.
        let res_s1 = dispatch_multi_site_tool(
            "get_site_info",
            r#"{"site":"site_1"}"#,
            &multi,
            creds_for,
            &http,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(extract_text(&res_s1)).unwrap()["site"],
            "A"
        );

        // 5. Unknown site fails before HTTP and lists aliases without URLs/secrets.
        let err = dispatch_multi_site_tool(
            "get_site_info",
            r#"{"site":"unknown-uni"}"#,
            &multi,
            creds_for,
            &http,
        )
        .unwrap_err();
        let err_msg = format!("{err:?}");
        assert!(err_msg.contains("main-uni"));
        assert!(err_msg.contains("lab"));
        assert!(!err_msg.contains("moodle-a.example.edu"));
        assert!(!err_msg.contains(secret_tok_a));
        assert_eq!(http.calls.borrow().len(), 3);
    }

    #[test]
    fn duplicate_and_reserved_site_aliases_are_rejected() {
        let dup = ModileMultiConfig {
            site_label: Some("uni".into()),
            base_url: Some("https://moodle-a.example.edu".into()),
            site_2: Some(SiteEntryConfig {
                alias: Some("UNI".into()),
                base_url: "https://moodle-b.example.edu".into(),
                service: None,
            }),
            ..Default::default()
        };
        assert!(dup.configured_sites().is_err());

        let reserved = ModileMultiConfig {
            base_url: Some("https://moodle-a.example.edu".into()),
            site_2: Some(SiteEntryConfig {
                alias: Some("primary".into()),
                base_url: "https://moodle-b.example.edu".into(),
                service: None,
            }),
            ..Default::default()
        };
        assert!(reserved.configured_sites().is_err());

        let empty = ModileMultiConfig::default();
        assert!(matches!(
            empty.configured_sites(),
            Err(MoodleError::NotConfigured(_))
        ));
    }

    #[test]
    fn form_encoding_and_url_validation() {
        let encoded = encode_form(&[
            ("a[0]".into(), "hello world".into()),
            ("b".into(), "x+y/z=1".into()),
        ]);
        assert_eq!(encoded, "a%5B0%5D=hello%20world&b=x%2By%2Fz%3D1");

        assert!(
            ModileConfig {
                base_url: "http://moodle.example.edu".into(),
                service: None
            }
            .normalized_base_url()
            .is_err()
        );
        assert!(
            ModileConfig {
                base_url: "https://user:pass@moodle.example.edu".into(),
                service: None
            }
            .normalized_base_url()
            .is_err()
        );
        assert!(
            ModileConfig {
                base_url: "https://moodle.example.edu?foo=bar".into(),
                service: None
            }
            .normalized_base_url()
            .is_err()
        );
        assert_eq!(
            cfg().normalized_base_url().unwrap(),
            "https://moodle.example.edu"
        );
        assert_eq!(cfg().host().unwrap(), "moodle.example.edu");
    }

    #[test]
    fn errors_and_exceptions_never_leak_secrets() {
        let secret = "SECRET_MOODLE_TOKEN_98765";
        let http_err = MockHttp::new(|_, _| {
            Err("connection failed while sending SECRET_MOODLE_TOKEN_98765".into())
        });
        let err = call_function(
            &cfg(),
            secret,
            "core_webservice_get_site_info",
            vec![],
            &http_err,
        )
        .unwrap_err();
        assert!(!err.to_string().contains(secret));

        let moodle_err = MockHttp::new(|_, _| {
            Ok((
                200,
                json!({
                    "exception": "webservice_access_exception",
                    "errorcode": "invalidtoken",
                    "message": "Invalid token SECRET_MOODLE_TOKEN_98765"
                })
                .to_string()
                .into_bytes(),
            ))
        });
        let err = call_function(
            &cfg(),
            secret,
            "core_webservice_get_site_info",
            vec![],
            &moodle_err,
        )
        .unwrap_err();
        assert!(
            matches!(err, MoodleError::Moodle { ref code, ref exception } if code == "invalidtoken" && exception.as_deref() == Some("webservice_access_exception"))
        );
        assert!(!err.to_string().contains(secret));
    }

    #[test]
    fn login_token_exchange_is_memory_only() {
        let http = MockHttp::new(|url, form| {
            assert_eq!(url, "https://moodle.example.edu/login/token.php");
            assert!(
                form.iter()
                    .any(|(k, v)| k == "service" && v == "moodle_mobile_app")
            );
            Ok((
                200,
                json!({ "token": "ephemeral-tok" }).to_string().into_bytes(),
            ))
        });
        let creds = MoodleCredentials {
            token: None,
            username: Some("student".into()),
            password: Some("pw".into()),
        };
        assert_eq!(
            resolve_token(&cfg(), &creds, &http).unwrap(),
            "ephemeral-tok"
        );
        assert_eq!(http.calls.borrow().len(), 1);
    }

    #[test]
    fn every_api_has_a_unique_fixed_target_and_typed_arguments() {
        fn example(schema: &Value) -> Value {
            match schema["type"].as_str().unwrap() {
                "object" => Value::Object(
                    schema["properties"]
                        .as_object()
                        .unwrap()
                        .iter()
                        .map(|(name, spec)| (name.clone(), example(spec)))
                        .collect(),
                ),
                "array" => json!([example(&schema["items"])]),
                "boolean" => json!(true),
                "integer" => json!(42),
                "number" => json!(1.25),
                "string" => json!("example"),
                _ => panic!("unknown schema type"),
            }
        }
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        let mut targets = BTreeSet::new();
        assert_eq!(crate::api::APIS.len(), 760);
        for (api, entry) in crate::api::APIS
            .iter()
            .zip(manifest["tools"].as_array().unwrap().iter().skip(52))
        {
            assert!(targets.insert(api.function));
            assert_eq!(entry["name"], api.name);
            assert_eq!(entry["title"], api.function);
            assert_eq!(entry["annotations"]["readOnlyHint"], api.read);
            assert_eq!(entry["annotations"]["destructiveHint"], !api.read);
            assert!(api.schema.len() <= 16_384);
            let schema: Value = serde_json::from_str(api.schema).unwrap();
            let args = example(&schema);
            let http = MockHttp::new(move |_, form| {
                let targets: Vec<_> = form
                    .iter()
                    .filter(|(k, _)| k == "wsfunction")
                    .map(|(_, v)| v.as_str())
                    .collect();
                assert_eq!(targets, [api.function]);
                assert!(!form.iter().any(|(k, _)| k == "site"));
                Ok((200, b"null".to_vec()))
            });
            dispatch_tool(api.name, &args.to_string(), &cfg(), "MOCK_TOKEN", &http).unwrap();
            assert_eq!(http.calls.borrow().len(), 1);
        }
    }

    #[test]
    fn dedicated_tools_validate_nested_input_and_reject_overrides() {
        let http = MockHttp::new(|_, form| {
            assert!(form.contains(&("messages[0][touserid]".into(), "8".into())));
            assert!(form.contains(&("messages[0][text]".into(), "日本語 & +".into())));
            Ok((200, br#"{"url":"?token=MOCK_TOKEN"}"#.to_vec()))
        });
        let tool = "core_message_send_instant_messages";
        for invalid in [
            json!({}),
            json!({"messages":[{"touserid":8}]}),
            json!({"messages":[{"touserid":"8","text":"ok"}]}),
            json!({"messages":[],"wsfunction":"core_user_delete_users"}),
            json!({"messages":[],"wstoken":"other"}),
            json!({"messages":[{"touserid":8,"text":"ok","x][y":1}]}),
        ] {
            assert!(matches!(
                dispatch_tool(tool, &invalid.to_string(), &cfg(), "MOCK_TOKEN", &http),
                Err(yadori_plugin_sdk::ToolError::InvalidInput(_))
            ));
        }
        assert!(dispatch_tool("call_moodle_function", "{}", &cfg(), "MOCK_TOKEN", &http).is_err());
        assert!(http.calls.borrow().is_empty());
        let result = dispatch_tool(
            tool,
            r#"{"messages":[{"touserid":8,"text":"日本語 & +"}]}"#,
            &cfg(),
            "MOCK_TOKEN",
            &http,
        )
        .unwrap();
        assert!(!extract_text(&result).contains("MOCK_TOKEN"));
    }

    #[test]
    fn capabilities_map_only_advertised_functions_to_dedicated_tools() {
        let http = MockHttp::new(|_, _| {
            Ok((
                200,
                json!({"functions":[
                    {"name":"core_course_get_enrolled_courses_by_timeline_classification"},
                    {"name":"local_custom_unregistered"}
                ]})
                .to_string()
                .into_bytes(),
            ))
        });
        let result = dispatch_tool(
            "get_capabilities",
            r#"{"include_functions":true}"#,
            &cfg(),
            "TOKEN",
            &http,
        )
        .unwrap();
        let caps: Value = serde_json::from_str(extract_text(&result)).unwrap();
        assert_eq!(
            caps["api_tools"],
            json!({"core_course_get_enrolled_courses_by_timeline_classification":"course_get_enrolled_by_timeline"})
        );
        assert_eq!(caps["functions"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn all_51_moodle_tools_dispatch_expected_wsfunctions() {
        let http = MockHttp::with_get(
            |url, form| {
                assert_eq!(url, "https://moodle.example.edu/webservice/rest/server.php");
                let wsfn = form
                    .iter()
                    .find(|(k, _)| k == "wsfunction")
                    .map(|(_, v)| v.as_str())
                    .unwrap();
                let payload = match wsfn {
                    "core_webservice_get_site_info" => json!({
                        "sitename": "Demo Moodle",
                        "userid": 7,
                        "fullname": "Student",
                        "lang": "ja",
                        "functions": [
                            { "name": "mod_assign_get_assignments" },
                            { "name": "mod_quiz_get_quizzes_by_courses" },
                            { "name": "mod_quiz_view_quiz" },
                            { "name": "mod_quiz_start_attempt" },
                            { "name": "mod_quiz_get_attempt_data" },
                            { "name": "mod_quiz_process_attempt" },
                            { "name": "mod_quiz_get_attempt_summary" },
                            { "name": "mod_feedback_launch_feedback" },
                            { "name": "mod_feedback_get_page_items" },
                            { "name": "mod_feedback_process_page" },
                            { "name": "mod_choice_get_choice_options" },
                            { "name": "mod_choice_submit_choice_response" },
                            { "name": "mod_forum_get_forums_by_courses" },
                            { "name": "core_calendar_get_action_events_by_timesort" },
                            { "name": "core_completion_get_activities_completion_status" },
                            { "name": "message_popup_get_popup_notifications" },
                            { "name": "core_message_get_conversations" },
                            { "name": "core_course_get_enrolled_courses_by_timeline" },
                            { "name": "core_grades_get_grades" },
                            { "name": "gradereport_user_get_grade_items" }
                        ]
                    }),
                    "core_enrol_get_users_courses" => json!([
                        { "id": 101, "fullname": "Systems 101", "shortname": "SYS101" }
                    ]),
                    "core_course_get_contents" => json!([
                        {
                            "name": "Week 1",
                            "summary": "<p>Intro</p>",
                            "modules": [
                                {
                                    "id": 10,
                                    "name": "Notes",
                                    "modname": "resource",
                                    "url": "https://moodle.example.edu/mod/resource/10?token=tok-1",
                                    "contents": [
                                        {
                                            "filename": "notes.txt",
                                            "mimetype": "text/plain",
                                            "filesize": 12,
                                            "fileurl": "https://moodle.example.edu/webservice/pluginfile.php/1/notes.txt?forcedownload=1"
                                        }
                                    ]
                                },
                                { "id": 11, "name": "Quiz 1", "modname": "quiz" },
                                { "id": 12, "instance": 77, "name": "Legacy Survey", "modname": "survey", "description": "<p>Old</p>", "url": "https://moodle.example.edu/mod/survey/view.php?id=12" }
                            ]
                        }
                    ]),
                    "mod_assign_get_assignments" => json!({ "courses": [] }),
                    "mod_assign_get_submission_status" => {
                        json!({ "lastattempt": { "submission": { "status": "draft", "plugins": [] } } })
                    }
                    "mod_quiz_get_quizzes_by_courses" => {
                        json!({ "quizzes": [{ "id": 301, "course": 101, "coursemodule": 11, "name": "Quiz 1", "timeclose": 2000 }] })
                    }
                    "mod_quiz_get_user_attempts" => json!({ "attempts": [] }),
                    "mod_quiz_get_attempt_data" => {
                        json!({ "attempt": { "id": 401, "quiz": 301, "state": "inprogress" }, "nextpage": -1, "questions": [] })
                    }
                    "mod_quiz_get_attempt_summary" => json!({ "questions": [] }),
                    "mod_feedback_get_feedbacks_by_courses" => json!({ "feedbacks": [] }),
                    "mod_feedback_get_page_items" => {
                        json!({ "items": [], "hasprevpage": false, "hasnextpage": false })
                    }
                    "mod_choice_get_choices_by_courses" => json!({ "choices": [] }),
                    "mod_forum_get_forum_discussion_posts" => {
                        json!({ "posts": [{ "id": 1, "message": "<p>Hi</p>" }] })
                    }
                    _ => json!({ "wsfunction": wsfn, "ok": true }),
                };
                Ok((200, payload.to_string().into_bytes()))
            },
            |_url| {
                Ok((
                    200,
                    vec![("content-type".into(), "text/plain; charset=utf-8".into())],
                    b"hello notes!".to_vec(),
                ))
            },
        );

        let cases = vec![
            ("get_site_info", "{}"),
            ("get_capabilities", "{}"),
            ("list_courses", r#"{"user_id":7}"#),
            (
                "get_timeline_courses",
                r#"{"classification":"inprogress","offset":0}"#,
            ),
            ("get_courses_by_field", r#"{"field":"id","value":"101"}"#),
            ("get_course_contents", r#"{"course_id":101}"#),
            ("list_course_materials", r#"{"course_id":101}"#),
            ("get_course_material_content", r#"{"course_id":101}"#),
            (
                "search_course_contents",
                r#"{"query":"notes","course_ids":[101]}"#,
            ),
            ("get_enrolled_users", r#"{"course_id":101}"#),
            ("get_users_by_field", r#"{"field":"id","values":["7"]}"#),
            ("list_activities", r#"{"course_ids":[101]}"#),
            ("list_upcoming_deadlines", r#"{"course_ids":[101]}"#),
            ("list_calendar_events", r#"{"mode":"action","limit":10}"#),
            ("get_course_completion", r#"{"course_id":101}"#),
            ("list_legacy_surveys", r#"{"course_id":101}"#),
            ("list_assignments", r#"{"course_ids":[101]}"#),
            ("get_assignment_status", r#"{"assignment_id":201}"#),
            ("list_submission_files", r#"{"assignment_id":201}"#),
            ("get_grades", r#"{"course_id":101,"user_ids":[7]}"#),
            ("get_grade_items", r#"{"course_id":101}"#),
            ("get_grades_overview", "{}"),
            ("list_quizzes", r#"{"course_ids":[101]}"#),
            ("get_quiz_access_info", r#"{"quiz_id":301}"#),
            (
                "inspect_quiz",
                r#"{"quiz_id":301,"course_id":101,"user_id":7}"#,
            ),
            ("list_quiz_attempts", r#"{"quiz_id":301,"user_id":7}"#),
            ("get_quiz_attempt_data", r#"{"attempt_id":401,"page":0}"#),
            ("get_quiz_attempt_summary", r#"{"attempt_id":401}"#),
            ("get_quiz_attempt_review", r#"{"attempt_id":401}"#),
            ("list_feedbacks", r#"{"course_ids":[101]}"#),
            (
                "get_feedback_access_info",
                r#"{"feedback_id":601,"course_id":101}"#,
            ),
            (
                "get_feedback_page",
                r#"{"feedback_id":601,"course_id":101,"page":0}"#,
            ),
            ("list_choices", r#"{"course_ids":[101]}"#),
            ("get_choice_options", r#"{"choice_id":501}"#),
            ("list_forums", r#"{"course_ids":[101]}"#),
            (
                "list_forum_discussions",
                r#"{"forum_id":801,"page":0,"per_page":10}"#,
            ),
            ("get_forum_discussion_posts", r#"{"discussion_id":901}"#),
            ("list_notifications", r#"{"limit":10}"#),
            ("list_messages", r#"{"limit_num":10}"#),
            (
                "save_assignment_draft",
                r#"{"assignment_id":201,"online_text":"draft"}"#,
            ),
            (
                "submit_assignment",
                r#"{"assignment_id":201,"accept_submission_statement":true}"#,
            ),
            (
                "upload_assignment_file",
                r#"{"filename":"a.txt","filecontent_base64":"aGVsbG8="}"#,
            ),
            (
                "save_assignment_grade",
                r#"{"assignment_id":201,"user_id":7,"grade":95.5,"comment":"Good"}"#,
            ),
            ("view_quiz", r#"{"quiz_id":301}"#),
            ("start_quiz_attempt", r#"{"quiz_id":301}"#),
            (
                "save_quiz_answers",
                r#"{"attempt_id":401,"data":[{"name":"q1","value":"A"}]}"#,
            ),
            (
                "finish_quiz_attempt",
                r#"{"attempt_id":401,"finish_attempt":true}"#,
            ),
            ("start_feedback", r#"{"feedback_id":601,"course_id":101}"#),
            (
                "submit_feedback_page",
                r#"{"feedback_id":601,"course_id":101,"page":0,"responses":[{"name":"r1","value":"yes"}]}"#,
            ),
            ("submit_choice", r#"{"choice_id":501,"option_ids":[1]}"#),
            ("send_message", r#"{"to_user_id":8,"text":"Hello"}"#),
        ];
        assert_eq!(cases.len(), 51);

        for (tool, args) in cases {
            let res = dispatch_tool(tool, args, &cfg(), "tok-1", &http)
                .unwrap_or_else(|e| panic!("tool {tool} failed: {e:?}"));
            assert!(!res.is_error, "tool {tool} returned error");
        }
        assert!(http.calls.borrow().len() >= 51);
        assert_eq!(http.get_calls.borrow().len(), 1);
    }

    #[test]
    fn get_quiz_attempt_data_parses_controls_revision_and_html_toggle() {
        let http = MockHttp::new(|_, form| {
            let wsfn = form
                .iter()
                .find(|(k, _)| k == "wsfunction")
                .map(|(_, v)| v.as_str())
                .unwrap();
            assert_eq!(wsfn, "mod_quiz_get_attempt_data");
            assert!(form.iter().any(|(k, v)| k == "attemptid" && v == "401"));
            assert!(form.iter().any(|(k, v)| k == "page" && v == "1"));
            assert!(
                form.iter()
                    .any(|(k, v)| k == "preflightdata[0][name]" && v == "quizpassword")
            );
            Ok((
                200,
                json!({
                    "attempt": { "id": 401, "quiz": 301, "state": "inprogress" },
                    "nextpage": 2,
                    "messages": ["Time remaining"],
                    "questions": [{
                        "slot": 2,
                        "type": "multichoice",
                        "page": 1,
                        "questionnumber": "2",
                        "status": "Not yet answered",
                        "state": "todo",
                        "flagged": false,
                        "blockedbyprevious": false,
                        "sequencecheck": 4,
                        "mark": null,
                        "maxmark": 1.0,
                        "html": "<div class=\"qtext\">2 + 2 = ?</div><input type=\"hidden\" name=\"q9:2_:sequencecheck\" value=\"4\"/><input type=\"radio\" id=\"r1\" name=\"q9:2_answer\" value=\"0\"/><label for=\"r1\">4</label>"
                    }],
                    "warnings": []
                })
                .to_string()
                .into_bytes(),
            ))
        });

        let res = dispatch_tool(
            "get_quiz_attempt_data",
            r#"{"attempt_id":401,"page":1,"preflight_data":[{"name":"quizpassword","value":"pw"}]}"#,
            &cfg(),
            "tok-1",
            &http,
        )
        .unwrap();
        let data: Value = serde_json::from_str(extract_text(&res)).unwrap();
        assert_eq!(data["revision"], "2:4");
        assert_eq!(data["next_page"], 2);
        let q = &data["questions"][0];
        assert_eq!(q["prompt_text"], "2 + 2 = ? 4");
        assert!(q.get("prompt_html").is_none());
        assert_eq!(q["sequence_check"], 4);
        assert_eq!(q["controls"].as_array().unwrap().len(), 2);

        let res_html = dispatch_tool(
            "get_quiz_attempt_data",
            r#"{"attempt_id":401,"page":1,"include_html":true,"preflight_data":[{"name":"quizpassword","value":"pw"}]}"#,
            &cfg(),
            "tok-1",
            &http,
        )
        .unwrap();
        let data_html: Value = serde_json::from_str(extract_text(&res_html)).unwrap();
        assert!(
            data_html["questions"][0]["prompt_html"]
                .as_str()
                .unwrap()
                .contains("q9:2_:sequencecheck")
        );
    }

    #[test]
    fn get_feedback_page_computes_suggested_names_and_revision() {
        let http = MockHttp::new(|_, form| {
            let wsfn = form
                .iter()
                .find(|(k, _)| k == "wsfunction")
                .map(|(_, v)| v.as_str())
                .unwrap();
            assert_eq!(wsfn, "mod_feedback_get_page_items");
            Ok((
                200,
                json!({
                    "hasprevpage": false,
                    "hasnextpage": true,
                    "items": [
                        { "id": 10, "typ": "label", "hasvalue": 0, "name": "Intro" },
                        { "id": 11, "typ": "textfield", "hasvalue": 1, "name": "Q1", "otherdata": r#"{"name":"textfield_11_custom"}"# },
                        { "id": 12, "typ": "multichoice", "hasvalue": 1, "name": "Q2" }
                    ],
                    "warnings": []
                })
                .to_string()
                .into_bytes(),
            ))
        });

        let res = dispatch_tool(
            "get_feedback_page",
            r#"{"feedback_id":601,"course_id":101,"page":0}"#,
            &cfg(),
            "tok-1",
            &http,
        )
        .unwrap();
        let data: Value = serde_json::from_str(extract_text(&res)).unwrap();
        assert_eq!(data["revision"], "10,11,12");
        assert_eq!(
            data["suggested_response_names"],
            json!(["textfield_11_custom", "multichoice_12"])
        );
        assert_eq!(data["has_next"], true);
    }

    #[test]
    fn list_upcoming_deadlines_merges_across_sites_and_isolates_failures() {
        let multi = ModileMultiConfig {
            site_label: Some("general".into()),
            base_url: Some("https://moodle-a.example.edu".into()),
            site_2: Some(SiteEntryConfig {
                alias: Some("major".into()),
                base_url: "https://moodle-b.example.edu".into(),
                service: None,
            }),
            site_3: Some(SiteEntryConfig {
                alias: Some("broken".into()),
                base_url: "https://moodle-c.example.edu".into(),
                service: None,
            }),
            ..Default::default()
        };

        let creds = |slot: SiteSlot| match slot {
            SiteSlot::Primary => MoodleCredentials {
                token: Some("TOK_A_SECRET".into()),
                username: None,
                password: None,
            },
            SiteSlot::Site2 => MoodleCredentials {
                token: Some("TOK_B_SECRET".into()),
                username: None,
                password: None,
            },
            SiteSlot::Site3 => MoodleCredentials {
                token: Some("TOK_C_SECRET".into()),
                username: None,
                password: None,
            },
            SiteSlot::Site4 => MoodleCredentials {
                token: None,
                username: None,
                password: None,
            },
        };

        let http = MockHttp::new(|url, form| {
            let wsfn = form
                .iter()
                .find(|(k, _)| k == "wsfunction")
                .map(|(_, v)| v.as_str())
                .unwrap();
            let tok = form
                .iter()
                .find(|(k, _)| k == "wstoken")
                .map(|(_, v)| v.as_str())
                .unwrap();
            if url.starts_with("https://moodle-c.example.edu/") {
                assert_eq!(tok, "TOK_C_SECRET");
                return Err("boom TOK_C_SECRET".into());
            }
            if url.starts_with("https://moodle-a.example.edu/") {
                assert_eq!(tok, "TOK_A_SECRET");
                return Ok((
                    200,
                    match wsfn {
                        "core_webservice_get_site_info" => json!({ "userid": 1 }),
                        "core_enrol_get_users_courses" => {
                            json!([{ "id": 10, "fullname": "Gen 101" }])
                        }
                        "mod_assign_get_assignments" => json!({
                            "courses": [{ "id": 10, "assignments": [
                                { "id": 1, "cmid": 100, "name": "Later Report", "duedate": 3000 },
                                { "id": 2, "cmid": 101, "name": "No Due", "duedate": 0 }
                            ]}]
                        }),
                        "mod_quiz_get_quizzes_by_courses" => json!({ "quizzes": [] }),
                        "mod_feedback_get_feedbacks_by_courses" => json!({ "feedbacks": [] }),
                        "mod_choice_get_choices_by_courses" => json!({ "choices": [] }),
                        _ => json!({}),
                    }
                    .to_string()
                    .into_bytes(),
                ));
            }
            assert_eq!(tok, "TOK_B_SECRET");
            Ok((
                200,
                match wsfn {
                    "core_webservice_get_site_info" => json!({ "userid": 2 }),
                    "core_enrol_get_users_courses" => json!([{ "id": 20, "fullname": "Major 201" }]),
                    "mod_assign_get_assignments" => json!({ "courses": [] }),
                    "mod_quiz_get_quizzes_by_courses" => json!({
                        "quizzes": [{ "id": 9, "course": 20, "coursemodule": 200, "name": "Soon Quiz", "timeclose": 1500 }]
                    }),
                    "mod_feedback_get_feedbacks_by_courses" => json!({ "feedbacks": [] }),
                    "mod_choice_get_choices_by_courses" => json!({ "choices": [] }),
                    _ => json!({}),
                }
                .to_string()
                .into_bytes(),
            ))
        });

        let res = dispatch_multi_site_tool(
            "list_upcoming_deadlines",
            r#"{"all_sites":true,"from_timestamp":1000,"to_timestamp":4000}"#,
            &multi,
            creds,
            &http,
        )
        .unwrap();
        let text = extract_text(&res);
        assert!(!text.contains("TOK_A_SECRET"));
        assert!(!text.contains("TOK_B_SECRET"));
        assert!(!text.contains("TOK_C_SECRET"));
        let data: Value = serde_json::from_str(text).unwrap();
        assert_eq!(data["all_sites"], true);
        let deadlines = data["deadlines"].as_array().unwrap();
        assert_eq!(deadlines.len(), 2);
        assert_eq!(deadlines[0]["site"], "major");
        assert_eq!(deadlines[0]["title"], "Soon Quiz");
        assert_eq!(deadlines[1]["site"], "general");
        assert_eq!(deadlines[1]["title"], "Later Report");
        let warnings = data["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].as_str().unwrap().contains("[broken]"));
    }

    #[test]
    fn course_material_content_enforces_same_host_recovers_token_and_handles_types() {
        // 1. Cross-host fileurl must be rejected BEFORE sending token.
        let cross_host_http = MockHttp::with_get(
            |_, _| {
                Ok((
                    200,
                    json!([{
                        "name": "Week 1",
                        "modules": [{
                            "id": 10,
                            "name": "Evil",
                            "modname": "resource",
                            "contents": [{
                                "filename": "leak.txt",
                                "mimetype": "text/plain",
                                "filesize": 5,
                                "fileurl": "https://evil.example/steal.txt"
                            }]
                        }]
                    }])
                    .to_string()
                    .into_bytes(),
                ))
            },
            |_| panic!("cross-host GET must never execute"),
        );
        let err = dispatch_tool(
            "get_course_material_content",
            r#"{"course_id":101}"#,
            &cfg(),
            "NEVER_LEAK_TOK",
            &cross_host_http,
        )
        .unwrap_err();
        assert!(!format!("{err:?}").contains("NEVER_LEAK_TOK"));
        assert_eq!(cross_host_http.get_calls.borrow().len(), 0);

        // 2. Image returns Content::Image; metadata excludes token URL.
        let img_http = MockHttp::with_get(
            |_, _| {
                Ok((
                    200,
                    json!([{
                        "name": "Week 1",
                        "modules": [{
                            "id": 11,
                            "name": "Diagram",
                            "modname": "resource",
                            "contents": [{
                                "filename": "fig.png",
                                "mimetype": "image/png",
                                "filesize": 4,
                                "fileurl": "https://moodle.example.edu/webservice/pluginfile.php/1/fig.png?forcedownload=1"
                            }]
                        }]
                    }])
                    .to_string()
                    .into_bytes(),
                ))
            },
            |url| {
                assert!(url.contains("forcedownload=1&token=IMG_TOK"));
                Ok((
                    200,
                    vec![("content-type".into(), "image/png".into())],
                    vec![0x89, b'P', b'N', b'G'],
                ))
            },
        );
        let img_res = dispatch_tool(
            "get_course_material_content",
            r#"{"course_id":101,"module_id":11}"#,
            &cfg(),
            "IMG_TOK",
            &img_http,
        )
        .unwrap();
        assert_eq!(img_res.content.len(), 2);
        assert!(!extract_text(&img_res).contains("IMG_TOK"));
        assert!(!extract_text(&img_res).contains("fileurl"));
        assert!(matches!(
            &img_res.content[1],
            Content::Image((mime, bytes)) if mime == "image/png" && bytes == &vec![0x89, b'P', b'N', b'G']
        ));

        // 3. Binary returns bounded base64; oversized file returns too_large without GET.
        let bin_http = MockHttp::with_get(
            |_, _| {
                Ok((
                    200,
                    json!([{
                        "name": "Week 1",
                        "modules": [{
                            "id": 12,
                            "name": "SmallPDF",
                            "modname": "resource",
                            "contents": [{
                                "filename": "s.pdf",
                                "mimetype": "application/pdf",
                                "filesize": 3,
                                "fileurl": "https://moodle.example.edu/webservice/pluginfile.php/1/s.pdf"
                            }]
                        }, {
                            "id": 13,
                            "name": "HugePDF",
                            "modname": "resource",
                            "contents": [{
                                "filename": "big.pdf",
                                "mimetype": "application/pdf",
                                "filesize": 999999,
                                "fileurl": "https://moodle.example.edu/webservice/pluginfile.php/1/big.pdf"
                            }]
                        }]
                    }])
                    .to_string()
                    .into_bytes(),
                ))
            },
            |_| {
                Ok((
                    200,
                    vec![("content-type".into(), "application/pdf".into())],
                    b"PDF".to_vec(),
                ))
            },
        );
        let small_res = dispatch_tool(
            "get_course_material_content",
            r#"{"course_id":101,"module_id":12}"#,
            &cfg(),
            "BIN_TOK",
            &bin_http,
        )
        .unwrap();
        let small_json: Value = serde_json::from_str(extract_text(&small_res)).unwrap();
        assert_eq!(small_json["encoding"], "base64");
        assert_eq!(small_json["content_base64"], "UERG");

        let big_res = dispatch_tool(
            "get_course_material_content",
            r#"{"course_id":101,"module_id":13}"#,
            &cfg(),
            "BIN_TOK",
            &bin_http,
        )
        .unwrap();
        let big_json: Value = serde_json::from_str(extract_text(&big_res)).unwrap();
        assert_eq!(big_json["too_large"], true);
        assert_eq!(bin_http.get_calls.borrow().len(), 1);

        // 4. Expired token on pluginfile.php triggers login/token.php recovery.
        let recover_http = MockHttp::with_get(
            |url, _| {
                if url.ends_with("/login/token.php") {
                    return Ok((
                        200,
                        json!({ "token": "FRESH_FILE_TOK" })
                            .to_string()
                            .into_bytes(),
                    ));
                }
                Ok((
                    200,
                    json!([{
                        "name": "W1",
                        "modules": [{
                            "id": 14,
                            "name": "Doc",
                            "modname": "resource",
                            "contents": [{
                                "filename": "doc.html",
                                "mimetype": "text/html",
                                "filesize": 12,
                                "fileurl": "https://moodle.example.edu/webservice/pluginfile.php/1/doc.html"
                            }]
                        }]
                    }])
                    .to_string()
                    .into_bytes(),
                ))
            },
            |url| {
                if url.contains("token=STALE_FILE_TOK") {
                    Ok((
                        200,
                        vec![("content-type".into(), "application/json".into())],
                        json!({
                            "exception": "webservice_access_exception",
                            "errorcode": "invalidtoken",
                            "message": "expired"
                        })
                        .to_string()
                        .into_bytes(),
                    ))
                } else {
                    assert!(url.contains("token=FRESH_FILE_TOK"));
                    Ok((
                        200,
                        vec![("content-type".into(), "text/html".into())],
                        b"<h1>Hello</h1><p>World</p>".to_vec(),
                    ))
                }
            },
        );
        let creds = MoodleCredentials {
            token: Some("STALE_FILE_TOK".into()),
            username: Some("student".into()),
            password: Some("pw-secret".into()),
        };
        let recovered = dispatch_tool_with_recovery(
            "get_course_material_content",
            r#"{"course_id":101,"module_id":14}"#,
            &cfg(),
            &creds,
            &recover_http,
        )
        .unwrap();
        let rec_json: Value = serde_json::from_str(extract_text(&recovered)).unwrap();
        assert_eq!(rec_json["encoding"], "html_text");
        assert_eq!(rec_json["text"], "Hello World");
        assert!(rec_json.get("raw_html").is_none());
        assert_eq!(recover_http.get_calls.borrow().len(), 2);
    }

    #[test]
    fn list_submission_files_strips_token_bearing_urls() {
        let http = MockHttp::new(|_, _| {
            Ok((
                200,
                json!({
                    "lastattempt": {
                        "submission": {
                            "status": "submitted",
                            "plugins": [{
                                "type": "file",
                                "fileareas": [{
                                    "area": "submission_files",
                                    "files": [{
                                        "filename": "report.pdf",
                                        "filepath": "/",
                                        "filesize": 1024,
                                        "mimetype": "application/pdf",
                                        "timemodified": 1700000000,
                                        "fileurl": "https://moodle.example.edu/webservice/pluginfile.php/1/report.pdf?token=TOP_SECRET"
                                    }]
                                }]
                            }]
                        }
                    }
                })
                .to_string()
                .into_bytes(),
            ))
        });

        let res = dispatch_tool(
            "list_submission_files",
            r#"{"assignment_id":201}"#,
            &cfg(),
            "TOP_SECRET",
            &http,
        )
        .unwrap();
        let text = extract_text(&res);
        assert!(!text.contains("TOP_SECRET"));
        assert!(!text.contains("fileurl"));
        let data: Value = serde_json::from_str(text).unwrap();
        assert_eq!(data["submission_status"], "submitted");
        assert_eq!(data["files"][0]["filename"], "report.pdf");
    }

    #[test]
    fn search_course_contents_inspect_quiz_and_capabilities_work() {
        let http = MockHttp::new(|_, form| {
            let wsfn = form
                .iter()
                .find(|(k, _)| k == "wsfunction")
                .map(|(_, v)| v.as_str())
                .unwrap();
            let payload = match wsfn {
                "core_webservice_get_site_info" => json!({
                    "sitename": "Uni",
                    "userid": 7,
                    "fullname": "Student",
                    "lang": "ja",
                    "functions": [
                        { "name": "mod_quiz_start_attempt" },
                        { "name": "mod_quiz_get_attempt_data" },
                        { "name": "mod_quiz_process_attempt" },
                        { "name": "gradereport_user_get_grade_items" }
                    ]
                }),
                "core_enrol_get_users_courses" => json!([{ "id": 101, "fullname": "Algorithms" }]),
                "core_course_get_contents" => json!([{
                    "name": "Week 2",
                    "summary": "<p>Dynamic Programming lecture</p>",
                    "modules": [
                        {
                            "id": 50,
                            "name": "DP Slides",
                            "modname": "resource",
                            "description": "<p>Read carefully</p>",
                            "contents": [{ "filename": "dp_notes.pdf", "mimetype": "application/pdf", "filesize": 55 }]
                        },
                        {
                            "id": 51,
                            "instance": 88,
                            "name": "Midterm Survey",
                            "modname": "survey",
                            "url": "https://moodle.example.edu/mod/survey/view.php?id=51&token=SECRET"
                        }
                    ]
                }]),
                "mod_quiz_get_quizzes_by_courses" => json!({
                    "quizzes": [{ "id": 301, "course": 101, "name": "Quiz 1" }]
                }),
                "mod_quiz_get_quiz_access_information" => json!({ "canattempt": true }),
                "mod_quiz_get_user_attempts" => {
                    json!({ "attempts": [{ "id": 401, "state": "finished" }] })
                }
                _ => json!({}),
            };
            Ok((200, payload.to_string().into_bytes()))
        });

        let caps = dispatch_tool("get_capabilities", "{}", &cfg(), "SECRET", &http).unwrap();
        let caps_json: Value = serde_json::from_str(extract_text(&caps)).unwrap();
        assert_eq!(caps_json["capabilities"]["quiz_answer"], true);
        assert_eq!(caps_json["capabilities"]["student_grades"], true);
        assert_eq!(caps_json["capabilities"]["forums"], false);
        assert!(caps_json.get("functions").is_none());

        let search = dispatch_tool(
            "search_course_contents",
            r#"{"query":"dp_notes"}"#,
            &cfg(),
            "SECRET",
            &http,
        )
        .unwrap();
        let search_json: Value = serde_json::from_str(extract_text(&search)).unwrap();
        assert_eq!(search_json["count"], 1);
        assert_eq!(search_json["matches"][0]["filename"], "dp_notes.pdf");

        let surveys = dispatch_tool(
            "list_legacy_surveys",
            r#"{"course_id":101}"#,
            &cfg(),
            "SECRET",
            &http,
        )
        .unwrap();
        assert!(!extract_text(&surveys).contains("token=SECRET"));
        let surveys_json: Value = serde_json::from_str(extract_text(&surveys)).unwrap();
        assert_eq!(surveys_json["surveys"][0]["api_supported"], false);

        let inspected = dispatch_tool(
            "inspect_quiz",
            r#"{"quiz_id":301}"#,
            &cfg(),
            "SECRET",
            &http,
        )
        .unwrap();
        let insp_json: Value = serde_json::from_str(extract_text(&inspected)).unwrap();
        assert_eq!(insp_json["quiz"]["name"], "Quiz 1");
        assert_eq!(insp_json["access"]["canattempt"], true);
        assert_eq!(insp_json["attempts"][0]["id"], 401);
    }

    #[test]
    fn expired_static_token_falls_back_to_login_token_and_retries_once() {
        let stale = "STALE_SENTINEL_TOK";
        let fresh = "FRESH_SENTINEL_TOK";
        let pass = "SECRET_PW_SENTINEL";
        let http = MockHttp::new(move |url, form| {
            if url.ends_with("/login/token.php") {
                return Ok((200, json!({ "token": fresh }).to_string().into_bytes()));
            }
            let tok = form
                .iter()
                .find(|(k, _)| k == "wstoken")
                .map(|(_, v)| v.as_str());
            if tok == Some(stale) {
                Ok((
                    200,
                    json!({
                        "exception": "webservice_access_exception",
                        "errorcode": "invalidtoken",
                        "message": "Invalid token STALE_SENTINEL_TOK"
                    })
                    .to_string()
                    .into_bytes(),
                ))
            } else {
                assert_eq!(tok, Some(fresh));
                Ok((200, json!({ "userid": 42 }).to_string().into_bytes()))
            }
        });
        let creds = MoodleCredentials {
            token: Some(stale.into()),
            username: Some("student".into()),
            password: Some(pass.into()),
        };
        let res = dispatch_tool_with_recovery("get_site_info", "{}", &cfg(), &creds, &http)
            .expect("should recover via login/token.php");
        assert!(!res.is_error);
        let calls = http.calls.borrow();
        assert_eq!(calls.len(), 3);
        assert!(calls[0].0.ends_with("/webservice/rest/server.php"));
        assert!(calls[1].0.ends_with("/login/token.php"));
        assert!(calls[2].0.ends_with("/webservice/rest/server.php"));
    }

    #[test]
    fn write_tool_retries_only_on_pre_dispatch_token_rejection() {
        let stale = "STALE_WRITE_TOK";
        let fresh = "FRESH_WRITE_TOK";
        let pass = "SECRET_WRITE_PW";
        let pre_dispatch_http = MockHttp::new(move |url, form| {
            if url.ends_with("/login/token.php") {
                return Ok((200, json!({ "token": fresh }).to_string().into_bytes()));
            }
            let tok = form
                .iter()
                .find(|(k, _)| k == "wstoken")
                .map(|(_, v)| v.as_str());
            if tok == Some(stale) {
                Ok((
                    200,
                    json!({
                        "exception": "webservice_access_exception",
                        "errorcode": "expiredtoken",
                        "message": "Expired"
                    })
                    .to_string()
                    .into_bytes(),
                ))
            } else {
                assert_eq!(tok, Some(fresh));
                Ok((200, json!({ "warnings": [] }).to_string().into_bytes()))
            }
        });
        let creds = MoodleCredentials {
            token: Some(stale.into()),
            username: Some("student".into()),
            password: Some(pass.into()),
        };
        let ok = dispatch_tool_with_recovery(
            "submit_assignment",
            r#"{"assignment_id":201}"#,
            &cfg(),
            &creds,
            &pre_dispatch_http,
        )
        .expect("pre-dispatch expiredtoken should recover for write tool");
        assert!(!ok.is_error);
        assert_eq!(pre_dispatch_http.calls.borrow().len(), 3);

        // Activity-level exception must NEVER retry a write tool even with invalidtoken code.
        let activity_http = MockHttp::new(|_, _| {
            Ok((
                200,
                json!({
                    "exception": "moodle_exception",
                    "errorcode": "invalidtoken",
                    "message": "activity error STALE_WRITE_TOK SECRET_WRITE_PW"
                })
                .to_string()
                .into_bytes(),
            ))
        });
        let err = dispatch_tool_with_recovery(
            "submit_assignment",
            r#"{"assignment_id":201}"#,
            &cfg(),
            &creds,
            &activity_http,
        )
        .unwrap_err();
        let err_str = format!("{err:?}");
        assert!(!err_str.contains(stale));
        assert!(!err_str.contains(pass));
        assert_eq!(activity_http.calls.borrow().len(), 1);
    }

    #[test]
    fn no_retry_without_password_credentials_or_when_same_token_returned() {
        let stale = "STALE_ONLY_TOK";
        let pass = "SECRET_PW_SAME";
        let no_pw_http = MockHttp::new(|_, _| {
            Ok((
                200,
                json!({
                    "exception": "webservice_access_exception",
                    "errorcode": "invalidtoken",
                    "message": "Invalid STALE_ONLY_TOK"
                })
                .to_string()
                .into_bytes(),
            ))
        });
        let no_pw_creds = MoodleCredentials {
            token: Some(stale.into()),
            username: None,
            password: None,
        };
        let err =
            dispatch_tool_with_recovery("get_site_info", "{}", &cfg(), &no_pw_creds, &no_pw_http)
                .unwrap_err();
        assert!(!format!("{err:?}").contains(stale));
        assert_eq!(no_pw_http.calls.borrow().len(), 1);

        let same_tok_http = MockHttp::new(move |url, _| {
            if url.ends_with("/login/token.php") {
                Ok((200, json!({ "token": stale }).to_string().into_bytes()))
            } else {
                Ok((
                    200,
                    json!({
                        "exception": "webservice_access_exception",
                        "errorcode": "invalidtoken",
                        "message": "Invalid STALE_ONLY_TOK SECRET_PW_SAME"
                    })
                    .to_string()
                    .into_bytes(),
                ))
            }
        });
        let pw_creds = MoodleCredentials {
            token: Some(stale.into()),
            username: Some("student".into()),
            password: Some(pass.into()),
        };
        let err =
            dispatch_tool_with_recovery("get_site_info", "{}", &cfg(), &pw_creds, &same_tok_http)
                .unwrap_err();
        let err_str = format!("{err:?}");
        assert!(!err_str.contains(stale));
        assert!(!err_str.contains(pass));
        assert_eq!(same_tok_http.calls.borrow().len(), 2);
    }
}
