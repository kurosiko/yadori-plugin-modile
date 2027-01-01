<?php
// Run with a clean, installed Moodle CLI environment, never during a plugin build.
define('CLI_SCRIPT', true);
require $argv[1];
use core_external\external_api;
use core_external\external_single_structure;
use core_external\external_multiple_structure;

function api_schema($param): array {
    if ($param instanceof external_single_structure) {
        $props = [];
        $required = [];
        foreach ($param->keys as $name => $field) {
            if (!preg_match('/^[a-zA-Z0-9_]+$/D', $name)) {
                throw new Exception("Unexpected field $name");
            }
            $props[$name] = api_schema($field);
            if ($field->required === VALUE_REQUIRED) {
                $required[] = $name;
            }
        }
        $schema = ['type'=>'object', 'properties'=>(object)$props, 'additionalProperties'=>false];
        if ($required) {
            $schema['required'] = $required;
        }
        return $schema;
    }
    if ($param instanceof external_multiple_structure) {
        return ['type'=>'array', 'items'=>api_schema($param->content)];
    }
    return ['type'=>match ($param->type) {
        PARAM_INT => 'integer', PARAM_FLOAT => 'number', PARAM_BOOL => 'boolean', default => 'string',
    }];
}

function api_name(string $name): string {
    if (strlen($name) <= 39) {
        return $name;
    }
    $short = preg_replace('/^(core|mod)_/', '', $name);
    if (strlen($short) <= 39) {
        return $short;
    }
    $short = strtr($short, [
        'competencies'=>'comps', 'competency'=>'comp', 'completion'=>'compl',
        'conversation'=>'conv', 'notification'=>'notif', 'assignment'=>'assign',
        'bigbluebuttonbn'=>'bbb', 'classification'=>'class', 'preferences'=>'prefs',
        'enrolled'=>'enrol', 'activity'=>'act', 'framework'=>'fw', 'question'=>'q',
    ]);
    if (strlen($short) <= 39) {
        return $short;
    }
    return match ($name) {
        'core_auth_is_age_digital_consent_verification_enabled' => 'auth_is_consent_age_check_enabled',
        'block_recentlyaccesseditems_get_recent_items' => 'block_get_recently_accessed_items',
        'block_starredcourses_get_starred_courses' => 'block_get_starred_courses',
        'core_calendar_get_calendar_access_information' => 'calendar_get_access_info',
        'core_competency_request_review_of_user_evidence_linked_competencies' => 'comp_request_evidence_review',
        'core_course_add_content_item_to_user_favourites' => 'course_add_favourite_content_item',
        'core_course_get_enrolled_courses_by_timeline_classification' => 'course_get_enrolled_by_timeline',
        'core_course_get_enrolled_courses_with_action_events_by_timeline_classification' => 'course_get_enrolled_events_by_timeline',
        'core_course_remove_content_item_from_user_favourites' => 'course_remove_favourite_content_item',
        'core_courseformat_log_view_overview_information' => 'courseformat_log_overview_view',
        'mod_feedback_get_feedback_access_information' => 'feedback_get_access_info',
        'gradereport_singleview_get_grade_items_for_search_widget' => 'singleview_get_grade_items_for_search',
        'gradingform_guide_grader_gradingpanel_fetch' => 'guide_grading_panel_fetch',
        'gradingform_guide_grader_gradingpanel_store' => 'guide_grading_panel_store',
        'gradingform_rubric_grader_gradingpanel_fetch' => 'rubric_grading_panel_fetch',
        'gradingform_rubric_grader_gradingpanel_store' => 'rubric_grading_panel_store',
        'message_airnotifier_are_notification_preferences_configured' => 'airnotifier_are_preferences_configured',
        'message_airnotifier_is_system_configured' => 'airnotifier_is_system_configured',
        'core_message_data_for_messagearea_search_messages' => 'message_data_for_search_messages',
        'core_message_get_received_contact_requests_count' => 'message_count_received_contact_requests',
        'message_popup_get_unread_popup_notification_count' => 'message_popup_get_unread_count',
        'paygw_paypal_create_transaction_complete' => 'paypal_create_transaction_complete',
        'qbank_columnsortorder_set_columnbank_order' => 'qbank_set_columnbank_order',
        'qbank_columnsortorder_set_hidden_columns' => 'qbank_set_hidden_columns',
        'tool_dataprivacy_bulk_approve_data_requests' => 'privacy_bulk_approve_data_requests',
        'tool_dataprivacy_bulk_deny_data_requests' => 'privacy_bulk_deny_data_requests',
        'tool_dataprivacy_confirm_contexts_for_deletion' => 'privacy_confirm_contexts_for_deletion',
        'tool_dataprivacy_submit_selected_courses_form' => 'privacy_submit_selected_courses_form',
        'tool_lp_data_for_user_competency_summary_in_plan' => 'lp_user_competency_summary_in_plan',
        'tool_lp_data_for_user_competency_summary_in_course' => 'lp_user_competency_summary_in_course',
        'tool_lp_data_for_user_evidence_list_page' => 'lp_data_for_user_evidence_list_page',
        'tool_mobile_get_plugins_supporting_mobile' => 'mobile_get_supported_plugins',
        'tool_templatelibrary_load_canonical_template' => 'templatelibrary_load_canonical_template',
        'mod_workshop_get_workshop_access_information' => 'workshop_get_access_info',
        default => throw new Exception("Choose a short tool name for $name"),
    };

}

$root = dirname(__DIR__);
$manifest = file_get_contents("$root/manifest.json");
$base = json_decode($manifest, true, flags: JSON_THROW_ON_ERROR)['tools'];
$end = array_search('send_message', array_column($base, 'name'), true);
if ($end !== 51) {
    throw new Exception('Check hand-written tools before regeneration');
}
$used = array_fill_keys(array_column(array_slice($base, 0, $end + 1), 'name'), true);
$rows = [];
foreach ($DB->get_records('external_functions', [], 'name') as $record) {
    $fn = external_api::external_function_info($record);
    $ws = $fn->name;
    $name = api_name($ws);
    if (isset($used[$name]) || !preg_match('/^[a-z][a-z0-9_]{0,38}$/D', $name)) {
        throw new Exception("Invalid or duplicate tool $name");
    }
    $used[$name] = true;
    $schema = api_schema($fn->parameters_desc);
    foreach (['site','wsfunction','wstoken','moodlewsrestformat'] as $reserved) {
        if (isset($schema['properties']->$reserved)) {
            throw new Exception("Reserved field $reserved in $ws");
        }
    }
    $schema['properties']->site = ['type'=>'string','description'=>'Site alias or slot from list_sites'];
    $json = json_encode($schema, JSON_THROW_ON_ERROR);
    // Some Moodle functions marked read actually change state (e.g. set_favourite_courses).
    $read = ($fn->type ?? '') === 'read' && preg_match('/_(get|list|search|count)_/', $ws)
        && !preg_match('/_(token[s]?|key|password|secret|login|session)(_|$)/', $ws);
    $rows[$name] = [$ws, $read, $json];
}
ksort($rows, SORT_STRING);
$rust = "// Generated by scripts/generate_api.php from Moodle $CFG->release.\n&[\n";
$entries = [];
foreach ($rows as $name => [$ws, $read, $json]) {
    $flag = $read ? 'true' : 'false';
    $rust .= "    Api { name: \"$name\", function: \"$ws\", read: $flag, schema: r#\"$json\"# },\n";
    $entries[] = '    '.json_encode([
        'name'=>$name, 'title'=>$ws,
        'annotations'=>['readOnlyHint'=>$read, 'destructiveHint'=>!$read, 'idempotentHint'=>$read, 'openWorldHint'=>true],
        'default_policy'=>$read ? 'allow' : 'ask',
    ], JSON_THROW_ON_ERROR);
}
$start = strpos($manifest, '"name": "send_message"');
$cut = strpos($manifest, "\n    }", $start) + 6;
$tail = strpos($manifest, "\n  ],", $cut);
file_put_contents("$root/manifest.json", substr($manifest, 0, $cut).",\n".implode(",\n", $entries).substr($manifest, $tail));
file_put_contents("$root/src/api_catalog.in", $rust."]\n");
