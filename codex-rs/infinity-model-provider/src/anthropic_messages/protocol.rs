use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;

use crate::ModelWireContent;
use crate::ModelWireMessage;
use crate::ModelWireRole;
use crate::ModelWireTool;
use crate::ModelWireToolResultContent;
use crate::ModelWireUsage;
use crate::protocol::MessagesEffort;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AnthropicRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnthropicMessagesRequest {
    pub model: String,
    pub max_tokens: u32,
    pub messages: Vec<AnthropicMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub tools: Vec<AnthropicTool>,
    pub stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<AnthropicThinking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_config: Option<AnthropicOutputConfig>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnthropicThinking {
    Disabled,
    Adaptive,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnthropicOutputConfig {
    pub effort: MessagesEffort,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnthropicMessage {
    pub role: AnthropicRole,
    pub content: Vec<AnthropicContentBlock>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnthropicContentBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    RedactedThinking {
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: Vec<AnthropicToolResultContent>,
        #[serde(skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnthropicToolResultContent {
    Text { text: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnthropicTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnthropicStreamEvent {
    MessageStart {
        message: AnthropicStreamMessage,
    },
    ContentBlockStart {
        index: u32,
        content_block: AnthropicStreamContentBlockStart,
    },
    ContentBlockDelta {
        index: u32,
        delta: AnthropicStreamContentBlockDelta,
    },
    ContentBlockStop {
        index: u32,
    },
    MessageDelta {
        delta: AnthropicStreamMessageDelta,
        #[serde(skip_serializing_if = "Option::is_none")]
        usage: Option<AnthropicUsage>,
    },
    MessageStop,
    Ping,
    Error {
        error: AnthropicStreamErrorBody,
    },
}

impl AnthropicStreamEvent {
    pub fn type_name(&self) -> &'static str {
        match self {
            AnthropicStreamEvent::MessageStart { .. } => "message_start",
            AnthropicStreamEvent::ContentBlockStart { .. } => "content_block_start",
            AnthropicStreamEvent::ContentBlockDelta { .. } => "content_block_delta",
            AnthropicStreamEvent::ContentBlockStop { .. } => "content_block_stop",
            AnthropicStreamEvent::MessageDelta { .. } => "message_delta",
            AnthropicStreamEvent::MessageStop => "message_stop",
            AnthropicStreamEvent::Ping => "ping",
            AnthropicStreamEvent::Error { .. } => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnthropicStreamMessage {
    pub id: String,
    pub model: String,
    pub role: AnthropicRole,
    pub content: Vec<AnthropicContentBlock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_sequence: Option<String>,
    pub usage: AnthropicUsage,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnthropicStreamContentBlockStart {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
    },
    RedactedThinking {
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnthropicStreamContentBlockDelta {
    TextDelta { text: String },
    ThinkingDelta { thinking: String },
    SignatureDelta { signature: String },
    InputJsonDelta { partial_json: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnthropicStreamMessageDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_sequence: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnthropicOutputTokensDetails {
    // DeepSeek Messages 将推理作为输出的子项报告：https://api-docs.deepseek.com/api/create-message/
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_tokens: Option<u64>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnthropicUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens_details: Option<AnthropicOutputTokensDetails>,
}

impl AnthropicUsage {
    pub(crate) fn apply_snapshot(&mut self, snapshot: Self) {
        self.input_tokens = snapshot.input_tokens.or(self.input_tokens);
        self.cache_creation_input_tokens = snapshot
            .cache_creation_input_tokens
            .or(self.cache_creation_input_tokens);
        self.cache_read_input_tokens = snapshot
            .cache_read_input_tokens
            .or(self.cache_read_input_tokens);
        self.output_tokens = snapshot.output_tokens.or(self.output_tokens);
        if let Some(thinking_tokens) = snapshot
            .output_tokens_details
            .and_then(|details| details.thinking_tokens)
        {
            self.output_tokens_details = Some(AnthropicOutputTokensDetails {
                thinking_tokens: Some(thinking_tokens),
            });
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnthropicStreamErrorBody {
    #[serde(rename = "type")]
    pub kind: String,
    pub message: String,
}

impl From<ModelWireRole> for AnthropicRole {
    fn from(value: ModelWireRole) -> Self {
        match value {
            ModelWireRole::User => AnthropicRole::User,
            ModelWireRole::Assistant => AnthropicRole::Assistant,
        }
    }
}

impl From<ModelWireMessage> for AnthropicMessage {
    fn from(value: ModelWireMessage) -> Self {
        Self {
            role: value.role.into(),
            content: value.content.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<ModelWireContent> for AnthropicContentBlock {
    fn from(value: ModelWireContent) -> Self {
        match value {
            ModelWireContent::Text { text } => AnthropicContentBlock::Text { text },
            ModelWireContent::Reasoning { text, opaque_data } => AnthropicContentBlock::Thinking {
                thinking: text,
                signature: Some(opaque_data),
            },
            ModelWireContent::RedactedReasoning { opaque_data } => {
                AnthropicContentBlock::RedactedThinking { data: opaque_data }
            }
            ModelWireContent::ToolUse { id, name, input } => {
                AnthropicContentBlock::ToolUse { id, name, input }
            }
            ModelWireContent::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => AnthropicContentBlock::ToolResult {
                tool_use_id,
                content: content.into_iter().map(Into::into).collect(),
                is_error,
            },
        }
    }
}

impl From<ModelWireToolResultContent> for AnthropicToolResultContent {
    fn from(value: ModelWireToolResultContent) -> Self {
        match value {
            ModelWireToolResultContent::Text { text } => AnthropicToolResultContent::Text { text },
        }
    }
}

impl From<ModelWireTool> for AnthropicTool {
    fn from(value: ModelWireTool) -> Self {
        Self {
            name: value.name,
            description: value.description,
            input_schema: value.input_schema,
        }
    }
}

impl From<AnthropicUsage> for ModelWireUsage {
    fn from(value: AnthropicUsage) -> Self {
        Self {
            input_tokens: value.input_tokens.unwrap_or_default(),
            cached_input_tokens: value.cache_read_input_tokens.unwrap_or_default(),
            cache_write_input_tokens: value.cache_creation_input_tokens.unwrap_or_default(),
            output_tokens: value.output_tokens.unwrap_or_default(),
            reasoning_output_tokens: value
                .output_tokens_details
                .and_then(|details| details.thinking_tokens),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn messages_usage_keeps_reported_thinking_across_partial_snapshots() {
        let decode = |value| serde_json::from_value::<AnthropicUsage>(value).expect("usage parses");
        let mut usage =
            decode(json!({"output_tokens": 8, "output_tokens_details": {"thinking_tokens": 3}}));

        usage.apply_snapshot(decode(
            json!({"output_tokens": 10, "output_tokens_details": {"safety_tokens": 1}}),
        ));
        assert_eq!(
            ModelWireUsage::from(usage.clone()).reasoning_output_tokens,
            Some(3)
        );

        usage.apply_snapshot(decode(
            json!({"output_tokens_details": {"thinking_tokens": 0}}),
        ));
        let final_usage = ModelWireUsage::from(usage);
        assert_eq!(final_usage.reasoning_output_tokens, Some(0));
        assert_eq!(final_usage.output_tokens, 10);
    }

    #[test]
    fn request_serializes_tool_definition() {
        let request = AnthropicMessagesRequest {
            model: "claude-example".to_string(),
            thinking: None,
            output_config: None,
            max_tokens: 512,
            system: Some("你是一个代码助手。".to_string()),
            stream: true,
            messages: vec![AnthropicMessage {
                role: AnthropicRole::User,
                content: vec![AnthropicContentBlock::Text {
                    text: "你好".to_string(),
                }],
            }],
            tools: vec![AnthropicTool {
                name: "read_file".to_string(),
                description: "读取文件".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" }
                    },
                    "required": ["path"]
                }),
            }],
        };

        let value = serde_json::to_value(request).expect("request serializes");
        assert_eq!(value["stream"], true);
        assert_eq!(value["tools"][0]["name"], "read_file");
        assert_eq!(value["messages"][0]["content"][0]["type"], "text");
    }

    #[test]
    fn request_serializes_reasoning_history_blocks() {
        let request = AnthropicMessagesRequest {
            model: "claude-example".to_string(),
            thinking: None,
            output_config: None,
            max_tokens: 512,
            system: None,
            stream: true,
            messages: vec![AnthropicMessage {
                role: AnthropicRole::Assistant,
                content: vec![
                    AnthropicContentBlock::Thinking {
                        thinking: "先分析".to_string(),
                        signature: Some("signature_1".to_string()),
                    },
                    AnthropicContentBlock::RedactedThinking {
                        data: "redacted_1".to_string(),
                    },
                ],
            }],
            tools: Vec::new(),
        };

        let value = serde_json::to_value(request).expect("request serializes");
        assert_eq!(value["messages"][0]["content"][0]["type"], "thinking");
        assert_eq!(
            value["messages"][0]["content"][0]["signature"],
            "signature_1"
        );
        assert_eq!(
            value["messages"][0]["content"][1]["type"],
            "redacted_thinking"
        );
        assert_eq!(value["messages"][0]["content"][1]["data"], "redacted_1");
    }
}
