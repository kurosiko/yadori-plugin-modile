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

    struct MockHttp {
        calls: RefCell<Vec<(String, FormPairs)>>,
        responder: MockResponder,
    }

    impl MockHttp {
        fn new<F>(f: F) -> Self
        where
            F: Fn(&str, &[(String, String)]) -> Result<(u16, Vec<u8>), String> + 'static,
        {
            Self {
                calls: RefCell::new(Vec::new()),
                responder: Box::new(f),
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
        assert_eq!(runtime_tools.len(), 24);
        assert_eq!(manifest_tools.len(), 24);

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
        assert_eq!(read_count, 16);
        assert_eq!(write_count, 8);

        // Every Moodle tool accepts optional `site`; list_sites does not require open_world.
        for tool in &runtime_tools {
            let schema: Value = serde_json::from_str(&tool.input_schema).unwrap();
            if tool.name == "list_sites" {
                assert!(!tool.annotations.open_world);
            } else {
                assert_eq!(schema["properties"]["site"]["type"], "string");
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
    fn all_23_moodle_tools_dispatch_expected_wsfunctions() {
        let http = MockHttp::new(|url, form| {
            assert_eq!(url, "https://moodle.example.edu/webservice/rest/server.php");
            let wsfn = form
                .iter()
                .find(|(k, _)| k == "wsfunction")
                .map(|(_, v)| v.as_str())
                .unwrap();
            let payload = match wsfn {
                "core_course_get_contents" => json!([
                    {
                        "name": "Week 1",
                        "modules": [
                            { "id": 10, "name": "Slides", "modname": "resource", "url": "https://moodle.example.edu/mod/resource/10", "contents": [] },
                            { "id": 11, "name": "Quiz 1", "modname": "quiz" }
                        ]
                    }
                ]),
                _ => json!({ "wsfunction": wsfn, "ok": true }),
            };
            Ok((200, payload.to_string().into_bytes()))
        });

        let cases = vec![
            ("get_site_info", "{}"),
            ("list_courses", r#"{"user_id":7}"#),
            (
                "get_timeline_courses",
                r#"{"classification":"inprogress","offset":0}"#,
            ),
            ("get_course_contents", r#"{"course_id":101}"#),
            ("list_course_materials", r#"{"course_id":101}"#),
            ("list_assignments", r#"{"course_ids":[101]}"#),
            ("get_assignment_status", r#"{"assignment_id":201}"#),
            ("get_grades", r#"{"course_id":101,"user_ids":[7]}"#),
            ("list_quizzes", r#"{"course_ids":[101]}"#),
            ("get_quiz_access_info", r#"{"quiz_id":301}"#),
            ("list_quiz_attempts", r#"{"quiz_id":301,"user_id":7}"#),
            ("get_quiz_attempt_review", r#"{"attempt_id":401}"#),
            ("list_feedbacks", r#"{"course_ids":[101]}"#),
            ("list_choices", r#"{"course_ids":[101]}"#),
            ("get_choice_options", r#"{"choice_id":501}"#),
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
            ("start_quiz_attempt", r#"{"quiz_id":301}"#),
            (
                "save_quiz_answers",
                r#"{"attempt_id":401,"data":[{"name":"q1","value":"A"}]}"#,
            ),
            (
                "finish_quiz_attempt",
                r#"{"attempt_id":401,"finish_attempt":true}"#,
            ),
            ("submit_choice", r#"{"choice_id":501,"option_ids":[1]}"#),
            (
                "submit_feedback_page",
                r#"{"feedback_id":601,"course_id":101,"page":0,"responses":[{"name":"r1","value":"yes"}]}"#,
            ),
        ];
        assert_eq!(cases.len(), 23);

        for (tool, args) in cases {
            let res = dispatch_tool(tool, args, &cfg(), "tok-1", &http)
                .unwrap_or_else(|e| panic!("tool {tool} failed: {e:?}"));
            assert!(!res.is_error);
        }
        assert_eq!(http.calls.borrow().len(), 23);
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
