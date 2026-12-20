use serde_json::Value;

use crate::ModelWireContent;
use crate::ModelWireMessage;
use crate::ModelWireRequest;
use crate::ModelWireRole;
use crate::ModelWireTool;
use crate::ModelWireToolResultContent;
use crate::protocol::MessagesReasoning;

#[derive(Debug, Clone, PartialEq)]
pub struct ModelProviderTurnRequest {
    pub model: String,
    pub reasoning: Option<MessagesReasoning>,
    pub max_output_tokens: u32,
    pub system: Option<String>,
    pub messages: Vec<ModelProviderMessage>,
    pub tools: Vec<ModelProviderTool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelProviderRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelProviderMessage {
    pub role: ModelProviderRole,
    pub content: Vec<ModelProviderContent>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ModelProviderContent {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
        opaque_data: String,
    },
    RedactedReasoning {
        opaque_data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: Vec<ModelProviderToolResultContent>,
        status: ModelProviderToolResultStatus,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelProviderToolResultContent {
    Text { text: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelProviderToolResultStatus {
    Success,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelProviderTool {
    pub name: crate::ModelProviderToolName,
    pub description: String,
    pub input_schema: Value,
    pub kind: ModelProviderToolKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelProviderToolKind {
    JsonSchema,
    Freeform,
}

impl From<ModelProviderTurnRequest> for ModelWireRequest {
    fn from(value: ModelProviderTurnRequest) -> Self {
        Self {
            model: value.model,
            reasoning: value.reasoning,
            max_output_tokens: value.max_output_tokens,
            system: value.system,
            messages: value.messages.into_iter().map(Into::into).collect(),
            tools: value.tools.into_iter().map(Into::into).collect(),
            stream: true,
        }
    }
}

impl From<ModelProviderMessage> for ModelWireMessage {
    fn from(value: ModelProviderMessage) -> Self {
        Self {
            role: value.role.into(),
            content: value.content.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<ModelProviderRole> for ModelWireRole {
    fn from(value: ModelProviderRole) -> Self {
        match value {
            ModelProviderRole::User => Self::User,
            ModelProviderRole::Assistant => Self::Assistant,
        }
    }
}

impl From<ModelProviderContent> for ModelWireContent {
    fn from(value: ModelProviderContent) -> Self {
        match value {
            ModelProviderContent::Text { text } => Self::Text { text },
            ModelProviderContent::Reasoning { text, opaque_data } => {
                Self::Reasoning { text, opaque_data }
            }
            ModelProviderContent::RedactedReasoning { opaque_data } => {
                Self::RedactedReasoning { opaque_data }
            }
            ModelProviderContent::ToolUse { id, name, input } => Self::ToolUse { id, name, input },
            ModelProviderContent::ToolResult {
                tool_use_id,
                content,
                status,
            } => Self::ToolResult {
                tool_use_id,
                content: content.into_iter().map(Into::into).collect(),
                is_error: Some(status.is_error()),
            },
        }
    }
}

impl ModelProviderToolResultStatus {
    fn is_error(self) -> bool {
        match self {
            Self::Success => false,
            Self::Error => true,
        }
    }
}

impl From<ModelProviderToolResultContent> for ModelWireToolResultContent {
    fn from(value: ModelProviderToolResultContent) -> Self {
        match value {
            ModelProviderToolResultContent::Text { text } => Self::Text { text },
        }
    }
}

impl From<ModelProviderTool> for ModelWireTool {
    fn from(value: ModelProviderTool) -> Self {
        Self {
            name: value.name.wire_name(),
            description: value.description,
            input_schema: value.input_schema,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn turn_request_maps_to_streaming_wire_request() {
        let request = ModelProviderTurnRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            reasoning: None,
            max_output_tokens: 1024,
            system: Some("你是编码助手".to_string()),
            messages: vec![ModelProviderMessage {
                role: ModelProviderRole::User,
                content: vec![ModelProviderContent::Text {
                    text: "你好".to_string(),
                }],
            }],
            tools: Vec::new(),
        };

        let wire = ModelWireRequest::from(request);

        assert_eq!(wire.model, "claude-sonnet-4-20250514");
        assert_eq!(wire.max_output_tokens, 1024);
        assert_eq!(wire.system.as_deref(), Some("你是编码助手"));
        assert!(wire.stream);
        assert_eq!(wire.messages.len(), 1);
        assert_eq!(wire.messages[0].role, ModelWireRole::User);
        assert_eq!(
            wire.messages[0].content,
            vec![ModelWireContent::Text {
                text: "你好".to_string()
            }]
        );
    }

    #[test]
    fn tool_use_and_tool_result_map_to_wire_content() {
        let request = ModelProviderTurnRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            reasoning: None,
            max_output_tokens: 2048,
            system: None,
            messages: vec![
                ModelProviderMessage {
                    role: ModelProviderRole::Assistant,
                    content: vec![ModelProviderContent::ToolUse {
                        id: "toolu_123".to_string(),
                        name: "shell.exec".to_string(),
                        input: json!({ "cmd": "pwd" }),
                    }],
                },
                ModelProviderMessage {
                    role: ModelProviderRole::User,
                    content: vec![ModelProviderContent::ToolResult {
                        tool_use_id: "toolu_123".to_string(),
                        content: vec![ModelProviderToolResultContent::Text {
                            text: "/tmp/project".to_string(),
                        }],
                        status: ModelProviderToolResultStatus::Success,
                    }],
                },
            ],
            tools: Vec::new(),
        };

        let wire = ModelWireRequest::from(request);

        assert_eq!(
            wire.messages[0].content,
            vec![ModelWireContent::ToolUse {
                id: "toolu_123".to_string(),
                name: "shell.exec".to_string(),
                input: json!({ "cmd": "pwd" }),
            }]
        );
        assert_eq!(
            wire.messages[1].content,
            vec![ModelWireContent::ToolResult {
                tool_use_id: "toolu_123".to_string(),
                content: vec![ModelWireToolResultContent::Text {
                    text: "/tmp/project".to_string(),
                }],
                is_error: Some(false),
            }]
        );
    }

    #[test]
    fn reasoning_content_maps_to_wire_content_without_losing_opaque_data() {
        let reasoning = ModelWireContent::from(ModelProviderContent::Reasoning {
            text: "先分析".to_string(),
            opaque_data: "signature_1".to_string(),
        });
        let redacted = ModelWireContent::from(ModelProviderContent::RedactedReasoning {
            opaque_data: "redacted_1".to_string(),
        });

        assert_eq!(
            reasoning,
            ModelWireContent::Reasoning {
                text: "先分析".to_string(),
                opaque_data: "signature_1".to_string(),
            }
        );
        assert_eq!(
            redacted,
            ModelWireContent::RedactedReasoning {
                opaque_data: "redacted_1".to_string(),
            }
        );
    }

    #[test]
    fn failed_tool_result_maps_to_explicit_error_flag() {
        let content = ModelWireContent::from(ModelProviderContent::ToolResult {
            tool_use_id: "toolu_failed".to_string(),
            content: vec![ModelProviderToolResultContent::Text {
                text: "权限不足".to_string(),
            }],
            status: ModelProviderToolResultStatus::Error,
        });

        assert_eq!(
            content,
            ModelWireContent::ToolResult {
                tool_use_id: "toolu_failed".to_string(),
                content: vec![ModelWireToolResultContent::Text {
                    text: "权限不足".to_string(),
                }],
                is_error: Some(true),
            }
        );
    }

    #[test]
    fn tool_spec_maps_to_wire_tool() {
        let request = ModelProviderTurnRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            reasoning: None,
            max_output_tokens: 1024,
            system: None,
            messages: Vec::new(),
            tools: vec![ModelProviderTool {
                name: crate::ModelProviderToolName::Plain("shell.exec".to_string()),
                description: "执行命令".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "cmd": { "type": "string" }
                    },
                    "required": ["cmd"]
                }),
                kind: ModelProviderToolKind::JsonSchema,
            }],
        };

        let wire = ModelWireRequest::from(request);

        assert_eq!(
            wire.tools,
            vec![ModelWireTool {
                name: "shell.exec".to_string(),
                description: "执行命令".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "cmd": { "type": "string" }
                    },
                    "required": ["cmd"]
                }),
            }]
        );
    }
}
