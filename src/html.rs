use std::collections::BTreeMap;

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QuestionOption {
    pub value: String,
    pub label: String,
    pub selected: bool,
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QuestionControl {
    pub name: String,
    pub control_type: String,
    pub label: Option<String>,
    pub options: Vec<QuestionOption>,
    pub current_values: Vec<String>,
    pub required: bool,
}

pub fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';')
            && semi > 0
            && semi <= 12
        {
            let entity = &after_amp[..semi];
            if let Some(decoded) = decode_entity(entity) {
                out.push_str(&decoded);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => return Some("&".to_string()),
        "lt" => return Some("<".to_string()),
        "gt" => return Some(">".to_string()),
        "quot" => return Some("\"".to_string()),
        "apos" => return Some("'".to_string()),
        "nbsp" => return Some(" ".to_string()),
        _ => {}
    }
    if let Some(num) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        let code = u32::from_str_radix(num, 16).ok()?;
        let ch = char::from_u32(code)?;
        return Some(ch.to_string());
    }
    if let Some(num) = entity.strip_prefix('#') {
        let code = num.parse::<u32>().ok()?;
        let ch = char::from_u32(code)?;
        return Some(ch.to_string());
    }
    None
}

pub fn html_to_text(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let bytes = html.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            // HTML comment <!-- ... -->
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                } else {
                    break;
                }
                text.push(' ');
                continue;
            }
            if let Some((tag_name, is_closing, _attrs, end_idx)) = parse_tag(html, i) {
                i = end_idx;
                if !is_closing && matches!(tag_name.as_str(), "script" | "style") {
                    if let Some(close_end) = find_closing_tag_end(html, i, &tag_name) {
                        i = close_end;
                    } else {
                        break;
                    }
                }
                text.push(' ');
                continue;
            }
        }
        let ch = html[i..].chars().next().unwrap();
        text.push(ch);
        i += ch.len_utf8();
    }

    let decoded = decode_html_entities(&text);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn parse_question_controls(html: &str) -> Vec<QuestionControl> {
    let labels = collect_label_texts(html);
    let mut controls = BTreeMap::<String, QuestionControl>::new();
    let mut i = 0;
    let bytes = html.as_bytes();

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let ch = html[i..].chars().next().unwrap();
            i += ch.len_utf8();
            continue;
        }
        if html[i..].starts_with("<!--") {
            if let Some(end) = html[i + 4..].find("-->") {
                i += 4 + end + 3;
                continue;
            }
            break;
        }
        let Some((tag, is_closing, attrs, end_idx)) = parse_tag(html, i) else {
            i += 1;
            continue;
        };
        i = end_idx;
        if is_closing {
            continue;
        }

        match tag.as_str() {
            "script" | "style" => {
                if let Some(close_end) = find_closing_tag_end(html, i, &tag) {
                    i = close_end;
                } else {
                    break;
                }
            }
            "input" => {
                let Some(name) = get_attr(&attrs, "name") else {
                    continue;
                };
                let control_type = get_attr(&attrs, "type")
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_else(|| "text".to_string());
                if matches!(
                    control_type.as_str(),
                    "submit" | "button" | "image" | "file"
                ) {
                    continue;
                }
                let value = get_attr(&attrs, "value").unwrap_or_default();
                let checked = has_attr(&attrs, "checked");
                let disabled = has_attr(&attrs, "disabled");
                let required = has_attr(&attrs, "required");
                let label = get_attr(&attrs, "aria-label")
                    .or_else(|| get_attr(&attrs, "title"))
                    .or_else(|| get_attr(&attrs, "id").and_then(|id| labels.get(&id).cloned()));

                let entry = controls
                    .entry(name.clone())
                    .or_insert_with(|| QuestionControl {
                        name,
                        control_type: control_type.clone(),
                        label: label.clone(),
                        options: Vec::new(),
                        current_values: Vec::new(),
                        required,
                    });
                entry.required |= required;
                if matches!(control_type.as_str(), "radio" | "checkbox") {
                    entry.options.push(QuestionOption {
                        value: value.clone(),
                        label: label.unwrap_or_else(|| value.clone()),
                        selected: checked,
                        disabled,
                    });
                    if checked {
                        entry.current_values.push(value);
                    }
                } else if !value.is_empty() {
                    entry.current_values.push(value);
                }
            }
            "select" => {
                let Some(name) = get_attr(&attrs, "name") else {
                    continue;
                };
                let Some((inner, close_end)) = extract_element_inner(html, i, "select") else {
                    continue;
                };
                i = close_end;
                let options = parse_select_options(inner);
                let current_values = options
                    .iter()
                    .filter(|opt| opt.selected)
                    .map(|opt| opt.value.clone())
                    .collect();
                let label = get_attr(&attrs, "aria-label")
                    .or_else(|| get_attr(&attrs, "title"))
                    .or_else(|| get_attr(&attrs, "id").and_then(|id| labels.get(&id).cloned()));
                controls.insert(
                    name.clone(),
                    QuestionControl {
                        name,
                        control_type: if has_attr(&attrs, "multiple") {
                            "select_multiple".to_string()
                        } else {
                            "select".to_string()
                        },
                        label,
                        options,
                        current_values,
                        required: has_attr(&attrs, "required"),
                    },
                );
            }
            "textarea" => {
                let Some(name) = get_attr(&attrs, "name") else {
                    continue;
                };
                let Some((inner, close_end)) = extract_element_inner(html, i, "textarea") else {
                    continue;
                };
                i = close_end;
                let label = get_attr(&attrs, "aria-label")
                    .or_else(|| get_attr(&attrs, "title"))
                    .or_else(|| get_attr(&attrs, "id").and_then(|id| labels.get(&id).cloned()));
                controls.insert(
                    name.clone(),
                    QuestionControl {
                        name,
                        control_type: "textarea".to_string(),
                        label,
                        options: Vec::new(),
                        current_values: vec![decode_html_entities(inner)],
                        required: has_attr(&attrs, "required"),
                    },
                );
            }
            _ => {}
        }
    }

    controls.into_values().collect()
}

fn collect_label_texts(html: &str) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    let mut i = 0;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let ch = html[i..].chars().next().unwrap();
            i += ch.len_utf8();
            continue;
        }
        if html[i..].starts_with("<!--") {
            if let Some(end) = html[i + 4..].find("-->") {
                i += 4 + end + 3;
                continue;
            }
            break;
        }
        let Some((tag, is_closing, attrs, end_idx)) = parse_tag(html, i) else {
            i += 1;
            continue;
        };
        i = end_idx;
        if !is_closing
            && tag == "label"
            && let Some(target_id) = get_attr(&attrs, "for")
            && let Some((inner, close_end)) = extract_element_inner(html, i, "label")
        {
            let text = html_to_text(inner);
            if !text.is_empty() {
                labels.insert(target_id, text);
            }
            i = close_end;
        }
    }
    labels
}

fn parse_select_options(inner: &str) -> Vec<QuestionOption> {
    let mut options = Vec::new();
    let mut i = 0;
    let bytes = inner.as_bytes();
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let ch = inner[i..].chars().next().unwrap();
            i += ch.len_utf8();
            continue;
        }
        let Some((tag, is_closing, attrs, end_idx)) = parse_tag(inner, i) else {
            i += 1;
            continue;
        };
        i = end_idx;
        if !is_closing && tag == "option" {
            let (label_html, next_i) =
                if let Some((content, close_end)) = extract_element_inner(inner, i, "option") {
                    (content, close_end)
                } else {
                    ("", i)
                };
            let value = get_attr(&attrs, "value").unwrap_or_else(|| html_to_text(label_html));
            options.push(QuestionOption {
                value,
                label: html_to_text(label_html),
                selected: has_attr(&attrs, "selected"),
                disabled: has_attr(&attrs, "disabled"),
            });
            i = next_i;
        }
    }
    options
}

fn extract_element_inner<'a>(
    html: &'a str,
    content_start: usize,
    tag_name: &str,
) -> Option<(&'a str, usize)> {
    let mut i = content_start;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let ch = html[i..].chars().next().unwrap();
            i += ch.len_utf8();
            continue;
        }
        if html[i..].starts_with("<!--") {
            if let Some(end) = html[i + 4..].find("-->") {
                i += 4 + end + 3;
                continue;
            }
            break;
        }
        if let Some((tag, is_closing, _attrs, end_idx)) = parse_tag(html, i)
            && is_closing
            && tag == tag_name
        {
            return Some((&html[content_start..i], end_idx));
        }
        i += 1;
    }
    None
}

fn find_closing_tag_end(html: &str, content_start: usize, tag_name: &str) -> Option<usize> {
    extract_element_inner(html, content_start, tag_name).map(|(_, end)| end)
}

type HtmlAttr = (String, Option<String>);
type ParsedTag = (String, bool, Vec<HtmlAttr>, usize);

/// Parses a single HTML start/end/self-closing tag starting at `start` (`<`).
/// Returns `(lowercased_tag_name, is_closing, attributes, index_after_gt)`.
fn parse_tag(html: &str, start: usize) -> Option<ParsedTag> {
    let bytes = html.as_bytes();
    if start >= bytes.len() || bytes[start] != b'<' {
        return None;
    }
    let mut i = start + 1;
    if i >= bytes.len() {
        return None;
    }
    let is_closing = bytes[i] == b'/';
    if is_closing {
        i += 1;
    }
    let name_start = i;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric()
            || bytes[i] == b'-'
            || bytes[i] == b'_'
            || bytes[i] == b':')
    {
        i += 1;
    }
    if i == name_start {
        return None;
    }
    let tag_name = html[name_start..i].to_ascii_lowercase();
    let mut attrs = Vec::new();

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b'>' {
            return Some((tag_name, is_closing, attrs, i + 1));
        }
        if bytes[i] == b'/' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'>' {
                return Some((tag_name, is_closing, attrs, i + 1));
            }
            continue;
        }
        let attr_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        if i == attr_start {
            i += 1;
            continue;
        }
        let attr_name = html[attr_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let attr_value = if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                return None;
            }
            let quote = bytes[i];
            if quote == b'"' || quote == b'\'' {
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let val = decode_html_entities(&html[val_start..i]);
                if i < bytes.len() {
                    i += 1;
                }
                Some(val)
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                Some(decode_html_entities(&html[val_start..i]))
            }
        } else {
            None
        };
        attrs.push((attr_name, attr_value));
    }
    None
}

fn get_attr(attrs: &[HtmlAttr], name: &str) -> Option<String> {
    attrs
        .iter()
        .find(|(k, _)| k == name)
        .and_then(|(_, v)| v.clone())
}

fn has_attr(attrs: &[HtmlAttr], name: &str) -> bool {
    attrs.iter().any(|(k, _)| k == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_entities_and_strips_scripts_and_styles() {
        let html = r#"
            <div>
                <!-- hidden comment -->
                <style>.x { color: red; }</style>
                <p>1 &lt; 2 &amp; &quot;OK&quot; &#39;A&#39; &#x3042; &#65;&nbsp;テスト</p>
                <script>alert('secret')</script>
            </div>
        "#;
        let text = html_to_text(html);
        assert_eq!(text, "1 < 2 & \"OK\" 'A' あ A テスト");
    }

    #[test]
    fn parses_moodle_quiz_controls_with_labels_and_sequencecheck() {
        let html = r#"
            <div class="qtext"><p>日本の首都は？</p></div>
            <input type="hidden" name="q10:1_:sequencecheck" value="3" />
            <input type="radio" id="opt_a" name="q10:1_answer" value="0" />
            <label for="opt_a">大阪</label>
            <input type="radio" id="opt_b" name="q10:1_answer" value="1" checked="checked" />
            <label for="opt_b">東京</label>
            <input type="checkbox" id="chk_1" name="q10:2_choice0" value="1" required />
            <label for="chk_1">選択 A</label>
            <input type="text" name="q10:3_answer" value="hello" aria-label="短答" />
            <textarea name="q10:4_answer" title="記述">下書き &amp; メモ</textarea>
            <select name="q10:5_sub0">
                <option value="">Choose...</option>
                <option value="1" selected="selected">Yes</option>
                <option value="2" disabled>No</option>
            </select>
            <input type="submit" name="next" value="Next" />
        "#;

        let controls = parse_question_controls(html);
        assert_eq!(controls.len(), 6);

        let seq = controls
            .iter()
            .find(|c| c.name == "q10:1_:sequencecheck")
            .unwrap();
        assert_eq!(seq.control_type, "hidden");
        assert_eq!(seq.current_values, vec!["3"]);

        let radio = controls.iter().find(|c| c.name == "q10:1_answer").unwrap();
        assert_eq!(radio.control_type, "radio");
        assert_eq!(radio.current_values, vec!["1"]);
        assert_eq!(radio.options.len(), 2);
        assert_eq!(radio.options[0].label, "大阪");
        assert_eq!(radio.options[1].label, "東京");
        assert!(radio.options[1].selected);

        let chk = controls.iter().find(|c| c.name == "q10:2_choice0").unwrap();
        assert!(chk.required);
        assert_eq!(chk.options[0].label, "選択 A");

        let text = controls.iter().find(|c| c.name == "q10:3_answer").unwrap();
        assert_eq!(text.label.as_deref(), Some("短答"));
        assert_eq!(text.current_values, vec!["hello"]);

        let ta = controls.iter().find(|c| c.name == "q10:4_answer").unwrap();
        assert_eq!(ta.control_type, "textarea");
        assert_eq!(ta.label.as_deref(), Some("記述"));
        assert_eq!(ta.current_values, vec!["下書き & メモ"]);

        let sel = controls.iter().find(|c| c.name == "q10:5_sub0").unwrap();
        assert_eq!(sel.control_type, "select");
        assert_eq!(sel.current_values, vec!["1"]);
        assert_eq!(sel.options.len(), 3);
        assert!(sel.options[2].disabled);
    }
}
