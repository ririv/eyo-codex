use std::collections::BTreeMap;

use serde_json::Map;
use serde_json::Value;
use serde_json::json;
use thiserror::Error;

use crate::ModelProviderTool;
use crate::ModelProviderToolKind;

const FREEFORM_INPUT_FIELD: &str = "input";

#[derive(Debug, Clone, Default)]
pub struct CodexToolKinds {
    kinds_by_name: BTreeMap<String, (ModelProviderToolKind, crate::ModelProviderToolName)>,
}

#[derive(Debug, Error)]
pub enum CodexToolMappingError {
    #[error("模型调用了请求中不存在的工具：{name}")]
    UnknownTool { name: String },
    #[error("freeform 工具输入必须是对象：tool={name}")]
    FreeformInputNotObject { name: String },
    #[error("freeform 工具输入缺少字符串字段 `{field}`：tool={name}")]
    InvalidFreeformInputField { name: String, field: &'static str },
}

impl CodexToolKinds {
    pub fn from_tools(tools: &[ModelProviderTool]) -> Self {
        Self {
            kinds_by_name: tools
                .iter()
                .map(|tool| (tool.name.wire_name(), (tool.kind, tool.name.clone())))
                .collect(),
        }
    }

    pub fn kind(&self, name: &str) -> Result<ModelProviderToolKind, CodexToolMappingError> {
        self.kinds_by_name
            .get(name)
            .map(|(kind, _)| *kind)
            .ok_or_else(|| CodexToolMappingError::UnknownTool {
                name: name.to_string(),
            })
    }

    pub fn identity(
        &self,
        name: &str,
    ) -> Result<crate::ModelProviderToolName, CodexToolMappingError> {
        self.kinds_by_name
            .get(name)
            .map(|(_, identity)| identity.clone())
            .ok_or_else(|| CodexToolMappingError::UnknownTool {
                name: name.to_owned(),
            })
    }
}

pub fn freeform_input_schema(description: &str) -> Value {
    json!({
        "type": "object",
        "properties": {
            FREEFORM_INPUT_FIELD: {
                "type": "string",
                "description": description,
            }
        },
        "required": [FREEFORM_INPUT_FIELD],
        "additionalProperties": false,
    })
}

pub fn wrap_freeform_input(input: &str) -> Value {
    json!({ FREEFORM_INPUT_FIELD: input })
}

pub fn unwrap_freeform_input(name: &str, input: Value) -> Result<String, CodexToolMappingError> {
    let Value::Object(mut object) = input else {
        return Err(CodexToolMappingError::FreeformInputNotObject {
            name: name.to_string(),
        });
    };
    take_freeform_input_field(name, &mut object)
}

pub fn unwrap_initial_freeform_input(
    name: &str,
    input: Value,
) -> Result<String, CodexToolMappingError> {
    let Value::Object(mut object) = input else {
        return Err(CodexToolMappingError::FreeformInputNotObject {
            name: name.to_string(),
        });
    };
    if object.is_empty() {
        return Ok(String::new());
    }
    take_freeform_input_field(name, &mut object)
}

fn take_freeform_input_field(
    name: &str,
    object: &mut Map<String, Value>,
) -> Result<String, CodexToolMappingError> {
    let Some(Value::String(input)) = object.remove(FREEFORM_INPUT_FIELD) else {
        return Err(CodexToolMappingError::InvalidFreeformInputField {
            name: name.to_string(),
            field: FREEFORM_INPUT_FIELD,
        });
    };
    if !object.is_empty() {
        return Err(CodexToolMappingError::InvalidFreeformInputField {
            name: name.to_string(),
            field: FREEFORM_INPUT_FIELD,
        });
    }
    Ok(input)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn wraps_and_unwraps_freeform_input() {
        let wrapped = wrap_freeform_input("*** Begin Patch");
        assert_eq!(
            unwrap_freeform_input("apply_patch", wrapped).expect("应该能还原 freeform 输入"),
            "*** Begin Patch"
        );
    }

    #[test]
    fn accepts_empty_initial_tool_use_object() {
        assert_eq!(
            unwrap_initial_freeform_input("apply_patch", json!({}))
                .expect("tool_use start 的空对象应该被接受"),
            ""
        );
    }

    #[test]
    fn rejects_extra_freeform_fields() {
        let error = unwrap_freeform_input(
            "apply_patch",
            json!({ "input": "patch", "unexpected": true }),
        )
        .expect_err("额外字段必须显式失败");
        assert!(matches!(
            error,
            CodexToolMappingError::InvalidFreeformInputField { .. }
        ));
    }
}
