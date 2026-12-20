use crate::ModelWireRequest;
use crate::anthropic_messages::protocol::AnthropicMessagesRequest;
use crate::anthropic_messages::protocol::AnthropicOutputConfig;
use crate::anthropic_messages::protocol::AnthropicThinking;
use crate::protocol::MessagesReasoning;

pub fn anthropic_messages_request_from_model_wire(
    request: ModelWireRequest,
) -> AnthropicMessagesRequest {
    let (thinking, output_config) = match request.reasoning {
        None => (None, None),
        Some(MessagesReasoning::Disabled) => (Some(AnthropicThinking::Disabled), None),
        Some(MessagesReasoning::Adaptive(effort)) => (
            Some(AnthropicThinking::Adaptive),
            Some(AnthropicOutputConfig { effort }),
        ),
    };
    AnthropicMessagesRequest {
        model: request.model,
        max_tokens: request.max_output_tokens,
        messages: request.messages.into_iter().map(Into::into).collect(),
        system: request.system,
        tools: request.tools.into_iter().map(Into::into).collect(),
        stream: request.stream,
        thinking,
        output_config,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModelWireContent;
    use crate::ModelWireMessage;
    use crate::ModelWireRole;
    use crate::ModelWireTool;
    use crate::ModelWireToolResultContent;
    use crate::protocol::MessagesEffort;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn turns_thinking_off_without_sending_an_effort() {
        let request = anthropic_messages_request_from_model_wire(ModelWireRequest {
            model: "deepseek-v4-pro".into(),
            reasoning: Some(MessagesReasoning::Disabled),
            max_output_tokens: 512,
            system: None,
            messages: Vec::new(),
            tools: Vec::new(),
            stream: true,
        });
        let body = serde_json::to_value(request).unwrap();
        assert_eq!(body["thinking"], json!({ "type": "disabled" }));
        assert!(body.get("output_config").is_none());
    }

    #[test]
    fn converts_model_wire_request_to_anthropic_request() {
        let request = ModelWireRequest {
            model: "claude-example".to_string(),
            reasoning: None,
            max_output_tokens: 128,
            system: Some("你是一个代码助手。".to_string()),
            stream: true,
            messages: vec![ModelWireMessage {
                role: ModelWireRole::User,
                content: vec![ModelWireContent::Text {
                    text: "你好".to_string(),
                }],
            }],
            tools: vec![ModelWireTool {
                name: "read_file".to_string(),
                description: "读取文件".to_string(),
                input_schema: json!({ "type": "object" }),
            }],
        };

        let anthropic_request = anthropic_messages_request_from_model_wire(request);

        assert_eq!(anthropic_request.max_tokens, 128);
        assert_eq!(anthropic_request.tools[0].name, "read_file");
        assert_eq!(anthropic_request.messages.len(), 1);
    }

    #[test]
    fn serializes_signed_reasoning_and_linked_tool_history() {
        let request = anthropic_messages_request_from_model_wire(ModelWireRequest {
            model: "deepseek-v4-pro".into(),
            reasoning: Some(MessagesReasoning::Adaptive(MessagesEffort::Max)),
            max_output_tokens: 512,
            system: None,
            messages: vec![
                ModelWireMessage {
                    role: ModelWireRole::User,
                    content: vec![ModelWireContent::Text {
                        text: "读文件".into(),
                    }],
                },
                ModelWireMessage {
                    role: ModelWireRole::Assistant,
                    content: vec![
                        ModelWireContent::Reasoning {
                            text: "先分析".into(),
                            opaque_data: "signature_1".into(),
                        },
                        ModelWireContent::RedactedReasoning {
                            opaque_data: "redacted_1".into(),
                        },
                        ModelWireContent::ToolUse {
                            id: "toolu_1".into(),
                            name: "read_file".into(),
                            input: json!({ "path": "README.md" }),
                        },
                    ],
                },
                ModelWireMessage {
                    role: ModelWireRole::User,
                    content: vec![ModelWireContent::ToolResult {
                        tool_use_id: "toolu_1".into(),
                        content: vec![ModelWireToolResultContent::Text {
                            text: "文件不存在".into(),
                        }],
                        is_error: Some(true),
                    }],
                },
            ],
            tools: Vec::new(),
            stream: true,
        });
        let body = serde_json::to_value(request).unwrap();
        assert_eq!(body["output_config"], json!({ "effort": "max" }));
        assert_eq!(body["thinking"], json!({ "type": "adaptive" }));
        assert_eq!(
            body["messages"][1]["content"],
            json!([
                { "type": "thinking", "thinking": "先分析", "signature": "signature_1" },
                { "type": "redacted_thinking", "data": "redacted_1" },
                { "type": "tool_use", "id": "toolu_1", "name": "read_file", "input": { "path": "README.md" } }
            ])
        );
        assert_eq!(
            body["messages"][2]["content"],
            json!([{
                "type": "tool_result",
                "tool_use_id": "toolu_1",
                "content": [{ "type": "text", "text": "文件不存在" }],
                "is_error": true
            }])
        );
    }
}
