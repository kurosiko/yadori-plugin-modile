use serde_json::Value;
use yadori_plugin_sdk::{ToolDef, ToolError};

pub(super) struct Api {
    pub name: &'static str,
    pub function: &'static str,
    pub read: bool,
    pub schema: &'static str,
}

pub(super) static APIS: &[Api] = include!("api_catalog.in");

pub(super) fn find(name: &str) -> Option<&'static Api> {
    APIS.binary_search_by_key(&name, |api| api.name)
        .ok()
        .map(|i| &APIS[i])
}

impl Api {
    pub fn tool(&self) -> ToolDef {
        ToolDef {
            name: self.name.into(),
            title: Some(self.function.into()),
            description: format!(
                "Moodle {}. {}",
                self.function,
                if self.read {
                    "Returns the API response."
                } else {
                    "Review arguments before approval. This operation may change data or return sensitive information."
                }
            ),
            input_schema: self.schema.into(),
            output_schema: None,
            annotations: if self.read {
                crate::tools::read_annotations(true)
            } else {
                crate::tools::write_annotations(true)
            },
        }
    }

    pub fn form(&self, arguments: &str) -> Result<Vec<(String, String)>, ToolError> {
        let schema: Value = serde_json::from_str(self.schema).expect("generated API schema");
        let args: Value = crate::tools::parse_args(arguments)?;
        let mut form = Vec::new();
        encode(&mut form, "", &schema, &args)?;
        Ok(form)
    }
}

// Validate the same per-function schema advertised to the host, even for
// direct calls. Only schema keys and generated array indices reach PHP.
fn encode(
    form: &mut Vec<(String, String)>,
    key: &str,
    schema: &Value,
    value: &Value,
) -> Result<(), ToolError> {
    let kind = schema["type"].as_str().expect("schema type");
    let mismatch = || ToolError::InvalidInput(format!("expected {kind} at {key}"));
    match kind {
        "object" => {
            let obj = value.as_object().ok_or_else(mismatch)?;
            if let Some(required) = schema["required"].as_array() {
                for field in required {
                    let name = field.as_str().unwrap();
                    if !obj.contains_key(name) {
                        return Err(ToolError::InvalidInput(format!("missing {key}[{name}]")));
                    }
                }
            }
            for (name, child) in obj {
                let spec = schema["properties"].get(name).ok_or_else(|| {
                    ToolError::InvalidInput(format!("unknown parameter at {key}[{name}]"))
                })?;
                if key.is_empty() && name == "site" {
                    child.as_str().ok_or_else(mismatch)?;
                    continue;
                }
                let path = if key.is_empty() {
                    name.clone()
                } else {
                    format!("{key}[{name}]")
                };
                encode(form, &path, spec, child)?;
            }
        }
        "array" => {
            for (i, child) in value.as_array().ok_or_else(mismatch)?.iter().enumerate() {
                encode(form, &format!("{key}[{i}]"), &schema["items"], child)?;
            }
        }
        "string" => form.push((key.into(), value.as_str().ok_or_else(mismatch)?.into())),
        "boolean" => form.push((
            key.into(),
            u8::from(value.as_bool().ok_or_else(mismatch)?).to_string(),
        )),
        "integer" if value.is_i64() || value.is_u64() => form.push((key.into(), value.to_string())),
        "number" if value.is_number() => form.push((key.into(), value.to_string())),
        _ => return Err(mismatch()),
    }
    Ok(())
}
