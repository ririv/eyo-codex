use crate::ModelWireStreamEvent;
use crate::anthropic_messages::AnthropicMessagesAdapterError;
use crate::anthropic_messages::protocol::AnthropicStreamContentBlockDelta;
use crate::anthropic_messages::protocol::AnthropicStreamContentBlockStart;
use crate::anthropic_messages::protocol::AnthropicStreamEvent;
use crate::anthropic_messages::protocol::AnthropicUsage;

pub fn parse_stream_event(
    event_name: Option<&str>,
    data: &str,
) -> Result<AnthropicStreamEvent, AnthropicMessagesAdapterError> {
    let event: AnthropicStreamEvent = serde_json::from_str(data)?;
    if let Some(event_name) = event_name
        && event_name != event.type_name()
    {
        return Err(AnthropicMessagesAdapterError::StreamEventTypeMismatch {
            event: event_name.to_string(),
            data_type: event.type_name().to_string(),
        });
    }
    Ok(event)
}

#[derive(Debug, Default)]
pub struct AnthropicMessagesStreamTranslator {
    stop_reason: Option<String>,
    usage: Option<AnthropicUsage>,
    usage_policy: AnthropicUsagePolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum AnthropicUsagePolicy {
    #[default]
    MergeSnapshots,
    FinalMessageDelta,
}

impl AnthropicMessagesStreamTranslator {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_usage_policy(usage_policy: AnthropicUsagePolicy) -> Self {
        Self {
            usage_policy,
            ..Self::default()
        }
    }

    pub fn translate(&mut self, event: AnthropicStreamEvent) -> Vec<ModelWireStreamEvent> {
        match event {
            AnthropicStreamEvent::MessageStart { message } => {
                self.usage = match self.usage_policy {
                    AnthropicUsagePolicy::MergeSnapshots => Some(message.usage),
                    AnthropicUsagePolicy::FinalMessageDelta => None,
                };
                vec![ModelWireStreamEvent::MessageStarted {
                    id: message.id,
                    model: message.model,
                }]
            }
            AnthropicStreamEvent::ContentBlockStart {
                index,
                content_block,
            } => match content_block {
                AnthropicStreamContentBlockStart::Text { text } => {
                    vec![ModelWireStreamEvent::TextStarted { index, text }]
                }
                AnthropicStreamContentBlockStart::Thinking { thinking } => {
                    vec![ModelWireStreamEvent::ReasoningStarted {
                        index,
                        text: thinking,
                    }]
                }
                AnthropicStreamContentBlockStart::RedactedThinking { data } => {
                    vec![ModelWireStreamEvent::RedactedReasoningStarted {
                        index,
                        opaque_data: data,
                    }]
                }
                AnthropicStreamContentBlockStart::ToolUse { id, name, input } => {
                    vec![ModelWireStreamEvent::ToolUseStarted {
                        index,
                        id,
                        name,
                        input,
                    }]
                }
            },
            AnthropicStreamEvent::ContentBlockDelta { index, delta } => match delta {
                AnthropicStreamContentBlockDelta::TextDelta { text } => {
                    vec![ModelWireStreamEvent::TextDelta { index, text }]
                }
                AnthropicStreamContentBlockDelta::ThinkingDelta { thinking } => {
                    vec![ModelWireStreamEvent::ReasoningDelta {
                        index,
                        text: thinking,
                    }]
                }
                AnthropicStreamContentBlockDelta::SignatureDelta { signature } => {
                    vec![ModelWireStreamEvent::ReasoningOpaqueDataDelta {
                        index,
                        delta: signature,
                    }]
                }
                AnthropicStreamContentBlockDelta::InputJsonDelta { partial_json } => {
                    vec![ModelWireStreamEvent::ToolUseInputJsonDelta {
                        index,
                        partial_json,
                    }]
                }
            },
            AnthropicStreamEvent::ContentBlockStop { index } => {
                vec![ModelWireStreamEvent::ContentBlockStopped { index }]
            }
            AnthropicStreamEvent::MessageDelta { delta, usage } => {
                if delta.stop_reason.is_some() {
                    self.stop_reason = delta.stop_reason;
                }
                match self.usage_policy {
                    AnthropicUsagePolicy::MergeSnapshots => {
                        // Claude 的用量字段是累计值：新值覆盖旧值，缺省不等于零。
                        if let Some(usage) = usage {
                            self.usage
                                .get_or_insert_with(AnthropicUsage::default)
                                .apply_snapshot(usage);
                        }
                    }
                    AnthropicUsagePolicy::FinalMessageDelta => {
                        // DeepSeek 在 message_stop 只交付最后一条 message_delta 自带的统计。
                        self.usage = usage;
                    }
                }
                Vec::new()
            }
            AnthropicStreamEvent::MessageStop => {
                vec![ModelWireStreamEvent::MessageCompleted {
                    stop_reason: self.stop_reason.take(),
                    usage: self.usage.take().map(Into::into),
                }]
            }
            AnthropicStreamEvent::Ping => vec![ModelWireStreamEvent::Ping],
            AnthropicStreamEvent::Error { error } => vec![ModelWireStreamEvent::Error {
                kind: error.kind,
                message: error.message,
            }],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModelWireStreamEvent;
    use crate::ModelWireUsage;
    use crate::anthropic_messages::protocol::AnthropicStreamContentBlockDelta;
    use crate::anthropic_messages::protocol::AnthropicStreamContentBlockStart;
    use crate::anthropic_messages::protocol::AnthropicStreamEvent;
    use crate::anthropic_messages::protocol::AnthropicStreamMessageDelta;
    use pretty_assertions::assert_eq;

    #[test]
    fn parses_text_delta_event() {
        let event = parse_stream_event(
            Some("content_block_delta"),
            r#"{
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "text_delta", "text": "你好" }
            }"#,
        )
        .expect("event parses");

        assert_eq!(
            event,
            AnthropicStreamEvent::ContentBlockDelta {
                index: 0,
                delta: AnthropicStreamContentBlockDelta::TextDelta {
                    text: "你好".to_string(),
                },
            }
        );
    }

    #[test]
    fn parses_tool_input_delta_event() {
        let event = parse_stream_event(
            Some("content_block_delta"),
            r#"{
                "type": "content_block_delta",
                "index": 1,
                "delta": { "type": "input_json_delta", "partial_json": "{\"path\":\"" }
            }"#,
        )
        .expect("event parses");

        assert_eq!(
            event,
            AnthropicStreamEvent::ContentBlockDelta {
                index: 1,
                delta: AnthropicStreamContentBlockDelta::InputJsonDelta {
                    partial_json: "{\"path\":\"".to_string(),
                },
            }
        );
    }

    #[test]
    fn parses_thinking_stream_events() {
        let start = parse_stream_event(
            Some("content_block_start"),
            r#"{
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "thinking", "thinking": "" }
            }"#,
        )
        .expect("thinking start parses");
        let delta = parse_stream_event(
            Some("content_block_delta"),
            r#"{
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "thinking_delta", "thinking": "需要简短回复。" }
            }"#,
        )
        .expect("thinking delta parses");
        let signature = parse_stream_event(
            Some("content_block_delta"),
            r#"{
                "type": "content_block_delta",
                "index": 0,
                "delta": { "type": "signature_delta", "signature": "sig" }
            }"#,
        )
        .expect("signature delta parses");

        assert_eq!(
            start,
            AnthropicStreamEvent::ContentBlockStart {
                index: 0,
                content_block: AnthropicStreamContentBlockStart::Thinking {
                    thinking: String::new(),
                },
            }
        );
        assert_eq!(
            delta,
            AnthropicStreamEvent::ContentBlockDelta {
                index: 0,
                delta: AnthropicStreamContentBlockDelta::ThinkingDelta {
                    thinking: "需要简短回复。".to_string(),
                },
            }
        );
        assert_eq!(
            signature,
            AnthropicStreamEvent::ContentBlockDelta {
                index: 0,
                delta: AnthropicStreamContentBlockDelta::SignatureDelta {
                    signature: "sig".to_string(),
                },
            }
        );
    }

    #[test]
    fn rejects_mismatched_event_type() {
        let err = parse_stream_event(
            Some("message_start"),
            r#"{
                "type": "content_block_stop",
                "index": 0
            }"#,
        )
        .expect_err("mismatched event must fail");

        assert!(matches!(
            err,
            AnthropicMessagesAdapterError::StreamEventTypeMismatch { .. }
        ));
    }

    #[test]
    fn rejects_invalid_event_json() {
        let err = parse_stream_event(Some("message_start"), r#"{ "type": "message_start" "#)
            .expect_err("invalid JSON must fail");

        assert!(matches!(
            err,
            AnthropicMessagesAdapterError::StreamEventJson(_)
        ));
    }

    #[test]
    fn rejects_unknown_event_type() {
        let err = parse_stream_event(
            Some("unknown_event"),
            r#"{
                "type": "unknown_event"
            }"#,
        )
        .expect_err("unknown event must fail");

        assert!(matches!(
            err,
            AnthropicMessagesAdapterError::StreamEventJson(_)
        ));
    }

    #[test]
    fn translates_text_delta_event() {
        let mut translator = AnthropicMessagesStreamTranslator::new();
        let events = translator.translate(AnthropicStreamEvent::ContentBlockDelta {
            index: 0,
            delta: AnthropicStreamContentBlockDelta::TextDelta {
                text: "你好".to_string(),
            },
        });

        assert_eq!(
            events,
            vec![ModelWireStreamEvent::TextDelta {
                index: 0,
                text: "你好".to_string(),
            }]
        );
    }

    #[test]
    fn translates_thinking_events() {
        let mut translator = AnthropicMessagesStreamTranslator::new();
        let start = translator.translate(AnthropicStreamEvent::ContentBlockStart {
            index: 0,
            content_block: AnthropicStreamContentBlockStart::Thinking {
                thinking: String::new(),
            },
        });
        let delta = translator.translate(AnthropicStreamEvent::ContentBlockDelta {
            index: 0,
            delta: AnthropicStreamContentBlockDelta::ThinkingDelta {
                thinking: "需要简短回复。".to_string(),
            },
        });
        let signature = translator.translate(AnthropicStreamEvent::ContentBlockDelta {
            index: 0,
            delta: AnthropicStreamContentBlockDelta::SignatureDelta {
                signature: "sig".to_string(),
            },
        });

        assert_eq!(
            start,
            vec![ModelWireStreamEvent::ReasoningStarted {
                index: 0,
                text: String::new(),
            }]
        );
        assert_eq!(
            delta,
            vec![ModelWireStreamEvent::ReasoningDelta {
                index: 0,
                text: "需要简短回复。".to_string(),
            }]
        );
        assert_eq!(
            signature,
            vec![ModelWireStreamEvent::ReasoningOpaqueDataDelta {
                index: 0,
                delta: "sig".to_string(),
            }]
        );
    }

    #[test]
    fn translates_error_event() {
        let mut translator = AnthropicMessagesStreamTranslator::new();
        let events = translator.translate(AnthropicStreamEvent::Error {
            error: crate::anthropic_messages::protocol::AnthropicStreamErrorBody {
                kind: "overloaded_error".to_string(),
                message: "Overloaded".to_string(),
            },
        });

        assert_eq!(
            events,
            vec![ModelWireStreamEvent::Error {
                kind: "overloaded_error".to_string(),
                message: "Overloaded".to_string(),
            }]
        );
    }

    #[test]
    fn translates_tool_use_start_and_input_delta() {
        let mut translator = AnthropicMessagesStreamTranslator::new();
        let started = translator.translate(AnthropicStreamEvent::ContentBlockStart {
            index: 1,
            content_block: AnthropicStreamContentBlockStart::ToolUse {
                id: "toolu_1".to_string(),
                name: "read_file".to_string(),
                input: serde_json::json!({}),
            },
        });
        let delta = translator.translate(AnthropicStreamEvent::ContentBlockDelta {
            index: 1,
            delta: AnthropicStreamContentBlockDelta::InputJsonDelta {
                partial_json: "{\"path\":\"src/lib.rs\"}".to_string(),
            },
        });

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
            delta,
            vec![ModelWireStreamEvent::ToolUseInputJsonDelta {
                index: 1,
                partial_json: "{\"path\":\"src/lib.rs\"}".to_string(),
            }]
        );
    }

    #[test]
    fn translates_message_delta_and_stop_to_completion() {
        let mut translator = AnthropicMessagesStreamTranslator::new();
        let delta = translator.translate(AnthropicStreamEvent::MessageDelta {
            delta: AnthropicStreamMessageDelta {
                stop_reason: Some("end_turn".to_string()),
                stop_sequence: None,
            },
            usage: Some(AnthropicUsage {
                input_tokens: Some(10),
                cache_creation_input_tokens: Some(0),
                cache_read_input_tokens: Some(0),
                output_tokens: Some(20),
                output_tokens_details: None,
            }),
        });
        let completed = translator.translate(AnthropicStreamEvent::MessageStop);

        assert_eq!(delta, Vec::new());
        assert_eq!(
            completed,
            vec![ModelWireStreamEvent::MessageCompleted {
                stop_reason: Some("end_turn".to_string()),
                usage: Some(ModelWireUsage {
                    input_tokens: 10,
                    cached_input_tokens: 0,
                    cache_write_input_tokens: 0,
                    output_tokens: 20,
                    reasoning_output_tokens: None,
                }),
            }]
        );
    }
}
