use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Value, json};
use yadori_plugin_sdk::auth::{AuthFailureKind, TokenCredentials, call_with_token_recovery};
use yadori_plugin_sdk::{CallResult, Content, ToolAnnotations, ToolDef, ToolError, text_result};

use crate::html::{html_to_text, parse_question_controls};
use crate::moodle::{
    ModileConfig, ModileMultiConfig, MoodleCredentials, MoodleError, MoodleHttp, SiteSlot,
    call_function, download_plugin_file, encode_base64, fetch_login_token, push_indexed,
    push_name_values, strip_token_query,
};

const DEFAULT_MATERIAL_MAX_BYTES: usize = 131_072;
const HARD_MATERIAL_MAX_BYTES: usize = 262_144;
const MAX_BINARY_BASE64_BYTES: usize = 196_608;
const MAX_SEARCH_LIMIT: usize = 50;
const MAX_LIST_LIMIT: u32 = 50;

#[derive(Debug, Deserialize)]
struct NameValueArg {
    name: String,
    value: String,
}

pub(crate) fn read_annotations(open_world: bool) -> ToolAnnotations {
    ToolAnnotations {
        read_only: true,
        destructive: false,
        idempotent: true,
        open_world,
    }
}

pub(crate) fn write_annotations(destructive: bool) -> ToolAnnotations {
    ToolAnnotations {
        read_only: false,
        destructive,
        idempotent: false,
        open_world: true,
    }
}

fn with_site_prop(mut schema: Value) -> Value {
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        props.insert(
            "site".to_string(),
            json!({
                "type": "string",
                "description": "Target Moodle site alias or slot from list_sites; defaults to default_site."
            }),
        );
    }
    schema
}

fn tool_def(
    name: &str,
    title: &str,
    description: &str,
    input_schema: Value,
    annotations: ToolAnnotations,
) -> ToolDef {
    ToolDef {
        name: name.to_string(),
        title: Some(title.to_string()),
        description: description.to_string(),
        input_schema: input_schema.to_string(),
        output_schema: None,
        annotations,
    }
}

fn nv_array_schema() -> Value {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "properties": {
                "name": { "type": "string" },
                "value": { "type": "string" }
            },
            "required": ["name", "value"]
        }
    })
}

pub fn list_tools() -> Vec<ToolDef> {
    let mut tools = convenience_tools();
    tools.extend(crate::api::APIS.iter().map(crate::api::Api::tool));
    tools
}

fn convenience_tools() -> Vec<ToolDef> {
    let empty_obj = json!({ "type": "object", "properties": {} });
    vec![
        // --- 40 read tools (default_policy: allow) ---
        tool_def(
            "list_sites",
            "List configured Moodle sites",
            "Lists configured Moodle site slots, aliases, hosts, default marker, and auth mode without exposing secrets.",
            empty_obj.clone(),
            read_annotations(false),
        ),
        tool_def(
            "get_site_info",
            "Get site info",
            "Fetches authenticated Moodle site metadata and current user id.",
            with_site_prop(empty_obj.clone()),
            read_annotations(true),
        ),
        tool_def(
            "get_capabilities",
            "Get site capabilities",
            "Summarizes which Moodle Web Service features are enabled for the current token without exposing secrets. Set include_functions=true for a function-to-tool map (api_tools).",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "include_functions": { "type": "boolean", "default": false }
                }
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_courses",
            "List enrolled courses",
            "Lists courses in which the user is enrolled. Resolves user_id from get_site_info when omitted.",
            with_site_prop(json!({
                "type": "object",
                "properties": { "user_id": { "type": "integer", "minimum": 1 } }
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_timeline_courses",
            "List timeline courses",
            "Lists enrolled courses by Moodle timeline classification (inprogress, future, past, all). If a site disables this function, fall back to get_site_info and list_courses.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "classification": { "type": "string", "default": "inprogress" },
                    "offset": { "type": "integer", "minimum": 0, "default": 0 }
                }
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_courses_by_field",
            "Get courses by field",
            "Fetches Moodle courses matching a field value (id, ids, shortname, idnumber, category).",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "field": { "type": "string" },
                    "value": { "type": "string" }
                },
                "required": ["field", "value"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_course_contents",
            "Get course contents",
            "Fetches sections and modules inside a Moodle course.",
            with_site_prop(json!({
                "type": "object",
                "properties": { "course_id": { "type": "integer", "minimum": 1 } },
                "required": ["course_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_course_materials",
            "List course materials",
            "Lists downloadable files, resources, folders, URL, and page modules in a course with optional file_types and name_contains filters.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "course_id": { "type": "integer", "minimum": 1 },
                    "file_types": { "type": "array", "items": { "type": "string" } },
                    "name_contains": { "type": "string" }
                },
                "required": ["course_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_course_material_content",
            "Read course material file",
            "Downloads a course file referenced by core_course_get_contents on the same Moodle host and returns text, image content, or bounded base64 without exposing token URLs.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "course_id": { "type": "integer", "minimum": 1 },
                    "module_id": { "type": "integer", "minimum": 1 },
                    "filename": { "type": "string" },
                    "max_bytes": { "type": "integer", "minimum": 1, "maximum": HARD_MATERIAL_MAX_BYTES, "default": DEFAULT_MATERIAL_MAX_BYTES },
                    "include_raw_html": { "type": "boolean", "default": false }
                },
                "required": ["course_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "search_course_contents",
            "Search course contents",
            "Searches course titles, sections, modules, descriptions, and filenames live across enrolled or specified courses.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "course_ids": { "type": "array", "items": { "type": "integer", "minimum": 1 } },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_SEARCH_LIMIT, "default": 20 }
                },
                "required": ["query"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_enrolled_users",
            "List enrolled users",
            "Lists users enrolled in the specified Moodle course.",
            with_site_prop(json!({
                "type": "object",
                "properties": { "course_id": { "type": "integer", "minimum": 1 } },
                "required": ["course_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_users_by_field",
            "Get users by field",
            "Looks up Moodle users by field (id, idnumber, username, email).",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "field": { "type": "string" },
                    "values": { "type": "array", "items": { "type": "string" }, "minItems": 1 }
                },
                "required": ["field", "values"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_activities",
            "List course activities",
            "Lists normalized assignments, quizzes, feedbacks, and choices across enrolled or specified courses.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "course_ids": { "type": "array", "items": { "type": "integer", "minimum": 1 } },
                    "kinds": { "type": "array", "items": { "type": "string" } }
                }
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_upcoming_deadlines",
            "List upcoming deadlines",
            "Aggregates assignment, quiz, feedback, and choice deadlines sorted chronologically. Set all_sites=true to merge across all configured Moodle sites.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "all_sites": { "type": "boolean", "default": false },
                    "from_timestamp": { "type": "integer", "minimum": 0 },
                    "to_timestamp": { "type": "integer", "minimum": 0 },
                    "include_undated": { "type": "boolean", "default": false },
                    "kinds": { "type": "array", "items": { "type": "string" } },
                    "course_ids": { "type": "array", "items": { "type": "integer", "minimum": 1 } }
                }
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_calendar_events",
            "List calendar events",
            "Lists Moodle action events (default) or upcoming calendar view events.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "mode": { "type": "string", "enum": ["action", "upcoming"], "default": "action" },
                    "timesort_from": { "type": "integer", "minimum": 0 },
                    "timesort_to": { "type": "integer", "minimum": 0 },
                    "course_id": { "type": "integer", "minimum": 1 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_LIST_LIMIT, "default": 20 }
                }
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_course_completion",
            "Get course completion status",
            "Fetches activity completion states for a course. Resolves user_id from get_site_info when omitted.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "course_id": { "type": "integer", "minimum": 1 },
                    "user_id": { "type": "integer", "minimum": 1 }
                },
                "required": ["course_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_legacy_surveys",
            "List legacy surveys",
            "Lists legacy Moodle Survey modules in a course with browser URLs (Moodle exposes no student response WS API for them).",
            with_site_prop(json!({
                "type": "object",
                "properties": { "course_id": { "type": "integer", "minimum": 1 } },
                "required": ["course_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_assignments",
            "List assignments",
            "Lists assignments across one or more Moodle course ids.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "course_ids": { "type": "array", "items": { "type": "integer", "minimum": 1 }, "minItems": 1 }
                },
                "required": ["course_ids"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_assignment_status",
            "Get assignment submission status",
            "Fetches the current submission status for an assignment.",
            with_site_prop(json!({
                "type": "object",
                "properties": { "assignment_id": { "type": "integer", "minimum": 1 } },
                "required": ["assignment_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_submission_files",
            "List submission files",
            "Lists file metadata in the current user's latest assignment submission (including drafts) without exposing token-bearing URLs.",
            with_site_prop(json!({
                "type": "object",
                "properties": { "assignment_id": { "type": "integer", "minimum": 1 } },
                "required": ["assignment_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_grades",
            "Get course grades",
            "Fetches grade items via core_grades_get_grades (may require teacher privileges; students can use get_grade_items or get_grades_overview).",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "course_id": { "type": "integer", "minimum": 1 },
                    "user_ids": { "type": "array", "items": { "type": "integer", "minimum": 1 } }
                },
                "required": ["course_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_grade_items",
            "Get user grade items",
            "Fetches student-accessible grade items for a course via gradereport_user_get_grade_items. Resolves user_id when omitted.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "course_id": { "type": "integer", "minimum": 1 },
                    "user_id": { "type": "integer", "minimum": 1 }
                },
                "required": ["course_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_grades_overview",
            "Get grades overview",
            "Fetches student-accessible overall course grades via gradereport_overview_get_course_grades. Resolves user_id when omitted.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "user_id": { "type": "integer", "minimum": 1 }
                }
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_quizzes",
            "List quizzes",
            "Lists quizzes across one or more Moodle course ids.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "course_ids": { "type": "array", "items": { "type": "integer", "minimum": 1 }, "minItems": 1 }
                },
                "required": ["course_ids"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_quiz_access_info",
            "Get quiz access info",
            "Fetches access rules and remaining attempt constraints for a quiz.",
            with_site_prop(json!({
                "type": "object",
                "properties": { "quiz_id": { "type": "integer", "minimum": 1 } },
                "required": ["quiz_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "inspect_quiz",
            "Inspect quiz details",
            "Combines quiz metadata, access rules, and user attempts in one read-only call without starting an attempt or timer.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "quiz_id": { "type": "integer", "minimum": 1 },
                    "course_id": { "type": "integer", "minimum": 1 },
                    "user_id": { "type": "integer", "minimum": 1 }
                },
                "required": ["quiz_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_quiz_attempts",
            "List quiz attempts",
            "Lists attempts for a Moodle quiz. Resolves user_id from get_site_info when omitted.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "quiz_id": { "type": "integer", "minimum": 1 },
                    "user_id": { "type": "integer", "minimum": 1 }
                },
                "required": ["quiz_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_quiz_attempt_data",
            "Get quiz attempt page data",
            "Fetches one live quiz attempt page with plain-text prompts, parsed form controls (including sequencecheck), and revision string.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "attempt_id": { "type": "integer", "minimum": 1 },
                    "page": { "type": "integer", "minimum": 0, "default": 0 },
                    "preflight_data": nv_array_schema(),
                    "include_html": { "type": "boolean", "default": false }
                },
                "required": ["attempt_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_quiz_attempt_summary",
            "Get quiz attempt summary",
            "Fetches per-question completion states for an active quiz attempt before final submission.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "attempt_id": { "type": "integer", "minimum": 1 },
                    "preflight_data": nv_array_schema(),
                    "include_html": { "type": "boolean", "default": false }
                },
                "required": ["attempt_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_quiz_attempt_review",
            "Get quiz attempt review",
            "Fetches the review summary and feedback for a quiz attempt.",
            with_site_prop(json!({
                "type": "object",
                "properties": { "attempt_id": { "type": "integer", "minimum": 1 } },
                "required": ["attempt_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_feedbacks",
            "List feedbacks",
            "Lists feedback activities across one or more Moodle course ids.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "course_ids": { "type": "array", "items": { "type": "integer", "minimum": 1 }, "minItems": 1 }
                },
                "required": ["course_ids"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_feedback_access_info",
            "Get feedback access info",
            "Fetches access flags (cancomplete, cansubmit, isopen) for a Moodle feedback activity.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "feedback_id": { "type": "integer", "minimum": 1 },
                    "course_id": { "type": "integer", "minimum": 1 }
                },
                "required": ["feedback_id", "course_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_feedback_page",
            "Get feedback page items",
            "Fetches one Moodle feedback page with suggested_response_names and revision for submit_feedback_page.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "feedback_id": { "type": "integer", "minimum": 1 },
                    "course_id": { "type": "integer", "minimum": 1 },
                    "page": { "type": "integer", "minimum": 0, "default": 0 }
                },
                "required": ["feedback_id", "course_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_choices",
            "List choices",
            "Lists choice poll activities across one or more Moodle course ids.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "course_ids": { "type": "array", "items": { "type": "integer", "minimum": 1 }, "minItems": 1 }
                },
                "required": ["course_ids"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_choice_options",
            "Get choice options",
            "Fetches available options for a Moodle choice poll.",
            with_site_prop(json!({
                "type": "object",
                "properties": { "choice_id": { "type": "integer", "minimum": 1 } },
                "required": ["choice_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_forums",
            "List course forums",
            "Lists forums across enrolled or specified Moodle courses.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "course_ids": { "type": "array", "items": { "type": "integer", "minimum": 1 } }
                }
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_forum_discussions",
            "List forum discussions",
            "Lists discussions in a Moodle forum.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "forum_id": { "type": "integer", "minimum": 1 },
                    "page": { "type": "integer", "minimum": 0, "default": 0 },
                    "per_page": { "type": "integer", "minimum": 1, "maximum": MAX_LIST_LIMIT, "default": 20 }
                },
                "required": ["forum_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "get_forum_discussion_posts",
            "Get forum discussion posts",
            "Fetches posts in a Moodle forum discussion with plain-text message_text extracted from HTML.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "discussion_id": { "type": "integer", "minimum": 1 },
                    "include_html": { "type": "boolean", "default": false }
                },
                "required": ["discussion_id"]
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_notifications",
            "List notifications",
            "Lists recent Moodle popup notifications. Resolves user_id from get_site_info when omitted.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "user_id": { "type": "integer", "minimum": 1 },
                    "newest_first": { "type": "boolean", "default": true },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_LIST_LIMIT, "default": 20 },
                    "offset": { "type": "integer", "minimum": 0, "default": 0 }
                }
            })),
            read_annotations(true),
        ),
        tool_def(
            "list_messages",
            "List message conversations",
            "Lists recent Moodle messaging conversations. Resolves user_id from get_site_info when omitted.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "user_id": { "type": "integer", "minimum": 1 },
                    "limit_from": { "type": "integer", "minimum": 0, "default": 0 },
                    "limit_num": { "type": "integer", "minimum": 1, "maximum": MAX_LIST_LIMIT, "default": 20 }
                }
            })),
            read_annotations(true),
        ),
        // --- 12 write / submit tools (default_policy: ask) ---
        tool_def(
            "save_assignment_draft",
            "Save assignment draft",
            "Saves an online-text or draft-file submission without finalizing.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "assignment_id": { "type": "integer", "minimum": 1 },
                    "online_text": { "type": "string" },
                    "file_item_id": { "type": "integer", "minimum": 0 }
                },
                "required": ["assignment_id"]
            })),
            write_annotations(false),
        ),
        tool_def(
            "submit_assignment",
            "Submit assignment for grading",
            "Finalizes and submits an assignment draft for grading.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "assignment_id": { "type": "integer", "minimum": 1 },
                    "accept_submission_statement": { "type": "boolean", "default": true }
                },
                "required": ["assignment_id"]
            })),
            write_annotations(true),
        ),
        tool_def(
            "upload_assignment_file",
            "Upload assignment draft file",
            "Uploads a base64-encoded file into the Moodle draft area.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "filename": { "type": "string" },
                    "filecontent_base64": { "type": "string" },
                    "item_id": { "type": "integer", "minimum": 0, "default": 0 }
                },
                "required": ["filename", "filecontent_base64"]
            })),
            write_annotations(false),
        ),
        tool_def(
            "save_assignment_grade",
            "Save assignment grade",
            "Saves a grade and optional feedback comment for a student assignment submission (teacher/grader permissions required).",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "assignment_id": { "type": "integer", "minimum": 1 },
                    "user_id": { "type": "integer", "minimum": 1 },
                    "grade": { "type": "number" },
                    "comment": { "type": "string" },
                    "attempt_number": { "type": "integer", "default": -1 },
                    "add_attempt": { "type": "boolean", "default": false },
                    "workflow_state": { "type": "string", "default": "" },
                    "apply_to_all": { "type": "boolean", "default": false }
                },
                "required": ["assignment_id", "user_id", "grade"]
            })),
            write_annotations(true),
        ),
        tool_def(
            "view_quiz",
            "Record quiz view",
            "Records that the current user viewed a Moodle quiz (may satisfy activity-completion requirements).",
            with_site_prop(json!({
                "type": "object",
                "properties": { "quiz_id": { "type": "integer", "minimum": 1 } },
                "required": ["quiz_id"]
            })),
            write_annotations(false),
        ),
        tool_def(
            "start_quiz_attempt",
            "Start quiz attempt",
            "Starts a new quiz attempt.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "quiz_id": { "type": "integer", "minimum": 1 },
                    "force_new": { "type": "boolean", "default": false },
                    "preflight_data": nv_array_schema()
                },
                "required": ["quiz_id"]
            })),
            write_annotations(false),
        ),
        tool_def(
            "save_quiz_answers",
            "Save quiz answers",
            "Saves in-progress answers for an active quiz attempt. Use exact control names and sequencecheck from get_quiz_attempt_data.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "attempt_id": { "type": "integer", "minimum": 1 },
                    "data": nv_array_schema(),
                    "preflight_data": nv_array_schema()
                },
                "required": ["attempt_id", "data"]
            })),
            write_annotations(false),
        ),
        tool_def(
            "finish_quiz_attempt",
            "Finish quiz attempt",
            "Processes and optionally finishes a Moodle quiz attempt.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "attempt_id": { "type": "integer", "minimum": 1 },
                    "finish_attempt": { "type": "boolean", "default": true },
                    "time_up": { "type": "boolean", "default": false },
                    "data": nv_array_schema(),
                    "preflight_data": nv_array_schema()
                },
                "required": ["attempt_id"]
            })),
            write_annotations(true),
        ),
        tool_def(
            "start_feedback",
            "Start feedback response",
            "Starts or resumes a Moodle feedback activity and returns the starting page number.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "feedback_id": { "type": "integer", "minimum": 1 },
                    "course_id": { "type": "integer", "minimum": 1 }
                },
                "required": ["feedback_id", "course_id"]
            })),
            write_annotations(false),
        ),
        tool_def(
            "submit_feedback_page",
            "Submit feedback page",
            "Submits responses for a page of a Moodle feedback survey.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "feedback_id": { "type": "integer", "minimum": 1 },
                    "course_id": { "type": "integer", "minimum": 1 },
                    "page": { "type": "integer", "minimum": 0 },
                    "go_previous": { "type": "boolean", "default": false },
                    "responses": nv_array_schema()
                },
                "required": ["feedback_id", "course_id", "page"]
            })),
            write_annotations(true),
        ),
        tool_def(
            "submit_choice",
            "Submit choice response",
            "Submits selected option ids for a Moodle choice poll.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "choice_id": { "type": "integer", "minimum": 1 },
                    "option_ids": { "type": "array", "items": { "type": "integer", "minimum": 1 }, "minItems": 1 }
                },
                "required": ["choice_id", "option_ids"]
            })),
            write_annotations(true),
        ),
        tool_def(
            "send_message",
            "Send Moodle instant message",
            "Sends an instant message to a Moodle user id.",
            with_site_prop(json!({
                "type": "object",
                "properties": {
                    "to_user_id": { "type": "integer", "minimum": 1 },
                    "text": { "type": "string" },
                    "text_format": { "type": "integer", "default": 1 }
                },
                "required": ["to_user_id", "text"]
            })),
            write_annotations(true),
        ),
    ]
}

pub fn map_moodle_error(err: MoodleError) -> ToolError {
    match err {
        MoodleError::NotConfigured(msg) => ToolError::NotConfigured(msg.to_string()),
        MoodleError::InvalidConfig(msg) => ToolError::InvalidInput(msg.to_string()),
        MoodleError::InvalidSite(msg) => ToolError::InvalidInput(msg),
        other => ToolError::Upstream(other.to_string()),
    }
}

pub fn extract_site_arg(arguments: &str) -> Result<Option<String>, ToolError> {
    let trimmed = if arguments.trim().is_empty() {
        "{}"
    } else {
        arguments
    };
    let parsed: Value = serde_json::from_str(trimmed)
        .map_err(|e| ToolError::InvalidInput(format!("invalid arguments: {e}")))?;
    let Some(obj) = parsed.as_object() else {
        return Err(ToolError::InvalidInput(
            "arguments must be a JSON object".into(),
        ));
    };
    match obj.get("site") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let clean = s.trim();
            if clean.is_empty() {
                Ok(None)
            } else {
                Ok(Some(clean.to_string()))
            }
        }
        Some(_) => Err(ToolError::InvalidInput(
            "argument 'site' must be a string".into(),
        )),
    }
}

/// Returns sanitized site metadata without tokens, usernames, passwords, or URL paths.
pub fn list_sites_result(
    config: &ModileMultiConfig,
    creds_for_slot: impl Fn(SiteSlot) -> MoodleCredentials,
) -> Result<CallResult, ToolError> {
    let sites = config.configured_sites().map_err(map_moodle_error)?;
    let default_slot = config.resolve_site(None).map_err(map_moodle_error)?.slot;
    let default_id = config.default_site_identifier().map_err(map_moodle_error)?;

    let mut entries = Vec::with_capacity(sites.len());
    for site in sites {
        let host = site.host().map_err(map_moodle_error)?;
        let creds = creds_for_slot(site.slot);
        entries.push(json!({
            "slot": site.slot.slot_name(),
            "alias": site.alias,
            "host": host,
            "service": site.config.service_shortname(),
            "is_default": site.slot == default_slot,
            "auth_mode": creds.auth_mode(),
        }));
    }
    Ok(text_result(
        json!({
            "default_site": default_id,
            "sites": entries,
        })
        .to_string(),
    ))
}

#[derive(Debug, Default, Deserialize)]
struct DeadlineArgs {
    #[serde(default)]
    all_sites: bool,
    from_timestamp: Option<u64>,
    to_timestamp: Option<u64>,
    #[serde(default)]
    include_undated: bool,
    #[serde(default)]
    kinds: Vec<String>,
    #[serde(default)]
    course_ids: Vec<u64>,
}

pub fn dispatch_multi_site_tool(
    name: &str,
    arguments: &str,
    config: &ModileMultiConfig,
    creds_for_slot: impl Fn(SiteSlot) -> MoodleCredentials,
    http: &dyn MoodleHttp,
) -> Result<CallResult, ToolError> {
    if name == "list_sites" {
        return list_sites_result(config, creds_for_slot);
    }
    if name == "list_upcoming_deadlines" {
        let args: DeadlineArgs = parse_args(arguments)?;
        if args.all_sites {
            let sites = config.configured_sites().map_err(map_moodle_error)?;
            let mut deadlines = Vec::new();
            let mut warnings = Vec::new();
            for site in sites {
                let creds = creds_for_slot(site.slot);
                let token_creds =
                    TokenCredentials::new(creds.token.clone(), creds.has_password_credentials());
                let label = site.identifier().to_string();
                let res = call_with_token_recovery(
                    &token_creds,
                    true,
                    |tok| {
                        collect_site_deadlines(&site.config, tok, &label, &args, http)
                            .map_err(DispatchError::from)
                    },
                    |err| match err {
                        DispatchError::Moodle(e) => e.auth_failure_kind(),
                        DispatchError::Tool(_) => AuthFailureKind::NotAuth,
                    },
                    || fetch_login_token(&site.config, &creds, http).map_err(DispatchError::Moodle),
                );
                match res {
                    Ok((mut items, mut site_warnings)) => {
                        deadlines.append(&mut items);
                        for w in site_warnings.drain(..) {
                            warnings.push(format!("[{label}] {w}"));
                        }
                    }
                    Err(err) => {
                        warnings.push(format!("[{label}] {:?}", err.into_tool_error()));
                    }
                }
            }
            sort_deadlines(&mut deadlines);
            return Ok(text_result(
                json!({
                    "all_sites": true,
                    "deadlines": deadlines,
                    "warnings": warnings,
                })
                .to_string(),
            ));
        }
    }
    let requested_site = extract_site_arg(arguments)?;
    let resolved = config
        .resolve_site(requested_site.as_deref())
        .map_err(map_moodle_error)?;
    let creds = creds_for_slot(resolved.slot);
    dispatch_tool_with_recovery(name, arguments, &resolved.config, &creds, http)
}

pub(crate) fn parse_args<T: for<'de> Deserialize<'de>>(raw: &str) -> Result<T, ToolError> {
    let trimmed = if raw.trim().is_empty() { "{}" } else { raw };
    serde_json::from_str(trimmed)
        .map_err(|e| ToolError::InvalidInput(format!("invalid arguments: {e}")))
}

fn bool_param(v: bool) -> &'static str {
    if v { "1" } else { "0" }
}

fn to_nv_pairs(items: Vec<NameValueArg>) -> Vec<(String, String)> {
    items.into_iter().map(|i| (i.name, i.value)).collect()
}

fn opt_u64_positive(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_u64).filter(|n| *n > 0)
}

fn sanitize_url_opt(v: Option<&Value>) -> Value {
    match v.and_then(Value::as_str) {
        Some(url) => Value::String(strip_token_query(url)),
        None => Value::Null,
    }
}

fn file_matches_type(filename: &str, mimetype: &str, filters: &[String]) -> bool {
    if filters.is_empty() {
        return true;
    }
    let fname_lower = filename.to_ascii_lowercase();
    let mime_lower = mimetype.to_ascii_lowercase();
    filters.iter().any(|raw| {
        let f = raw.trim().trim_start_matches('.').to_ascii_lowercase();
        if f.is_empty() {
            return true;
        }
        if f.contains('/') {
            mime_lower == f || mime_lower.starts_with(&format!("{f};"))
        } else {
            fname_lower.ends_with(&format!(".{f}")) || mime_lower.contains(&f)
        }
    })
}

fn filter_course_materials(
    sections: &Value,
    file_types: &[String],
    name_contains: Option<&str>,
) -> Value {
    let needle = name_contains
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let mut materials = Vec::new();
    if let Some(section_arr) = sections.as_array() {
        for section in section_arr {
            let section_name = section
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let Some(modules) = section.get("modules").and_then(Value::as_array) else {
                continue;
            };
            for module in modules {
                let modname = module.get("modname").and_then(Value::as_str).unwrap_or("");
                if !matches!(modname, "resource" | "folder" | "url" | "page") {
                    continue;
                }
                let module_name = module.get("name").and_then(Value::as_str).unwrap_or("");
                let raw_contents = module
                    .get("contents")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut filtered_contents = Vec::new();
                for item in raw_contents {
                    let filename = item.get("filename").and_then(Value::as_str).unwrap_or("");
                    let mimetype = item.get("mimetype").and_then(Value::as_str).unwrap_or("");
                    if !file_matches_type(filename, mimetype, file_types) {
                        continue;
                    }
                    if let Some(ref q) = needle {
                        let matched = section_name.to_ascii_lowercase().contains(q)
                            || module_name.to_ascii_lowercase().contains(q)
                            || filename.to_ascii_lowercase().contains(q);
                        if !matched {
                            continue;
                        }
                    }
                    let mut clean = item.clone();
                    if let Some(obj) = clean.as_object_mut()
                        && let Some(u) = obj.get("fileurl").cloned()
                    {
                        obj.insert("fileurl".to_string(), sanitize_url_opt(Some(&u)));
                    }
                    filtered_contents.push(clean);
                }
                if (!file_types.is_empty() || needle.is_some()) && filtered_contents.is_empty() {
                    if !file_types.is_empty() {
                        continue;
                    }
                    if let Some(ref q) = needle {
                        let matched = section_name.to_ascii_lowercase().contains(q)
                            || module_name.to_ascii_lowercase().contains(q);
                        if !matched {
                            continue;
                        }
                    }
                }
                materials.push(json!({
                    "section": section_name,
                    "id": module.get("id"),
                    "name": module_name,
                    "modname": modname,
                    "url": sanitize_url_opt(module.get("url")),
                    "contents": filtered_contents,
                }));
            }
        }
    }
    json!({ "materials": materials })
}

fn find_course_file(
    sections: &Value,
    module_id: Option<u64>,
    filename: Option<&str>,
) -> Option<(u64, String, String, String, Option<u64>)> {
    let target_name = filename.map(str::trim).filter(|s| !s.is_empty());
    let mut fallback = None;
    for section in sections.as_array()? {
        let Some(modules) = section.get("modules").and_then(Value::as_array) else {
            continue;
        };
        for module in modules {
            let mid = module.get("id").and_then(Value::as_u64).unwrap_or(0);
            if let Some(want_mid) = module_id
                && mid != want_mid
            {
                continue;
            }
            let Some(contents) = module.get("contents").and_then(Value::as_array) else {
                continue;
            };
            for item in contents {
                let Some(fileurl) = item.get("fileurl").and_then(Value::as_str) else {
                    continue;
                };
                if fileurl.trim().is_empty() {
                    continue;
                }
                let fname = item
                    .get("filename")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mimetype = item
                    .get("mimetype")
                    .and_then(Value::as_str)
                    .unwrap_or("application/octet-stream")
                    .to_string();
                let filesize = item.get("filesize").and_then(Value::as_u64);
                let entry = (mid, fname.clone(), mimetype, fileurl.to_string(), filesize);
                if let Some(want_name) = target_name {
                    if fname == want_name {
                        return Some(entry);
                    }
                    if fallback.is_none() && fname.eq_ignore_ascii_case(want_name) {
                        fallback = Some(entry);
                    }
                } else {
                    return Some(entry);
                }
            }
        }
    }
    fallback
}

fn is_text_material(filename: &str, mimetype: &str) -> bool {
    let mime = mimetype
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime.starts_with("text/")
        || matches!(
            mime.as_str(),
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/x-yaml"
                | "application/csv"
                | "application/xhtml+xml"
        )
    {
        return true;
    }
    let ext = filename
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "txt"
            | "md"
            | "csv"
            | "json"
            | "xml"
            | "html"
            | "htm"
            | "py"
            | "rs"
            | "c"
            | "cpp"
            | "h"
            | "java"
            | "js"
            | "ts"
            | "sh"
            | "toml"
            | "yaml"
            | "yml"
    )
}

fn is_html_material(filename: &str, mimetype: &str) -> bool {
    let mime = mimetype
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let lower = filename.to_ascii_lowercase();
    mime == "text/html"
        || mime == "application/xhtml+xml"
        || lower.ends_with(".html")
        || lower.ends_with(".htm")
}

fn is_image_mime(mimetype: &str) -> Option<&'static str> {
    let mime = mimetype
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" => Some("image/jpeg"),
        "image/webp" => Some("image/webp"),
        "image/gif" => Some("image/gif"),
        _ => None,
    }
}

fn resolve_user_id(
    explicit: Option<u64>,
    config: &ModileConfig,
    token: &str,
    http: &dyn MoodleHttp,
) -> Result<u64, DispatchError> {
    if let Some(uid) = explicit {
        return Ok(uid);
    }
    let site = call_function(config, token, "core_webservice_get_site_info", vec![], http)?;
    site.get("userid")
        .and_then(Value::as_u64)
        .ok_or(DispatchError::Moodle(MoodleError::Decode))
}

fn resolve_enrolled_courses(
    config: &ModileConfig,
    token: &str,
    http: &dyn MoodleHttp,
) -> Result<(u64, Vec<Value>), DispatchError> {
    let site = call_function(config, token, "core_webservice_get_site_info", vec![], http)?;
    let user_id = site
        .get("userid")
        .and_then(Value::as_u64)
        .ok_or(DispatchError::Moodle(MoodleError::Decode))?;
    let courses_val = call_function(
        config,
        token,
        "core_enrol_get_users_courses",
        vec![("userid".into(), user_id.to_string())],
        http,
    )?;
    let courses = courses_val.as_array().cloned().unwrap_or_default();
    Ok((user_id, courses))
}

fn normalize_activities(
    config: &ModileConfig,
    token: &str,
    explicit_course_ids: &[u64],
    kinds_filter: &[String],
    site_label: Option<&str>,
    http: &dyn MoodleHttp,
) -> Result<(Vec<Value>, Vec<String>), DispatchError> {
    let allowed_kinds: BTreeSet<String> = kinds_filter
        .iter()
        .map(|k| k.trim().to_ascii_lowercase())
        .filter(|k| !k.is_empty())
        .collect();
    let wants = |kind: &str| allowed_kinds.is_empty() || allowed_kinds.contains(kind);

    let mut course_names = std::collections::BTreeMap::<u64, String>::new();
    let course_ids: Vec<u64> = if explicit_course_ids.is_empty() {
        let (_, courses) = resolve_enrolled_courses(config, token, http)?;
        courses
            .into_iter()
            .filter_map(|c| {
                let id = c.get("id").and_then(Value::as_u64)?;
                let name = c
                    .get("fullname")
                    .or_else(|| c.get("shortname"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                course_names.insert(id, name);
                Some(id)
            })
            .collect()
    } else {
        explicit_course_ids.to_vec()
    };

    let mut activities = Vec::new();
    let mut warnings = Vec::new();
    if course_ids.is_empty() {
        return Ok((activities, warnings));
    }

    let make_id_params = || {
        let mut p = Vec::new();
        push_indexed(&mut p, "courseids", course_ids.iter().copied());
        p
    };

    if wants("assignment") {
        match call_function(
            config,
            token,
            "mod_assign_get_assignments",
            make_id_params(),
            http,
        ) {
            Ok(resp) => {
                if let Some(courses) = resp.get("courses").and_then(Value::as_array) {
                    for course in courses {
                        let cid = course.get("id").and_then(Value::as_u64).unwrap_or(0);
                        let cname = course_names.get(&cid).cloned().unwrap_or_default();
                        let Some(assigns) = course.get("assignments").and_then(Value::as_array)
                        else {
                            continue;
                        };
                        for a in assigns {
                            let id = a.get("id").and_then(Value::as_u64).unwrap_or(0);
                            let mut obj = json!({
                                "activity_id": format!("assignment:{id}"),
                                "kind": "assignment",
                                "course_id": cid,
                                "course_name": cname,
                                "module_id": a.get("cmid"),
                                "instance_id": id,
                                "title": a.get("name"),
                                "intro_text": a.get("intro").and_then(Value::as_str).map(html_to_text),
                                "opens_at": opt_u64_positive(a.get("allowsubmissionsfromdate")),
                                "due_at": opt_u64_positive(a.get("duedate")),
                                "closes_at": opt_u64_positive(a.get("cutoffdate")),
                            });
                            if let Some(label) = site_label {
                                obj["site"] = Value::String(label.to_string());
                            }
                            activities.push(obj);
                        }
                    }
                }
            }
            Err(err) => warnings.push(format!("assignments unavailable: {err}")),
        }
    }

    if wants("quiz") {
        match call_function(
            config,
            token,
            "mod_quiz_get_quizzes_by_courses",
            make_id_params(),
            http,
        ) {
            Ok(resp) => {
                if let Some(quizzes) = resp.get("quizzes").and_then(Value::as_array) {
                    for q in quizzes {
                        let id = q.get("id").and_then(Value::as_u64).unwrap_or(0);
                        let cid = q.get("course").and_then(Value::as_u64).unwrap_or(0);
                        let cname = course_names.get(&cid).cloned().unwrap_or_default();
                        let close = opt_u64_positive(q.get("timeclose"));
                        let mut obj = json!({
                            "activity_id": format!("quiz:{id}"),
                            "kind": "quiz",
                            "course_id": cid,
                            "course_name": cname,
                            "module_id": q.get("coursemodule"),
                            "instance_id": id,
                            "title": q.get("name"),
                            "intro_text": q.get("intro").and_then(Value::as_str).map(html_to_text),
                            "opens_at": opt_u64_positive(q.get("timeopen")),
                            "due_at": close,
                            "closes_at": close,
                        });
                        if let Some(label) = site_label {
                            obj["site"] = Value::String(label.to_string());
                        }
                        activities.push(obj);
                    }
                }
            }
            Err(err) => warnings.push(format!("quizzes unavailable: {err}")),
        }
    }

    if wants("feedback") {
        match call_function(
            config,
            token,
            "mod_feedback_get_feedbacks_by_courses",
            make_id_params(),
            http,
        ) {
            Ok(resp) => {
                if let Some(feedbacks) = resp.get("feedbacks").and_then(Value::as_array) {
                    for fb in feedbacks {
                        let id = fb.get("id").and_then(Value::as_u64).unwrap_or(0);
                        let cid = fb.get("course").and_then(Value::as_u64).unwrap_or(0);
                        let cname = course_names.get(&cid).cloned().unwrap_or_default();
                        let close = opt_u64_positive(fb.get("timeclose"));
                        let mut obj = json!({
                            "activity_id": format!("feedback:{id}"),
                            "kind": "feedback",
                            "course_id": cid,
                            "course_name": cname,
                            "module_id": fb.get("coursemodule"),
                            "instance_id": id,
                            "title": fb.get("name"),
                            "intro_text": fb.get("intro").and_then(Value::as_str).map(html_to_text),
                            "opens_at": opt_u64_positive(fb.get("timeopen")),
                            "due_at": close,
                            "closes_at": close,
                        });
                        if let Some(label) = site_label {
                            obj["site"] = Value::String(label.to_string());
                        }
                        activities.push(obj);
                    }
                }
            }
            Err(err) => warnings.push(format!("feedbacks unavailable: {err}")),
        }
    }

    if wants("choice") {
        match call_function(
            config,
            token,
            "mod_choice_get_choices_by_courses",
            make_id_params(),
            http,
        ) {
            Ok(resp) => {
                if let Some(choices) = resp.get("choices").and_then(Value::as_array) {
                    for ch in choices {
                        let id = ch.get("id").and_then(Value::as_u64).unwrap_or(0);
                        let cid = ch.get("course").and_then(Value::as_u64).unwrap_or(0);
                        let cname = course_names.get(&cid).cloned().unwrap_or_default();
                        let close = opt_u64_positive(ch.get("timeclose"));
                        let mut obj = json!({
                            "activity_id": format!("choice:{id}"),
                            "kind": "choice",
                            "course_id": cid,
                            "course_name": cname,
                            "module_id": ch.get("coursemodule"),
                            "instance_id": id,
                            "title": ch.get("name"),
                            "intro_text": ch.get("intro").and_then(Value::as_str).map(html_to_text),
                            "opens_at": opt_u64_positive(ch.get("timeopen")),
                            "due_at": close,
                            "closes_at": close,
                        });
                        if let Some(label) = site_label {
                            obj["site"] = Value::String(label.to_string());
                        }
                        activities.push(obj);
                    }
                }
            }
            Err(err) => warnings.push(format!("choices unavailable: {err}")),
        }
    }

    sort_deadlines(&mut activities);
    Ok((activities, warnings))
}

fn sort_deadlines(items: &mut [Value]) {
    items.sort_by(|a, b| {
        let da = a.get("due_at").and_then(Value::as_u64).unwrap_or(u64::MAX);
        let db = b.get("due_at").and_then(Value::as_u64).unwrap_or(u64::MAX);
        let ca = a.get("course_id").and_then(Value::as_u64).unwrap_or(0);
        let cb = b.get("course_id").and_then(Value::as_u64).unwrap_or(0);
        let ta = a.get("title").and_then(Value::as_str).unwrap_or("");
        let tb = b.get("title").and_then(Value::as_str).unwrap_or("");
        da.cmp(&db)
            .then_with(|| ca.cmp(&cb))
            .then_with(|| ta.cmp(tb))
    });
}

fn collect_site_deadlines(
    config: &ModileConfig,
    token: &str,
    site_label: &str,
    args: &DeadlineArgs,
    http: &dyn MoodleHttp,
) -> Result<(Vec<Value>, Vec<String>), MoodleError> {
    let (items, warnings) = normalize_activities(
        config,
        token,
        &args.course_ids,
        &args.kinds,
        Some(site_label),
        http,
    )
    .map_err(|e| match e {
        DispatchError::Moodle(m) => m,
        DispatchError::Tool(t) => MoodleError::Transport(format!("{t:?}")),
    })?;
    let filtered = items
        .into_iter()
        .filter(|item| {
            let due = item.get("due_at").and_then(Value::as_u64);
            match due {
                None => args.include_undated,
                Some(ts) => {
                    if let Some(from) = args.from_timestamp
                        && ts < from
                    {
                        return false;
                    }
                    if let Some(to) = args.to_timestamp
                        && ts > to
                    {
                        return false;
                    }
                    true
                }
            }
        })
        .collect();
    Ok((filtered, warnings))
}

fn format_quiz_question(q: &Value, include_html: bool) -> Value {
    let html = q.get("html").and_then(Value::as_str).unwrap_or("");
    let controls = parse_question_controls(html);
    let mut obj = json!({
        "slot": q.get("slot"),
        "number": q.get("questionnumber"),
        "question_type": q.get("type"),
        "page": q.get("page"),
        "status": q.get("status"),
        "state": q.get("state"),
        "flagged": q.get("flagged"),
        "blocked_by_previous": q.get("blockedbyprevious").unwrap_or(&Value::Bool(false)),
        "sequence_check": q.get("sequencecheck"),
        "mark": q.get("mark"),
        "maxmark": q.get("maxmark"),
        "prompt_text": html_to_text(html),
        "controls": controls,
    });
    if include_html {
        obj["prompt_html"] = Value::String(html.to_string());
    }
    obj
}

fn feedback_response_name(item: &Value) -> String {
    if let Some(otherdata) = item.get("otherdata").and_then(Value::as_str)
        && let Ok(data) = serde_json::from_str::<Value>(otherdata)
        && let Some(name) = data.get("name").and_then(Value::as_str)
    {
        return name.to_string();
    }
    let typ = item.get("typ").and_then(Value::as_str).unwrap_or("item");
    let id = item.get("id").and_then(Value::as_u64).unwrap_or(0);
    format!("{typ}_{id}")
}

fn extract_submission_files(status: &Value) -> Value {
    let submission = status
        .get("lastattempt")
        .and_then(|la| la.get("submission"));
    let submission_status = submission
        .and_then(|s| s.get("status"))
        .cloned()
        .unwrap_or(Value::Null);
    let mut files = Vec::new();
    if let Some(plugins) = submission
        .and_then(|s| s.get("plugins"))
        .and_then(Value::as_array)
    {
        for plugin in plugins {
            let Some(fileareas) = plugin.get("fileareas").and_then(Value::as_array) else {
                continue;
            };
            for fa in fileareas {
                let area = fa.get("area").and_then(Value::as_str).unwrap_or("");
                let Some(items) = fa.get("files").and_then(Value::as_array) else {
                    continue;
                };
                for f in items {
                    // Never expose token-bearing fileurl values.
                    files.push(json!({
                        "area": area,
                        "filename": f.get("filename"),
                        "filepath": f.get("filepath"),
                        "filesize": f.get("filesize"),
                        "mimetype": f.get("mimetype"),
                        "timemodified": f.get("timemodified"),
                    }));
                }
            }
        }
    }
    json!({
        "submission_status": submission_status,
        "files": files,
    })
}

fn make_snippet(text: &str, needle_lower: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let lower_text = text.to_ascii_lowercase();
    let start_byte = lower_text.find(needle_lower).unwrap_or(0);
    let start_char = text[..start_byte].chars().count();
    let begin = start_char.saturating_sub(40);
    let end = (start_char + needle_lower.chars().count() + 80).min(chars.len());
    chars[begin..end].iter().collect()
}

enum DispatchError {
    Tool(ToolError),
    Moodle(MoodleError),
}

impl From<ToolError> for DispatchError {
    fn from(err: ToolError) -> Self {
        Self::Tool(err)
    }
}

impl From<MoodleError> for DispatchError {
    fn from(err: MoodleError) -> Self {
        Self::Moodle(err)
    }
}

impl DispatchError {
    fn into_tool_error(self) -> ToolError {
        match self {
            Self::Tool(err) => err,
            Self::Moodle(err) => map_moodle_error(err),
        }
    }
}

fn is_read_only_tool(name: &str) -> bool {
    if let Some(api) = crate::api::find(name) {
        return api.read;
    }
    convenience_tools()
        .into_iter()
        .find(|t| t.name == name)
        .is_some_and(|t| t.annotations.read_only)
}

pub fn dispatch_tool(
    name: &str,
    arguments: &str,
    config: &ModileConfig,
    token: &str,
    http: &dyn MoodleHttp,
) -> Result<CallResult, ToolError> {
    dispatch_tool_raw(name, arguments, config, token, http).map_err(DispatchError::into_tool_error)
}

/// Dispatches a tool using the site's static token when configured, falling back
/// to `login/token.php` once when Moodle rejects the static token and password
/// credentials are available. Write tools retry only on pre-dispatch auth
/// rejection (`webservice_access_exception`).
pub fn dispatch_tool_with_recovery(
    name: &str,
    arguments: &str,
    config: &ModileConfig,
    creds: &MoodleCredentials,
    http: &dyn MoodleHttp,
) -> Result<CallResult, ToolError> {
    let token_creds = TokenCredentials::new(creds.token.clone(), creds.has_password_credentials());
    call_with_token_recovery(
        &token_creds,
        is_read_only_tool(name),
        |tok| dispatch_tool_raw(name, arguments, config, tok, http),
        |err| match err {
            DispatchError::Moodle(e) => e.auth_failure_kind(),
            DispatchError::Tool(_) => AuthFailureKind::NotAuth,
        },
        || fetch_login_token(config, creds, http).map_err(DispatchError::Moodle),
    )
    .map_err(DispatchError::into_tool_error)
}

fn dispatch_tool_raw(
    name: &str,
    arguments: &str,
    config: &ModileConfig,
    token: &str,
    http: &dyn MoodleHttp,
) -> Result<CallResult, DispatchError> {
    let value = match name {
        "get_site_info" => {
            call_function(config, token, "core_webservice_get_site_info", vec![], http)?
        }
        "get_capabilities" => {
            #[derive(Deserialize)]
            struct Args {
                #[serde(default)]
                include_functions: bool,
            }
            let args: Args = parse_args(arguments)?;
            let info = call_function(config, token, "core_webservice_get_site_info", vec![], http)?;
            let funcs: Vec<String> = info
                .get("functions")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|f| f.get("name").and_then(Value::as_str).map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let has = |fn_name: &str| funcs.iter().any(|f| f == fn_name);
            let mut out = json!({
                "sitename": info.get("sitename"),
                "userid": info.get("userid"),
                "fullname": info.get("fullname"),
                "lang": info.get("lang"),
                "function_count": funcs.len(),
                "capabilities": {
                    "assignments": has("mod_assign_get_assignments"),
                    "quiz_read": has("mod_quiz_get_quizzes_by_courses"),
                    "quiz_view": has("mod_quiz_view_quiz"),
                    "quiz_answer": has("mod_quiz_start_attempt")
                        && has("mod_quiz_get_attempt_data")
                        && has("mod_quiz_process_attempt"),
                    "quiz_summary": has("mod_quiz_get_attempt_summary"),
                    "feedback_answer": has("mod_feedback_launch_feedback")
                        && has("mod_feedback_get_page_items")
                        && has("mod_feedback_process_page"),
                    "choice_answer": has("mod_choice_get_choice_options")
                        && has("mod_choice_submit_choice_response"),
                    "forums": has("mod_forum_get_forums_by_courses"),
                    "calendar": has("core_calendar_get_action_events_by_timesort")
                        || has("core_calendar_get_calendar_upcoming_view"),
                    "completion": has("core_completion_get_activities_completion_status"),
                    "notifications": has("message_popup_get_popup_notifications"),
                    "messages": has("core_message_get_conversations"),
                    "timeline_courses": has("core_course_get_enrolled_courses_by_timeline"),
                    "grades": has("core_grades_get_grades"),
                    "student_grades": has("gradereport_user_get_grade_items")
                        || has("gradereport_overview_get_course_grades"),
                }
            });
            if args.include_functions {
                let available: BTreeSet<_> = funcs.iter().map(String::as_str).collect();
                out["api_tools"] = Value::Object(
                    crate::api::APIS
                        .iter()
                        .filter(|api| available.contains(api.function))
                        .map(|api| (api.function.into(), json!(api.name)))
                        .collect(),
                );
                out["functions"] = json!(funcs);
            }
            out
        }
        "list_courses" => {
            #[derive(Deserialize)]
            struct Args {
                user_id: Option<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let user_id = resolve_user_id(args.user_id, config, token, http)?;
            call_function(
                config,
                token,
                "core_enrol_get_users_courses",
                vec![("userid".into(), user_id.to_string())],
                http,
            )?
        }
        "get_timeline_courses" => {
            #[derive(Deserialize)]
            struct Args {
                #[serde(default = "default_inprogress")]
                classification: String,
                #[serde(default)]
                offset: u32,
            }
            fn default_inprogress() -> String {
                "inprogress".into()
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "core_course_get_enrolled_courses_by_timeline",
                vec![
                    ("classification".into(), args.classification),
                    ("offset".into(), args.offset.to_string()),
                ],
                http,
            )?
        }
        "get_courses_by_field" => {
            #[derive(Deserialize)]
            struct Args {
                field: String,
                value: String,
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "core_course_get_courses_by_field",
                vec![("field".into(), args.field), ("value".into(), args.value)],
                http,
            )?
        }
        "get_course_contents" => {
            #[derive(Deserialize)]
            struct Args {
                course_id: u64,
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "core_course_get_contents",
                vec![("courseid".into(), args.course_id.to_string())],
                http,
            )?
        }
        "list_course_materials" => {
            #[derive(Deserialize)]
            struct Args {
                course_id: u64,
                #[serde(default)]
                file_types: Vec<String>,
                name_contains: Option<String>,
            }
            let args: Args = parse_args(arguments)?;
            let contents = call_function(
                config,
                token,
                "core_course_get_contents",
                vec![("courseid".into(), args.course_id.to_string())],
                http,
            )?;
            filter_course_materials(&contents, &args.file_types, args.name_contains.as_deref())
        }
        "get_course_material_content" => {
            #[derive(Deserialize)]
            struct Args {
                course_id: u64,
                module_id: Option<u64>,
                filename: Option<String>,
                #[serde(default = "default_max_bytes")]
                max_bytes: usize,
                #[serde(default)]
                include_raw_html: bool,
            }
            fn default_max_bytes() -> usize {
                DEFAULT_MATERIAL_MAX_BYTES
            }
            let args: Args = parse_args(arguments)?;
            let max_bytes = args.max_bytes.clamp(1, HARD_MATERIAL_MAX_BYTES);
            let contents = call_function(
                config,
                token,
                "core_course_get_contents",
                vec![("courseid".into(), args.course_id.to_string())],
                http,
            )?;
            let Some((module_id, filename, declared_mime, fileurl, filesize)) =
                find_course_file(&contents, args.module_id, args.filename.as_deref())
            else {
                return Err(DispatchError::Tool(ToolError::InvalidInput(
                    "matching course material file not found".into(),
                )));
            };
            if let Some(size) = filesize
                && size as usize > max_bytes
            {
                return Ok(text_result(
                    json!({
                        "course_id": args.course_id,
                        "module_id": module_id,
                        "filename": filename,
                        "mimetype": declared_mime,
                        "bytes": size,
                        "too_large": true,
                        "max_bytes": max_bytes,
                    })
                    .to_string(),
                ));
            }
            let downloaded = download_plugin_file(config, token, &fileurl, http)?;
            let actual_mime = downloaded
                .content_type
                .as_deref()
                .unwrap_or(&declared_mime)
                .to_string();
            let byte_len = downloaded.bytes.len();
            if let Some(img_mime) = is_image_mime(&actual_mime) {
                if byte_len > max_bytes {
                    return Ok(text_result(
                        json!({
                            "course_id": args.course_id,
                            "module_id": module_id,
                            "filename": filename,
                            "mimetype": img_mime,
                            "bytes": byte_len,
                            "too_large": true,
                            "max_bytes": max_bytes,
                        })
                        .to_string(),
                    ));
                }
                let meta = json!({
                    "course_id": args.course_id,
                    "module_id": module_id,
                    "filename": filename,
                    "mimetype": img_mime,
                    "bytes": byte_len,
                    "encoding": "image",
                });
                return Ok(CallResult {
                    content: vec![
                        Content::Text(meta.to_string()),
                        Content::Image((img_mime.to_string(), downloaded.bytes)),
                    ],
                    structured: None,
                    is_error: false,
                });
            }
            if is_text_material(&filename, &actual_mime) {
                if byte_len > max_bytes {
                    return Ok(text_result(
                        json!({
                            "course_id": args.course_id,
                            "module_id": module_id,
                            "filename": filename,
                            "mimetype": actual_mime,
                            "bytes": byte_len,
                            "too_large": true,
                            "max_bytes": max_bytes,
                        })
                        .to_string(),
                    ));
                }
                let raw_text = String::from_utf8_lossy(&downloaded.bytes).into_owned();
                if is_html_material(&filename, &actual_mime) {
                    let mut meta = json!({
                        "course_id": args.course_id,
                        "module_id": module_id,
                        "filename": filename,
                        "mimetype": actual_mime,
                        "bytes": byte_len,
                        "encoding": "html_text",
                        "text": html_to_text(&raw_text),
                    });
                    if args.include_raw_html {
                        meta["raw_html"] = Value::String(raw_text);
                    }
                    meta
                } else {
                    json!({
                        "course_id": args.course_id,
                        "module_id": module_id,
                        "filename": filename,
                        "mimetype": actual_mime,
                        "bytes": byte_len,
                        "encoding": "utf8",
                        "text": raw_text,
                    })
                }
            } else {
                let binary_cap = max_bytes.min(MAX_BINARY_BASE64_BYTES);
                if byte_len > binary_cap {
                    json!({
                        "course_id": args.course_id,
                        "module_id": module_id,
                        "filename": filename,
                        "mimetype": actual_mime,
                        "bytes": byte_len,
                        "too_large": true,
                        "max_bytes": binary_cap,
                    })
                } else {
                    json!({
                        "course_id": args.course_id,
                        "module_id": module_id,
                        "filename": filename,
                        "mimetype": actual_mime,
                        "bytes": byte_len,
                        "encoding": "base64",
                        "content_base64": encode_base64(&downloaded.bytes),
                    })
                }
            }
        }
        "search_course_contents" => {
            #[derive(Deserialize)]
            struct Args {
                query: String,
                #[serde(default)]
                course_ids: Vec<u64>,
                #[serde(default = "default_search_limit")]
                limit: usize,
            }
            fn default_search_limit() -> usize {
                20
            }
            let args: Args = parse_args(arguments)?;
            let query_trimmed = args.query.trim();
            if query_trimmed.is_empty() {
                return Err(DispatchError::Tool(ToolError::InvalidInput(
                    "query must not be empty".into(),
                )));
            }
            let needle = query_trimmed.to_ascii_lowercase();
            let limit = args.limit.clamp(1, MAX_SEARCH_LIMIT);

            let mut target_courses = Vec::<(u64, String)>::new();
            if args.course_ids.is_empty() {
                let (_, courses) = resolve_enrolled_courses(config, token, http)?;
                for c in courses {
                    if let Some(id) = c.get("id").and_then(Value::as_u64) {
                        let name = c
                            .get("fullname")
                            .or_else(|| c.get("shortname"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        target_courses.push((id, name));
                    }
                }
            } else {
                for id in args.course_ids {
                    target_courses.push((id, String::new()));
                }
            }

            let mut matches = Vec::new();
            for (course_id, course_name) in target_courses {
                if matches.len() >= limit {
                    break;
                }
                if !course_name.is_empty() && course_name.to_ascii_lowercase().contains(&needle) {
                    matches.push(json!({
                        "kind": "course",
                        "course_id": course_id,
                        "course_name": course_name,
                        "snippet": make_snippet(&course_name, &needle),
                    }));
                    if matches.len() >= limit {
                        break;
                    }
                }
                let sections = call_function(
                    config,
                    token,
                    "core_course_get_contents",
                    vec![("courseid".into(), course_id.to_string())],
                    http,
                )?;
                let Some(section_arr) = sections.as_array() else {
                    continue;
                };
                for section in section_arr {
                    if matches.len() >= limit {
                        break;
                    }
                    let sec_name = section.get("name").and_then(Value::as_str).unwrap_or("");
                    let sec_summary = section
                        .get("summary")
                        .and_then(Value::as_str)
                        .map(html_to_text)
                        .unwrap_or_default();
                    let sec_hay = format!("{sec_name} {sec_summary}");
                    if sec_hay.to_ascii_lowercase().contains(&needle) {
                        matches.push(json!({
                            "kind": "section",
                            "course_id": course_id,
                            "course_name": course_name,
                            "section": sec_name,
                            "snippet": make_snippet(&sec_hay, &needle),
                        }));
                        if matches.len() >= limit {
                            break;
                        }
                    }
                    let Some(modules) = section.get("modules").and_then(Value::as_array) else {
                        continue;
                    };
                    for module in modules {
                        if matches.len() >= limit {
                            break;
                        }
                        let mod_id = module.get("id").and_then(Value::as_u64);
                        let mod_name = module.get("name").and_then(Value::as_str).unwrap_or("");
                        let mod_type = module.get("modname").and_then(Value::as_str).unwrap_or("");
                        let mod_desc = module
                            .get("description")
                            .and_then(Value::as_str)
                            .map(html_to_text)
                            .unwrap_or_default();
                        let mod_hay = format!("{mod_name} {mod_desc}");
                        if mod_hay.to_ascii_lowercase().contains(&needle) {
                            matches.push(json!({
                                "kind": "module",
                                "course_id": course_id,
                                "course_name": course_name,
                                "section": sec_name,
                                "module_id": mod_id,
                                "modname": mod_type,
                                "title": mod_name,
                                "snippet": make_snippet(&mod_hay, &needle),
                            }));
                            if matches.len() >= limit {
                                break;
                            }
                        }
                        if let Some(contents) = module.get("contents").and_then(Value::as_array) {
                            for f in contents {
                                if matches.len() >= limit {
                                    break;
                                }
                                let fname = f.get("filename").and_then(Value::as_str).unwrap_or("");
                                if fname.to_ascii_lowercase().contains(&needle) {
                                    matches.push(json!({
                                        "kind": "file",
                                        "course_id": course_id,
                                        "course_name": course_name,
                                        "section": sec_name,
                                        "module_id": mod_id,
                                        "title": mod_name,
                                        "filename": fname,
                                        "mimetype": f.get("mimetype"),
                                        "filesize": f.get("filesize"),
                                    }));
                                }
                            }
                        }
                    }
                }
            }
            json!({
                "query": query_trimmed,
                "count": matches.len(),
                "matches": matches,
            })
        }
        "get_enrolled_users" => {
            #[derive(Deserialize)]
            struct Args {
                course_id: u64,
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "core_enrol_get_enrolled_users",
                vec![("courseid".into(), args.course_id.to_string())],
                http,
            )?
        }
        "get_users_by_field" => {
            #[derive(Deserialize)]
            struct Args {
                field: String,
                values: Vec<String>,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = vec![("field".into(), args.field)];
            push_indexed(&mut params, "values", args.values.into_iter());
            call_function(config, token, "core_user_get_users_by_field", params, http)?
        }
        "list_activities" => {
            #[derive(Deserialize)]
            struct Args {
                #[serde(default)]
                course_ids: Vec<u64>,
                #[serde(default)]
                kinds: Vec<String>,
            }
            let args: Args = parse_args(arguments)?;
            let (activities, warnings) =
                normalize_activities(config, token, &args.course_ids, &args.kinds, None, http)?;
            json!({
                "activities": activities,
                "warnings": warnings,
            })
        }
        "list_upcoming_deadlines" => {
            let args: DeadlineArgs = parse_args(arguments)?;
            let (deadlines, warnings) =
                collect_site_deadlines(config, token, "selected", &args, http)?;
            json!({
                "all_sites": false,
                "deadlines": deadlines,
                "warnings": warnings,
            })
        }
        "list_calendar_events" => {
            #[derive(Deserialize)]
            struct Args {
                #[serde(default = "default_mode")]
                mode: String,
                timesort_from: Option<u64>,
                timesort_to: Option<u64>,
                course_id: Option<u64>,
                #[serde(default = "default_limit")]
                limit: u32,
            }
            fn default_mode() -> String {
                "action".into()
            }
            fn default_limit() -> u32 {
                20
            }
            let args: Args = parse_args(arguments)?;
            let limit = args.limit.clamp(1, MAX_LIST_LIMIT);
            if args.mode.eq_ignore_ascii_case("upcoming") {
                let mut params = Vec::new();
                if let Some(cid) = args.course_id {
                    params.push(("courseid".into(), cid.to_string()));
                }
                call_function(
                    config,
                    token,
                    "core_calendar_get_calendar_upcoming_view",
                    params,
                    http,
                )?
            } else {
                let mut params = vec![("limitnum".into(), limit.to_string())];
                if let Some(from) = args.timesort_from {
                    params.push(("timesortfrom".into(), from.to_string()));
                }
                if let Some(to) = args.timesort_to {
                    params.push(("timesortto".into(), to.to_string()));
                }
                call_function(
                    config,
                    token,
                    "core_calendar_get_action_events_by_timesort",
                    params,
                    http,
                )?
            }
        }
        "get_course_completion" => {
            #[derive(Deserialize)]
            struct Args {
                course_id: u64,
                user_id: Option<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let user_id = resolve_user_id(args.user_id, config, token, http)?;
            call_function(
                config,
                token,
                "core_completion_get_activities_completion_status",
                vec![
                    ("courseid".into(), args.course_id.to_string()),
                    ("userid".into(), user_id.to_string()),
                ],
                http,
            )?
        }
        "list_legacy_surveys" => {
            #[derive(Deserialize)]
            struct Args {
                course_id: u64,
            }
            let args: Args = parse_args(arguments)?;
            let sections = call_function(
                config,
                token,
                "core_course_get_contents",
                vec![("courseid".into(), args.course_id.to_string())],
                http,
            )?;
            let mut surveys = Vec::new();
            if let Some(arr) = sections.as_array() {
                for section in arr {
                    let Some(modules) = section.get("modules").and_then(Value::as_array) else {
                        continue;
                    };
                    for m in modules {
                        if m.get("modname").and_then(Value::as_str) != Some("survey") {
                            continue;
                        }
                        let mid = m.get("id").and_then(Value::as_u64).unwrap_or(0);
                        let inst = m.get("instance").and_then(Value::as_u64).unwrap_or(mid);
                        let url = m.get("url").or_else(|| m.get("modurl"));
                        surveys.push(json!({
                            "activity_id": format!("survey:{inst}"),
                            "kind": "survey",
                            "course_id": args.course_id,
                            "module_id": mid,
                            "instance_id": m.get("instance"),
                            "title": m.get("name"),
                            "intro_text": m.get("description").and_then(Value::as_str).map(html_to_text),
                            "url": sanitize_url_opt(url),
                            "api_supported": false,
                        }));
                    }
                }
            }
            json!({ "surveys": surveys })
        }
        "list_assignments" => {
            #[derive(Deserialize)]
            struct Args {
                course_ids: Vec<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = Vec::new();
            push_indexed(&mut params, "courseids", args.course_ids.into_iter());
            call_function(config, token, "mod_assign_get_assignments", params, http)?
        }
        "get_assignment_status" => {
            #[derive(Deserialize)]
            struct Args {
                assignment_id: u64,
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "mod_assign_get_submission_status",
                vec![("assignid".into(), args.assignment_id.to_string())],
                http,
            )?
        }
        "list_submission_files" => {
            #[derive(Deserialize)]
            struct Args {
                assignment_id: u64,
            }
            let args: Args = parse_args(arguments)?;
            let status = call_function(
                config,
                token,
                "mod_assign_get_submission_status",
                vec![("assignid".into(), args.assignment_id.to_string())],
                http,
            )?;
            extract_submission_files(&status)
        }
        "get_grades" => {
            #[derive(Deserialize)]
            struct Args {
                course_id: u64,
                #[serde(default)]
                user_ids: Vec<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = vec![("courseid".into(), args.course_id.to_string())];
            push_indexed(&mut params, "userids", args.user_ids.into_iter());
            call_function(config, token, "core_grades_get_grades", params, http)?
        }
        "get_grade_items" => {
            #[derive(Deserialize)]
            struct Args {
                course_id: u64,
                user_id: Option<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let user_id = resolve_user_id(args.user_id, config, token, http)?;
            call_function(
                config,
                token,
                "gradereport_user_get_grade_items",
                vec![
                    ("courseid".into(), args.course_id.to_string()),
                    ("userid".into(), user_id.to_string()),
                ],
                http,
            )?
        }
        "get_grades_overview" => {
            #[derive(Deserialize)]
            struct Args {
                user_id: Option<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let user_id = resolve_user_id(args.user_id, config, token, http)?;
            call_function(
                config,
                token,
                "gradereport_overview_get_course_grades",
                vec![("userid".into(), user_id.to_string())],
                http,
            )?
        }
        "list_quizzes" => {
            #[derive(Deserialize)]
            struct Args {
                course_ids: Vec<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = Vec::new();
            push_indexed(&mut params, "courseids", args.course_ids.into_iter());
            call_function(
                config,
                token,
                "mod_quiz_get_quizzes_by_courses",
                params,
                http,
            )?
        }
        "get_quiz_access_info" => {
            #[derive(Deserialize)]
            struct Args {
                quiz_id: u64,
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "mod_quiz_get_quiz_access_information",
                vec![("quizid".into(), args.quiz_id.to_string())],
                http,
            )?
        }
        "inspect_quiz" => {
            #[derive(Deserialize)]
            struct Args {
                quiz_id: u64,
                course_id: Option<u64>,
                user_id: Option<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let (resolved_user_id, course_ids) = match (args.user_id, args.course_id) {
                (Some(uid), Some(cid)) => (uid, vec![cid]),
                (opt_uid, opt_cid) => {
                    let (uid, courses) = resolve_enrolled_courses(config, token, http)?;
                    let cids = match opt_cid {
                        Some(cid) => vec![cid],
                        None => courses
                            .iter()
                            .filter_map(|c| c.get("id").and_then(Value::as_u64))
                            .collect(),
                    };
                    (opt_uid.unwrap_or(uid), cids)
                }
            };
            let mut quiz_params = Vec::new();
            push_indexed(&mut quiz_params, "courseids", course_ids.into_iter());
            let quizzes = call_function(
                config,
                token,
                "mod_quiz_get_quizzes_by_courses",
                quiz_params,
                http,
            )?;
            let quiz = quizzes
                .get("quizzes")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find(|q| q.get("id").and_then(Value::as_u64) == Some(args.quiz_id))
                        .cloned()
                });
            let access = call_function(
                config,
                token,
                "mod_quiz_get_quiz_access_information",
                vec![("quizid".into(), args.quiz_id.to_string())],
                http,
            )?;
            let attempts = call_function(
                config,
                token,
                "mod_quiz_get_user_attempts",
                vec![
                    ("quizid".into(), args.quiz_id.to_string()),
                    ("userid".into(), resolved_user_id.to_string()),
                    ("status".into(), "all".into()),
                ],
                http,
            )?;
            json!({
                "quiz_id": args.quiz_id,
                "quiz": quiz,
                "access": access,
                "attempts": attempts.get("attempts").cloned().unwrap_or_else(|| json!([])),
                "warnings": attempts.get("warnings").cloned().unwrap_or_else(|| json!([])),
            })
        }
        "list_quiz_attempts" => {
            #[derive(Deserialize)]
            struct Args {
                quiz_id: u64,
                user_id: Option<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let user_id = resolve_user_id(args.user_id, config, token, http)?;
            call_function(
                config,
                token,
                "mod_quiz_get_user_attempts",
                vec![
                    ("quizid".into(), args.quiz_id.to_string()),
                    ("userid".into(), user_id.to_string()),
                    ("status".into(), "all".into()),
                ],
                http,
            )?
        }
        "get_quiz_attempt_data" => {
            #[derive(Deserialize)]
            struct Args {
                attempt_id: u64,
                #[serde(default)]
                page: u64,
                #[serde(default)]
                preflight_data: Vec<NameValueArg>,
                #[serde(default)]
                include_html: bool,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = vec![
                ("attemptid".into(), args.attempt_id.to_string()),
                ("page".into(), args.page.to_string()),
            ];
            push_name_values(
                &mut params,
                "preflightdata",
                &to_nv_pairs(args.preflight_data),
            );
            let resp = call_function(config, token, "mod_quiz_get_attempt_data", params, http)?;
            let raw_questions = resp
                .get("questions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let revision = raw_questions
                .iter()
                .map(|q| {
                    let slot = q.get("slot").and_then(Value::as_u64).unwrap_or(0);
                    let seq = q.get("sequencecheck").and_then(Value::as_u64).unwrap_or(0);
                    format!("{slot}:{seq}")
                })
                .collect::<Vec<_>>()
                .join(",");
            let questions: Vec<Value> = raw_questions
                .iter()
                .map(|q| format_quiz_question(q, args.include_html))
                .collect();
            json!({
                "attempt": resp.get("attempt"),
                "page": args.page,
                "next_page": resp.get("nextpage"),
                "messages": resp.get("messages").cloned().unwrap_or_else(|| json!([])),
                "revision": revision,
                "questions": questions,
                "warnings": resp.get("warnings").cloned().unwrap_or_else(|| json!([])),
            })
        }
        "get_quiz_attempt_summary" => {
            #[derive(Deserialize)]
            struct Args {
                attempt_id: u64,
                #[serde(default)]
                preflight_data: Vec<NameValueArg>,
                #[serde(default)]
                include_html: bool,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = vec![("attemptid".into(), args.attempt_id.to_string())];
            push_name_values(
                &mut params,
                "preflightdata",
                &to_nv_pairs(args.preflight_data),
            );
            let resp = call_function(config, token, "mod_quiz_get_attempt_summary", params, http)?;
            let questions: Vec<Value> = resp
                .get("questions")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|q| {
                            let mut obj = json!({
                                "slot": q.get("slot"),
                                "number": q.get("questionnumber"),
                                "question_type": q.get("type"),
                                "page": q.get("page"),
                                "status": q.get("status"),
                                "state": q.get("state"),
                                "flagged": q.get("flagged"),
                                "blocked_by_previous": q.get("blockedbyprevious").unwrap_or(&Value::Bool(false)),
                                "sequence_check": q.get("sequencecheck"),
                                "mark": q.get("mark"),
                                "maxmark": q.get("maxmark"),
                            });
                            if args.include_html {
                                obj["html"] = q.get("html").cloned().unwrap_or(Value::Null);
                            }
                            obj
                        })
                        .collect()
                })
                .unwrap_or_default();
            json!({
                "attempt_id": args.attempt_id,
                "questions": questions,
                "warnings": resp.get("warnings").cloned().unwrap_or_else(|| json!([])),
            })
        }
        "get_quiz_attempt_review" => {
            #[derive(Deserialize)]
            struct Args {
                attempt_id: u64,
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "mod_quiz_get_attempt_review",
                vec![("attemptid".into(), args.attempt_id.to_string())],
                http,
            )?
        }
        "list_feedbacks" => {
            #[derive(Deserialize)]
            struct Args {
                course_ids: Vec<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = Vec::new();
            push_indexed(&mut params, "courseids", args.course_ids.into_iter());
            call_function(
                config,
                token,
                "mod_feedback_get_feedbacks_by_courses",
                params,
                http,
            )?
        }
        "get_feedback_access_info" => {
            #[derive(Deserialize)]
            struct Args {
                feedback_id: u64,
                course_id: u64,
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "mod_feedback_get_feedback_access_information",
                vec![
                    ("feedbackid".into(), args.feedback_id.to_string()),
                    ("courseid".into(), args.course_id.to_string()),
                ],
                http,
            )?
        }
        "get_feedback_page" => {
            #[derive(Deserialize)]
            struct Args {
                feedback_id: u64,
                course_id: u64,
                #[serde(default)]
                page: u64,
            }
            let args: Args = parse_args(arguments)?;
            let resp = call_function(
                config,
                token,
                "mod_feedback_get_page_items",
                vec![
                    ("feedbackid".into(), args.feedback_id.to_string()),
                    ("page".into(), args.page.to_string()),
                    ("courseid".into(), args.course_id.to_string()),
                ],
                http,
            )?;
            let items = resp
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let suggested_response_names: Vec<String> = items
                .iter()
                .filter(|item| item.get("hasvalue").and_then(Value::as_u64).unwrap_or(0) != 0)
                .map(feedback_response_name)
                .collect();
            let revision = items
                .iter()
                .map(|item| {
                    item.get("id")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        .to_string()
                })
                .collect::<Vec<_>>()
                .join(",");
            json!({
                "feedback_id": args.feedback_id,
                "course_id": args.course_id,
                "page": args.page,
                "has_previous": resp.get("hasprevpage").unwrap_or(&Value::Bool(false)),
                "has_next": resp.get("hasnextpage").unwrap_or(&Value::Bool(false)),
                "items": items,
                "suggested_response_names": suggested_response_names,
                "revision": revision,
                "warnings": resp.get("warnings").cloned().unwrap_or_else(|| json!([])),
            })
        }
        "list_choices" => {
            #[derive(Deserialize)]
            struct Args {
                course_ids: Vec<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = Vec::new();
            push_indexed(&mut params, "courseids", args.course_ids.into_iter());
            call_function(
                config,
                token,
                "mod_choice_get_choices_by_courses",
                params,
                http,
            )?
        }
        "get_choice_options" => {
            #[derive(Deserialize)]
            struct Args {
                choice_id: u64,
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "mod_choice_get_choice_options",
                vec![("choiceid".into(), args.choice_id.to_string())],
                http,
            )?
        }
        "list_forums" => {
            #[derive(Deserialize)]
            struct Args {
                #[serde(default)]
                course_ids: Vec<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let cids = if args.course_ids.is_empty() {
                let (_, courses) = resolve_enrolled_courses(config, token, http)?;
                courses
                    .into_iter()
                    .filter_map(|c| c.get("id").and_then(Value::as_u64))
                    .collect()
            } else {
                args.course_ids
            };
            if cids.is_empty() {
                json!([])
            } else {
                let mut params = Vec::new();
                push_indexed(&mut params, "courseids", cids.into_iter());
                call_function(
                    config,
                    token,
                    "mod_forum_get_forums_by_courses",
                    params,
                    http,
                )?
            }
        }
        "list_forum_discussions" => {
            #[derive(Deserialize)]
            struct Args {
                forum_id: u64,
                #[serde(default)]
                page: u32,
                #[serde(default = "default_per_page")]
                per_page: u32,
            }
            fn default_per_page() -> u32 {
                20
            }
            let args: Args = parse_args(arguments)?;
            let per_page = args.per_page.clamp(1, MAX_LIST_LIMIT);
            call_function(
                config,
                token,
                "mod_forum_get_forum_discussions",
                vec![
                    ("forumid".into(), args.forum_id.to_string()),
                    ("page".into(), args.page.to_string()),
                    ("perpage".into(), per_page.to_string()),
                ],
                http,
            )?
        }
        "get_forum_discussion_posts" => {
            #[derive(Deserialize)]
            struct Args {
                discussion_id: u64,
                #[serde(default)]
                include_html: bool,
            }
            let args: Args = parse_args(arguments)?;
            let mut resp = call_function(
                config,
                token,
                "mod_forum_get_forum_discussion_posts",
                vec![("discussionid".into(), args.discussion_id.to_string())],
                http,
            )?;
            if let Some(posts) = resp.get_mut("posts").and_then(Value::as_array_mut) {
                for post in posts {
                    if let Some(obj) = post.as_object_mut() {
                        let raw_msg = obj
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        obj.insert(
                            "message_text".to_string(),
                            Value::String(html_to_text(&raw_msg)),
                        );
                        if !args.include_html {
                            obj.remove("message");
                        }
                    }
                }
            }
            resp
        }
        "list_notifications" => {
            #[derive(Deserialize)]
            struct Args {
                user_id: Option<u64>,
                #[serde(default = "default_true")]
                newest_first: bool,
                #[serde(default = "default_limit")]
                limit: u32,
                #[serde(default)]
                offset: u32,
            }
            fn default_true() -> bool {
                true
            }
            fn default_limit() -> u32 {
                20
            }
            let args: Args = parse_args(arguments)?;
            let user_id = resolve_user_id(args.user_id, config, token, http)?;
            let limit = args.limit.clamp(1, MAX_LIST_LIMIT);
            call_function(
                config,
                token,
                "message_popup_get_popup_notifications",
                vec![
                    ("useridto".into(), user_id.to_string()),
                    ("newestfirst".into(), bool_param(args.newest_first).into()),
                    ("limit".into(), limit.to_string()),
                    ("offset".into(), args.offset.to_string()),
                ],
                http,
            )?
        }
        "list_messages" => {
            #[derive(Deserialize)]
            struct Args {
                user_id: Option<u64>,
                #[serde(default)]
                limit_from: u32,
                #[serde(default = "default_limit")]
                limit_num: u32,
            }
            fn default_limit() -> u32 {
                20
            }
            let args: Args = parse_args(arguments)?;
            let user_id = resolve_user_id(args.user_id, config, token, http)?;
            let limit_num = args.limit_num.clamp(1, MAX_LIST_LIMIT);
            call_function(
                config,
                token,
                "core_message_get_conversations",
                vec![
                    ("userid".into(), user_id.to_string()),
                    ("limitfrom".into(), args.limit_from.to_string()),
                    ("limitnum".into(), limit_num.to_string()),
                ],
                http,
            )?
        }
        // --- 12 write / submit tools ---
        "save_assignment_draft" => {
            #[derive(Deserialize)]
            struct Args {
                assignment_id: u64,
                online_text: Option<String>,
                file_item_id: Option<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = vec![("assignmentid".into(), args.assignment_id.to_string())];
            if let Some(text) = args.online_text {
                params.push(("plugindata[onlinetext_editor][text]".into(), text));
                params.push(("plugindata[onlinetext_editor][format]".into(), "1".into()));
                params.push(("plugindata[onlinetext_editor][itemid]".into(), "0".into()));
            }
            if let Some(item_id) = args.file_item_id {
                params.push(("plugindata[files_filemanager]".into(), item_id.to_string()));
            }
            call_function(config, token, "mod_assign_save_submission", params, http)?
        }
        "submit_assignment" => {
            #[derive(Deserialize)]
            struct Args {
                assignment_id: u64,
                #[serde(default = "default_true")]
                accept_submission_statement: bool,
            }
            fn default_true() -> bool {
                true
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "mod_assign_submit_for_grading",
                vec![
                    ("assignmentid".into(), args.assignment_id.to_string()),
                    (
                        "acceptsubmissionstatement".into(),
                        bool_param(args.accept_submission_statement).into(),
                    ),
                ],
                http,
            )?
        }
        "upload_assignment_file" => {
            #[derive(Deserialize)]
            struct Args {
                filename: String,
                filecontent_base64: String,
                #[serde(default)]
                item_id: u64,
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "core_files_upload",
                vec![
                    ("contextid".into(), "0".into()),
                    ("component".into(), "user".into()),
                    ("filearea".into(), "draft".into()),
                    ("itemid".into(), args.item_id.to_string()),
                    ("filepath".into(), "/".into()),
                    ("filename".into(), args.filename),
                    ("filecontent".into(), args.filecontent_base64),
                ],
                http,
            )?
        }
        "save_assignment_grade" => {
            #[derive(Deserialize)]
            struct Args {
                assignment_id: u64,
                user_id: u64,
                grade: f64,
                comment: Option<String>,
                #[serde(default = "default_attempt_number")]
                attempt_number: i64,
                #[serde(default)]
                add_attempt: bool,
                #[serde(default)]
                workflow_state: String,
                #[serde(default)]
                apply_to_all: bool,
            }
            fn default_attempt_number() -> i64 {
                -1
            }
            let args: Args = parse_args(arguments)?;
            let mut params = vec![
                ("assignmentid".into(), args.assignment_id.to_string()),
                ("userid".into(), args.user_id.to_string()),
                ("grade".into(), args.grade.to_string()),
                ("attemptnumber".into(), args.attempt_number.to_string()),
                ("addattempt".into(), bool_param(args.add_attempt).into()),
                ("workflowstate".into(), args.workflow_state),
                ("applytoall".into(), bool_param(args.apply_to_all).into()),
            ];
            if let Some(comment) = args.comment {
                params.push((
                    "plugindata[assignfeedbackcomments_editor][text]".into(),
                    comment,
                ));
                params.push((
                    "plugindata[assignfeedbackcomments_editor][format]".into(),
                    "1".into(),
                ));
            }
            call_function(config, token, "mod_assign_save_grade", params, http)?
        }
        "view_quiz" => {
            #[derive(Deserialize)]
            struct Args {
                quiz_id: u64,
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "mod_quiz_view_quiz",
                vec![("quizid".into(), args.quiz_id.to_string())],
                http,
            )?
        }
        "start_quiz_attempt" => {
            #[derive(Deserialize)]
            struct Args {
                quiz_id: u64,
                #[serde(default)]
                force_new: bool,
                #[serde(default)]
                preflight_data: Vec<NameValueArg>,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = vec![
                ("quizid".into(), args.quiz_id.to_string()),
                ("forcenew".into(), bool_param(args.force_new).into()),
            ];
            push_name_values(
                &mut params,
                "preflightdata",
                &to_nv_pairs(args.preflight_data),
            );
            call_function(config, token, "mod_quiz_start_attempt", params, http)?
        }
        "save_quiz_answers" => {
            #[derive(Deserialize)]
            struct Args {
                attempt_id: u64,
                data: Vec<NameValueArg>,
                #[serde(default)]
                preflight_data: Vec<NameValueArg>,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = vec![("attemptid".into(), args.attempt_id.to_string())];
            push_name_values(&mut params, "data", &to_nv_pairs(args.data));
            push_name_values(
                &mut params,
                "preflightdata",
                &to_nv_pairs(args.preflight_data),
            );
            call_function(config, token, "mod_quiz_save_attempt", params, http)?
        }
        "finish_quiz_attempt" => {
            #[derive(Deserialize)]
            struct Args {
                attempt_id: u64,
                #[serde(default = "default_true")]
                finish_attempt: bool,
                #[serde(default)]
                time_up: bool,
                #[serde(default)]
                data: Vec<NameValueArg>,
                #[serde(default)]
                preflight_data: Vec<NameValueArg>,
            }
            fn default_true() -> bool {
                true
            }
            let args: Args = parse_args(arguments)?;
            let mut params = vec![
                ("attemptid".into(), args.attempt_id.to_string()),
                (
                    "finishattempt".into(),
                    bool_param(args.finish_attempt).into(),
                ),
                ("timeup".into(), bool_param(args.time_up).into()),
            ];
            push_name_values(&mut params, "data", &to_nv_pairs(args.data));
            push_name_values(
                &mut params,
                "preflightdata",
                &to_nv_pairs(args.preflight_data),
            );
            call_function(config, token, "mod_quiz_process_attempt", params, http)?
        }
        "start_feedback" => {
            #[derive(Deserialize)]
            struct Args {
                feedback_id: u64,
                course_id: u64,
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "mod_feedback_launch_feedback",
                vec![
                    ("feedbackid".into(), args.feedback_id.to_string()),
                    ("courseid".into(), args.course_id.to_string()),
                ],
                http,
            )?
        }
        "submit_feedback_page" => {
            #[derive(Deserialize)]
            struct Args {
                feedback_id: u64,
                course_id: u64,
                page: u64,
                #[serde(default)]
                go_previous: bool,
                #[serde(default)]
                responses: Vec<NameValueArg>,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = vec![
                ("feedbackid".into(), args.feedback_id.to_string()),
                ("courseid".into(), args.course_id.to_string()),
                ("page".into(), args.page.to_string()),
                ("goprevious".into(), bool_param(args.go_previous).into()),
            ];
            push_name_values(&mut params, "responses", &to_nv_pairs(args.responses));
            call_function(config, token, "mod_feedback_process_page", params, http)?
        }
        "submit_choice" => {
            #[derive(Deserialize)]
            struct Args {
                choice_id: u64,
                option_ids: Vec<u64>,
            }
            let args: Args = parse_args(arguments)?;
            let mut params = vec![("choiceid".into(), args.choice_id.to_string())];
            push_indexed(&mut params, "responses", args.option_ids.into_iter());
            call_function(
                config,
                token,
                "mod_choice_submit_choice_response",
                params,
                http,
            )?
        }
        "send_message" => {
            #[derive(Deserialize)]
            struct Args {
                to_user_id: u64,
                text: String,
                #[serde(default = "default_text_format")]
                text_format: u32,
            }
            fn default_text_format() -> u32 {
                1
            }
            let args: Args = parse_args(arguments)?;
            call_function(
                config,
                token,
                "core_message_send_instant_messages",
                vec![
                    ("messages[0][touserid]".into(), args.to_user_id.to_string()),
                    ("messages[0][text]".into(), args.text),
                    (
                        "messages[0][textformat]".into(),
                        args.text_format.to_string(),
                    ),
                ],
                http,
            )?
        }
        other => {
            if let Some(api) = crate::api::find(other) {
                let result =
                    call_function(config, token, api.function, api.form(arguments)?, http)?;
                return Ok(text_result(yadori_plugin_sdk::auth::redact_secrets(
                    &result.to_string(),
                    &[token],
                )));
            }
            return Err(DispatchError::Tool(ToolError::InvalidInput(format!(
                "unknown tool: {other}"
            ))));
        }
    };
    Ok(text_result(value.to_string()))
}
