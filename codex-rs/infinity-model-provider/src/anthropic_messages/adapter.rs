use crate::ModelWireStreamEvent;
use crate::anthropic_messages::AnthropicMessagesAdapterError;
use crate::anthropic_messages::AnthropicUsagePolicy;
use crate::anthropic_messages::stream::AnthropicMessagesStreamTranslator;
use crate::anthropic_messages::stream::parse_stream_event;
use crate::anthropic_messages::tool_input::AnthropicToolInputAssembler;

#[derive(Debug, Default)]
pub struct AnthropicMessagesStreamAdapter {
    translator: AnthropicMessagesStreamTranslator,
    tool_input_assembler: AnthropicToolInputAssembler,
}

impl AnthropicMessagesStreamAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_usage_policy(usage_policy: AnthropicUsagePolicy) -> Self {
        Self {
            translator: AnthropicMessagesStreamTranslator::with_usage_policy(usage_policy),
            tool_input_assembler: AnthropicToolInputAssembler::new(),
        }
    }

    pub fn accept_sse_event(
        &mut self,
        event_name: Option<&str>,
        data: &str,
    ) -> Result<Vec<ModelWireStreamEvent>, AnthropicMessagesAdapterError> {
        let event = parse_stream_event(event_name, data)?;
        let translated_events = self.translator.translate(event);
        let mut events = Vec::new();
        for event in translated_events {
            events.extend(self.tool_input_assembler.accept(event)?);
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModelWireStreamEvent;
    use crate::ModelWireUsage;
    use pretty_assertions::assert_eq;

    #[test]
    fn translates_text_stream_events() {
        let mut adapter = AnthropicMessagesStreamAdapter::new();

        let started = adapter
            .accept_sse_event(
                Some("message_start"),
                r#"{
                    "type": "message_start",
                    "message": {
                        "id": "msg_1",
                        "type": "message",
                        "role": "assistant",
                        "model": "claude-sonnet-4-5",
                        "content": [],
                        "stop_reason": null,
                        "stop_sequence": null,
                        "usage": {
                            "input_tokens": 12,
                            "cache_read_input_tokens": 4,
                            "cache_creation_input_tokens": 3,
                            "output_tokens": 1
                        }
                    }
                }"#,
            )
            .expect("message_start parses");
        let delta = adapter
            .accept_sse_event(
                Some("content_block_delta"),
                r#"{
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "text_delta", "text": "你好" }
                }"#,
            )
            .expect("text delta parses");
        let usage = adapter
            .accept_sse_event(
                Some("message_delta"),
                r#"{
                    "type": "message_delta",
                    "delta": { "stop_reason": "end_turn", "stop_sequence": null },
                    "usage": { "cache_creation_input_tokens": 0, "output_tokens": 8 }
                }"#,
            )
            .expect("message_delta parses");
        let completed = adapter
            .accept_sse_event(Some("message_stop"), r#"{ "type": "message_stop" }"#)
            .expect("message_stop parses");

        assert_eq!(
            started,
            vec![ModelWireStreamEvent::MessageStarted {
                id: "msg_1".to_string(),
                model: "claude-sonnet-4-5".to_string(),
            }]
        );
        assert_eq!(
            delta,
            vec![ModelWireStreamEvent::TextDelta {
                index: 0,
                text: "你好".to_string(),
            }]
        );
        assert!(usage.is_empty());
        assert_eq!(
            completed,
            vec![ModelWireStreamEvent::MessageCompleted {
                stop_reason: Some("end_turn".to_string()),
                usage: Some(ModelWireUsage {
                    input_tokens: 12,
                    cached_input_tokens: 4,
                    cache_write_input_tokens: 0,
                    output_tokens: 8,
                    reasoning_output_tokens: None,
                }),
            }]
        );
    }

    #[test]
    fn completes_tool_input_from_json_deltas() {
        let mut adapter = AnthropicMessagesStreamAdapter::new();

        let started = adapter
            .accept_sse_event(
                Some("content_block_start"),
                r#"{
                    "type": "content_block_start",
                    "index": 1,
                    "content_block": {
                        "type": "tool_use",
                        "id": "toolu_1",
                        "name": "read_file",
                        "input": {}
                    }
                }"#,
            )
            .expect("tool_use starts");
        let first_delta = adapter
            .accept_sse_event(
                Some("content_block_delta"),
                r#"{
                    "type": "content_block_delta",
                    "index": 1,
                    "delta": { "type": "input_json_delta", "partial_json": "{\"path\":\"" }
                }"#,
            )
            .expect("first input delta parses");
        let second_delta = adapter
            .accept_sse_event(
                Some("content_block_delta"),
                r#"{
                    "type": "content_block_delta",
                    "index": 1,
                    "delta": { "type": "input_json_delta", "partial_json": "src/lib.rs\"}" }
                }"#,
            )
            .expect("second input delta parses");
        let stopped = adapter
            .accept_sse_event(
                Some("content_block_stop"),
                r#"{ "type": "content_block_stop", "index": 1 }"#,
            )
            .expect("tool input completes on stop");

        assert_eq!(
            started,
            vec![ModelWireStreamEvent::ToolUseStarted {
                index: 1,
                id: "toolu_1".to_string(),
                name: "read_file".to_string(),
                input: serde_json::json!({}),
            }]
        );
        assert_eq!(
            first_delta,
            vec![ModelWireStreamEvent::ToolUseInputJsonDelta {
                index: 1,
                partial_json: "{\"path\":\"".to_string(),
            }]
        );
        assert_eq!(
            second_delta,
            vec![ModelWireStreamEvent::ToolUseInputJsonDelta {
                index: 1,
                partial_json: "src/lib.rs\"}".to_string(),
            }]
        );
        assert_eq!(
            stopped,
            vec![
                ModelWireStreamEvent::ToolUseInputCompleted {
                    index: 1,
                    input: serde_json::json!({ "path": "src/lib.rs" }),
                },
                ModelWireStreamEvent::ContentBlockStopped { index: 1 },
            ]
        );
    }

    #[test]
    fn rejects_invalid_completed_tool_input_json_from_sse_events() {
        let mut adapter = AnthropicMessagesStreamAdapter::new();

        adapter
            .accept_sse_event(
                Some("content_block_start"),
                r#"{
                    "type": "content_block_start",
                    "index": 1,
                    "content_block": { "type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {} }
                }"#,
            )
            .expect("tool_use starts");
        adapter
            .accept_sse_event(
                Some("content_block_delta"),
                r#"{
                    "type": "content_block_delta",
                    "index": 1,
                    "delta": { "type": "input_json_delta", "partial_json": "{" }
                }"#,
            )
            .expect("input delta is buffered");
        let err = adapter
            .accept_sse_event(
                Some("content_block_stop"),
                r#"{ "type": "content_block_stop", "index": 1 }"#,
            )
            .expect_err("invalid buffered tool input JSON must fail");

        assert!(matches!(
            err,
            AnthropicMessagesAdapterError::ToolInputJson { index: 1, .. }
        ));
    }
}
