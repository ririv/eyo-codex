use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use serde_json::Value;

use crate::ModelWireStreamEvent;
use crate::anthropic_messages::AnthropicMessagesAdapterError;

#[derive(Debug, Default)]
pub struct AnthropicToolInputAssembler {
    pending_inputs: BTreeMap<u32, PendingToolInput>,
}

#[derive(Debug)]
enum PendingToolInput {
    Initial(Value),
    Fragments(String),
}

impl AnthropicToolInputAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn accept(
        &mut self,
        event: ModelWireStreamEvent,
    ) -> Result<Vec<ModelWireStreamEvent>, AnthropicMessagesAdapterError> {
        match event {
            ModelWireStreamEvent::ToolUseStarted {
                index, ref input, ..
            } => {
                let Entry::Vacant(slot) = self.pending_inputs.entry(index) else {
                    return Err(AnthropicMessagesAdapterError::DuplicateToolInput { index });
                };
                slot.insert(PendingToolInput::Initial(input.clone()));
                Ok(vec![event])
            }
            ModelWireStreamEvent::ToolUseInputJsonDelta {
                index,
                partial_json,
            } => {
                let Some(input) = self.pending_inputs.get_mut(&index) else {
                    return Err(AnthropicMessagesAdapterError::ToolInputDeltaWithoutStart {
                        index,
                    });
                };
                // 空分片不提供新的 JSON；首个非空分片开始替换起始参数。
                if !partial_json.is_empty() {
                    match input {
                        PendingToolInput::Initial(_) => {
                            *input = PendingToolInput::Fragments(partial_json.clone());
                        }
                        PendingToolInput::Fragments(json) => json.push_str(&partial_json),
                    }
                }
                Ok(vec![ModelWireStreamEvent::ToolUseInputJsonDelta {
                    index,
                    partial_json,
                }])
            }
            ModelWireStreamEvent::ContentBlockStopped { index } => {
                let Some(input) = self.pending_inputs.remove(&index) else {
                    return Ok(vec![ModelWireStreamEvent::ContentBlockStopped { index }]);
                };
                let input = match input {
                    PendingToolInput::Initial(input) => input,
                    PendingToolInput::Fragments(json) => {
                        serde_json::from_str(&json).map_err(|source| {
                            AnthropicMessagesAdapterError::ToolInputJson { index, source }
                        })?
                    }
                };
                Ok(vec![
                    ModelWireStreamEvent::ToolUseInputCompleted { index, input },
                    ModelWireStreamEvent::ContentBlockStopped { index },
                ])
            }
            event => Ok(vec![event]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn start_tool(assembler: &mut AnthropicToolInputAssembler, input: Value) {
        assembler
            .accept(ModelWireStreamEvent::ToolUseStarted {
                index: 1,
                id: "toolu_1".to_string(),
                name: "get_status".to_string(),
                input,
            })
            .expect("tool starts");
    }

    #[test]
    fn assembles_tool_input_json_on_content_block_stop() {
        let mut assembler = AnthropicToolInputAssembler::new();
        start_tool(&mut assembler, json!({}));

        let first = assembler
            .accept(ModelWireStreamEvent::ToolUseInputJsonDelta {
                index: 1,
                partial_json: "{\"path\":\"".to_string(),
            })
            .expect("first delta is accepted");
        let second = assembler
            .accept(ModelWireStreamEvent::ToolUseInputJsonDelta {
                index: 1,
                partial_json: "src/lib.rs\"}".to_string(),
            })
            .expect("second delta is accepted");
        let completed = assembler
            .accept(ModelWireStreamEvent::ContentBlockStopped { index: 1 })
            .expect("completed input parses");

        assert_eq!(
            first,
            vec![ModelWireStreamEvent::ToolUseInputJsonDelta {
                index: 1,
                partial_json: "{\"path\":\"".to_string(),
            }]
        );
        assert_eq!(
            second,
            vec![ModelWireStreamEvent::ToolUseInputJsonDelta {
                index: 1,
                partial_json: "src/lib.rs\"}".to_string(),
            }]
        );
        assert_eq!(
            completed,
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
    fn keeps_non_tool_content_block_stop_unchanged() {
        let mut assembler = AnthropicToolInputAssembler::new();

        let events = assembler
            .accept(ModelWireStreamEvent::ContentBlockStopped { index: 0 })
            .expect("stop without tool input is accepted");

        assert_eq!(
            events,
            vec![ModelWireStreamEvent::ContentBlockStopped { index: 0 }]
        );
    }

    #[test]
    fn rejects_invalid_completed_tool_input_json() {
        let mut assembler = AnthropicToolInputAssembler::new();
        start_tool(&mut assembler, json!({}));

        assembler
            .accept(ModelWireStreamEvent::ToolUseInputJsonDelta {
                index: 1,
                partial_json: "{".to_string(),
            })
            .expect("delta is accepted");
        let err = assembler
            .accept(ModelWireStreamEvent::ContentBlockStopped { index: 1 })
            .expect_err("invalid JSON must fail");

        assert!(matches!(
            err,
            AnthropicMessagesAdapterError::ToolInputJson { index: 1, .. }
        ));
    }

    #[test]
    fn completes_tool_with_initial_input_when_there_are_no_json_fragments() {
        for (input, fragments) in [(json!({}), vec![]), (json!({ "verbose": true }), vec![""])] {
            let mut assembler = AnthropicToolInputAssembler::new();
            start_tool(&mut assembler, input.clone());
            for partial_json in fragments {
                assembler
                    .accept(ModelWireStreamEvent::ToolUseInputJsonDelta {
                        index: 1,
                        partial_json: partial_json.to_string(),
                    })
                    .expect("empty delta is accepted");
            }
            assert_eq!(
                assembler
                    .accept(ModelWireStreamEvent::ContentBlockStopped { index: 1 })
                    .unwrap(),
                vec![
                    ModelWireStreamEvent::ToolUseInputCompleted { index: 1, input },
                    ModelWireStreamEvent::ContentBlockStopped { index: 1 },
                ]
            );
        }
    }
}
