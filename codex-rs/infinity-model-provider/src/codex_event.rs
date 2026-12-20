use std::collections::BTreeMap;

use codex_api::ResponseEvent;
use codex_protocol::ResponseItemId;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ReasoningItemReasoningSummary;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::TokenUsage;
use serde_json::Value;
use thiserror::Error;

use crate::CodexToolKinds;
use crate::CodexToolMappingError;
use crate::ModelProviderToolKind;
use crate::ModelWireStreamEvent;
use crate::ModelWireUsage;
use crate::codex_tools::unwrap_freeform_input;
use crate::codex_tools::unwrap_initial_freeform_input;
use crate::reasoning_opaque::OpaqueReasoningData;
use crate::reasoning_opaque::encode_opaque_reasoning_data;

#[derive(Debug, Error)]
pub enum CodexResponseEventMappingError {
    #[error("provider 返回错误事件：kind={kind}, message={message}")]
    ProviderError { kind: String, message: String },
    #[error("收到内容块事件前没有 message_start 事件")]
    ContentBlockWithoutMessage,
    #[error("内容块重复开始：index={index}")]
    DuplicateContentBlock { index: u32 },
    #[error("收到内容块增量时没有对应的开始事件：index={index}, kind={kind}")]
    ContentBlockDeltaWithoutStart { index: u32, kind: &'static str },
    #[error("reasoning 内容块结束时没有 signature：index={index}")]
    MissingReasoningSignature { index: u32 },
    #[error("仍有未结束的内容块时收到 message_completed：content={content:?}, tools={tools:?}")]
    MessageCompletedWithOpenContentBlocks { content: Vec<u32>, tools: Vec<u32> },
    #[error("reasoning 不透明数据无法序列化：{0}")]
    ReasoningOpaqueData(#[from] serde_json::Error),
    #[error("工具调用参数无法序列化：tool={name}, error={source}")]
    ToolInputSerialization {
        name: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("工具输入增量事件缺少对应的 tool_use_start：index={index}")]
    ToolInputDeltaWithoutToolStart { index: u32 },
    #[error("工具输入完成事件缺少对应的 tool_use_start：index={index}")]
    ToolInputCompletedWithoutToolStart { index: u32 },
    #[error("token 用量超过 Codex 支持范围：field={field}, value={value}")]
    TokenUsageOverflow { field: &'static str, value: u64 },
    #[error("token 用量求和溢出：field={field}")]
    TokenUsageSumOverflow { field: &'static str },
    #[error("不支持的 Anthropic stop_reason：{reason}")]
    UnsupportedStopReason { reason: String },
    #[error("Codex 工具语义映射失败：{0}")]
    ToolMapping(#[from] CodexToolMappingError),
}

#[derive(Debug)]
pub struct CodexResponseEventMapper {
    current_response_id: Option<String>,
    content_blocks_by_index: BTreeMap<u32, StartedContentBlock>,
    tools_by_index: BTreeMap<u32, StartedTool>,
    tool_kinds: CodexToolKinds,
}

#[derive(Debug)]
enum StartedContentBlock {
    Text {
        id: String,
        text: String,
    },
    Reasoning {
        id: String,
        text: String,
        signature: String,
        summary_part_started: bool,
    },
    RedactedReasoning {
        id: String,
        data: String,
    },
}

#[derive(Debug)]
struct StartedTool {
    id: String,
    name: crate::ModelProviderToolName,
    kind: ModelProviderToolKind,
}

impl CodexResponseEventMapper {
    pub fn new(tool_kinds: CodexToolKinds) -> Self {
        Self {
            current_response_id: None,
            content_blocks_by_index: BTreeMap::new(),
            tools_by_index: BTreeMap::new(),
            tool_kinds,
        }
    }

    pub fn map_event(
        &mut self,
        event: ModelWireStreamEvent,
    ) -> Result<Vec<ResponseEvent>, CodexResponseEventMappingError> {
        match event {
            ModelWireStreamEvent::MessageStarted { id, model } => {
                self.current_response_id = Some(id);
                Ok(vec![ResponseEvent::ServerModel(model)])
            }
            ModelWireStreamEvent::TextStarted { index, text } => {
                let id = self.content_block_id(index, "text")?;
                self.insert_content_block(
                    index,
                    StartedContentBlock::Text {
                        id: id.clone(),
                        text: text.clone(),
                    },
                )?;
                let mut events = vec![ResponseEvent::OutputItemAdded(message_item(
                    id,
                    String::new(),
                ))];
                if !text.is_empty() {
                    events.push(ResponseEvent::OutputTextDelta(text));
                }
                Ok(events)
            }
            ModelWireStreamEvent::TextDelta { index, text } => {
                let Some(StartedContentBlock::Text {
                    text: current_text, ..
                }) = self.content_blocks_by_index.get_mut(&index)
                else {
                    return Err(
                        CodexResponseEventMappingError::ContentBlockDeltaWithoutStart {
                            index,
                            kind: "text",
                        },
                    );
                };
                if text.is_empty() {
                    return Ok(Vec::new());
                }
                current_text.push_str(&text);
                Ok(vec![ResponseEvent::OutputTextDelta(text)])
            }
            ModelWireStreamEvent::ReasoningStarted { index, text } => {
                let id = self.content_block_id(index, "reasoning")?;
                self.insert_content_block(
                    index,
                    StartedContentBlock::Reasoning {
                        id: id.clone(),
                        text: text.clone(),
                        signature: String::new(),
                        summary_part_started: !text.is_empty(),
                    },
                )?;
                let mut events = vec![ResponseEvent::OutputItemAdded(reasoning_item(
                    id,
                    String::new(),
                    None,
                ))];
                if !text.is_empty() {
                    events.push(ResponseEvent::ReasoningSummaryPartAdded { summary_index: 0 });
                    events.push(ResponseEvent::ReasoningSummaryDelta {
                        delta: text,
                        summary_index: 0,
                    });
                }
                Ok(events)
            }
            ModelWireStreamEvent::ReasoningDelta { index, text } => {
                let Some(StartedContentBlock::Reasoning {
                    text: current_text,
                    summary_part_started,
                    ..
                }) = self.content_blocks_by_index.get_mut(&index)
                else {
                    return Err(
                        CodexResponseEventMappingError::ContentBlockDeltaWithoutStart {
                            index,
                            kind: "reasoning",
                        },
                    );
                };
                if text.is_empty() {
                    return Ok(Vec::new());
                }
                current_text.push_str(&text);
                let mut events = Vec::with_capacity(2);
                if !*summary_part_started {
                    *summary_part_started = true;
                    events.push(ResponseEvent::ReasoningSummaryPartAdded { summary_index: 0 });
                }
                events.push(ResponseEvent::ReasoningSummaryDelta {
                    delta: text,
                    summary_index: 0,
                });
                Ok(events)
            }
            ModelWireStreamEvent::ReasoningOpaqueDataDelta { index, delta } => {
                let Some(StartedContentBlock::Reasoning { signature, .. }) =
                    self.content_blocks_by_index.get_mut(&index)
                else {
                    return Err(
                        CodexResponseEventMappingError::ContentBlockDeltaWithoutStart {
                            index,
                            kind: "reasoning_opaque_data",
                        },
                    );
                };
                signature.push_str(&delta);
                Ok(Vec::new())
            }
            ModelWireStreamEvent::RedactedReasoningStarted { index, opaque_data } => {
                let id = self.content_block_id(index, "redacted_reasoning")?;
                self.insert_content_block(
                    index,
                    StartedContentBlock::RedactedReasoning {
                        id: id.clone(),
                        data: opaque_data,
                    },
                )?;
                Ok(vec![ResponseEvent::OutputItemAdded(reasoning_item(
                    id,
                    String::new(),
                    None,
                ))])
            }
            ModelWireStreamEvent::ToolUseStarted {
                index,
                id,
                name,
                input,
            } => {
                let kind = self.tool_kinds.kind(&name)?;
                let identity = self.tool_kinds.identity(&name)?;
                self.tools_by_index.insert(
                    index,
                    StartedTool {
                        id: id.clone(),
                        name: identity.clone(),
                        kind,
                    },
                );
                let item = match kind {
                    ModelProviderToolKind::JsonSchema => function_call_item(id, identity, input)?,
                    ModelProviderToolKind::Freeform => custom_tool_call_item(
                        id,
                        identity,
                        unwrap_initial_freeform_input(&name, input)?,
                    ),
                };
                Ok(vec![ResponseEvent::OutputItemAdded(item)])
            }
            ModelWireStreamEvent::ToolUseInputJsonDelta {
                index,
                partial_json,
            } => {
                let Some(tool) = self.tools_by_index.get(&index) else {
                    return Err(
                        CodexResponseEventMappingError::ToolInputDeltaWithoutToolStart { index },
                    );
                };
                match tool.kind {
                    ModelProviderToolKind::JsonSchema => {
                        Ok(vec![ResponseEvent::ToolCallInputDelta {
                            item_id: index.to_string(),
                            call_id: Some(tool.id.clone()),
                            delta: partial_json,
                        }])
                    }
                    ModelProviderToolKind::Freeform => Ok(Vec::new()),
                }
            }
            ModelWireStreamEvent::ToolUseInputCompleted { index, input } => {
                let Some(tool) = self.tools_by_index.remove(&index) else {
                    return Err(
                        CodexResponseEventMappingError::ToolInputCompletedWithoutToolStart {
                            index,
                        },
                    );
                };
                let item = match tool.kind {
                    ModelProviderToolKind::JsonSchema => {
                        function_call_item(tool.id, tool.name, input)?
                    }
                    ModelProviderToolKind::Freeform => {
                        let freeform_input = unwrap_freeform_input(&tool.name.wire_name(), input)?;
                        custom_tool_call_item(tool.id, tool.name, freeform_input)
                    }
                };
                Ok(vec![ResponseEvent::OutputItemDone(item)])
            }
            ModelWireStreamEvent::ContentBlockStopped { index } => {
                let Some(block) = self.content_blocks_by_index.remove(&index) else {
                    return Ok(Vec::new());
                };
                let item = match block {
                    StartedContentBlock::Text { id, text } => message_item(id, text),
                    StartedContentBlock::Reasoning {
                        id,
                        text,
                        signature,
                        summary_part_started: _,
                    } => {
                        if signature.is_empty() {
                            return Err(
                                CodexResponseEventMappingError::MissingReasoningSignature { index },
                            );
                        }
                        let opaque_data = encode_opaque_reasoning_data(
                            &OpaqueReasoningData::AnthropicThinkingSignature { signature },
                        )?;
                        reasoning_item(id, text, Some(opaque_data))
                    }
                    StartedContentBlock::RedactedReasoning { id, data } => {
                        let opaque_data = encode_opaque_reasoning_data(
                            &OpaqueReasoningData::AnthropicRedactedThinking { data },
                        )?;
                        reasoning_item(id, String::new(), Some(opaque_data))
                    }
                };
                Ok(vec![ResponseEvent::OutputItemDone(item)])
            }
            ModelWireStreamEvent::MessageCompleted { stop_reason, usage } => {
                if !self.content_blocks_by_index.is_empty() || !self.tools_by_index.is_empty() {
                    return Err(
                        CodexResponseEventMappingError::MessageCompletedWithOpenContentBlocks {
                            content: self.content_blocks_by_index.keys().copied().collect(),
                            tools: self.tools_by_index.keys().copied().collect(),
                        },
                    );
                }
                let response_id = self
                    .current_response_id
                    .take()
                    .ok_or(CodexResponseEventMappingError::ContentBlockWithoutMessage)?;
                Ok(vec![ResponseEvent::Completed {
                    response_id,
                    engine_timing: None,
                    token_usage: usage.map(token_usage_from_model_wire).transpose()?,
                    usage_metadata: None,
                    // Messages 协议未报告 Responses 的推理移除诊断。
                    reasoning_removals: None,
                    end_turn: end_turn_from_stop_reason(stop_reason.as_deref())?,
                }])
            }
            ModelWireStreamEvent::Ping => Ok(Vec::new()),
            ModelWireStreamEvent::Error { kind, message } => {
                tracing::warn!(
                    provider_error_kind = %kind,
                    provider_error_message = %message,
                    "模型服务商返回流式错误事件"
                );
                Err(CodexResponseEventMappingError::ProviderError { kind, message })
            }
        }
    }

    fn content_block_id(
        &self,
        index: u32,
        kind: &'static str,
    ) -> Result<String, CodexResponseEventMappingError> {
        let response_id = self
            .current_response_id
            .as_deref()
            .ok_or(CodexResponseEventMappingError::ContentBlockWithoutMessage)?;
        Ok(format!("{response_id}:{kind}:{index}"))
    }

    fn insert_content_block(
        &mut self,
        index: u32,
        block: StartedContentBlock,
    ) -> Result<(), CodexResponseEventMappingError> {
        if self.content_blocks_by_index.insert(index, block).is_some() {
            return Err(CodexResponseEventMappingError::DuplicateContentBlock { index });
        }
        Ok(())
    }
}

fn message_item(id: String, text: String) -> ResponseItem {
    ResponseItem::Message {
        encrypted_content: None,
        status: None,
        id: Some(ResponseItemId::from_server(id)),
        role: "assistant".to_string(),
        content: if text.is_empty() {
            Vec::new()
        } else {
            vec![ContentItem::OutputText {
                text,
                annotations: None,
                logprobs: None,
            }]
        },
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

fn reasoning_item(id: String, text: String, encrypted_content: Option<String>) -> ResponseItem {
    ResponseItem::Reasoning {
        id: Some(ResponseItemId::from_server(id)),
        summary: if !text.is_empty() {
            vec![ReasoningItemReasoningSummary::SummaryText { text }]
        } else {
            Default::default()
        },
        content: None,
        encrypted_content,
        internal_chat_message_metadata_passthrough: None,
    }
}

fn function_call_item(
    call_id: String,
    name: crate::ModelProviderToolName,
    input: Value,
) -> Result<ResponseItem, CodexResponseEventMappingError> {
    let arguments = serde_json::to_string(&input).map_err(|source| {
        CodexResponseEventMappingError::ToolInputSerialization {
            name: name.wire_name(),
            source,
        }
    })?;
    let (namespace, name) = name.into_parts();
    // Messages 的 tool_use.input 是普通 JSON；协作调用须显式标记明文，否则 V2 按密文分发。
    let encrypted_function_args =
        crate::collaboration::carries_agent_message(namespace.as_deref(), &name).then(Vec::new);
    Ok(ResponseItem::FunctionCall {
        encrypted_content: None,
        status: None,
        id: None,
        name,
        namespace,
        arguments,
        encrypted_function_args,
        call_id,
        internal_chat_message_metadata_passthrough: None,
    })
}

fn custom_tool_call_item(
    call_id: String,
    name: crate::ModelProviderToolName,
    input: String,
) -> ResponseItem {
    let (namespace, name) = name.into_parts();
    ResponseItem::CustomToolCall {
        encrypted_content: None,
        id: None,
        status: None,
        call_id,
        name,
        namespace,
        input,
        internal_chat_message_metadata_passthrough: None,
    }
}

fn token_usage_from_model_wire(
    usage: ModelWireUsage,
) -> Result<TokenUsage, CodexResponseEventMappingError> {
    let input_tokens = usage
        .input_tokens
        .checked_add(usage.cached_input_tokens)
        .and_then(|total| total.checked_add(usage.cache_write_input_tokens))
        .ok_or(CodexResponseEventMappingError::TokenUsageSumOverflow {
            field: "input_tokens",
        })?;
    let total_tokens = input_tokens.checked_add(usage.output_tokens).ok_or(
        CodexResponseEventMappingError::TokenUsageSumOverflow {
            field: "total_tokens",
        },
    )?;
    let output_tokens = checked_i64("output_tokens", usage.output_tokens)?;
    // 推理已包含在输出总量中。Codex 的整数协议使用零承载缺失的推理明细。
    let reasoning_output_tokens = usage
        .reasoning_output_tokens
        .map(|tokens| checked_i64("reasoning_output_tokens", tokens))
        .transpose()?
        .unwrap_or_default();
    Ok(TokenUsage {
        input_tokens: checked_i64("input_tokens", input_tokens)?,
        cached_input_tokens: checked_i64("cached_input_tokens", usage.cached_input_tokens)?,
        cache_write_input_tokens: checked_i64(
            "cache_write_input_tokens",
            usage.cache_write_input_tokens,
        )?,
        output_tokens,
        reasoning_output_tokens,
        total_tokens: checked_i64("total_tokens", total_tokens)?,
        codex_rollout_budget_units: None,
    })
}

fn checked_i64(field: &'static str, value: u64) -> Result<i64, CodexResponseEventMappingError> {
    i64::try_from(value)
        .map_err(|_| CodexResponseEventMappingError::TokenUsageOverflow { field, value })
}

fn end_turn_from_stop_reason(
    stop_reason: Option<&str>,
) -> Result<Option<bool>, CodexResponseEventMappingError> {
    match stop_reason {
        None => Ok(None),
        Some("tool_use") => Ok(Some(false)),
        // 拒绝正文已通过文本事件交付，不是流连接失败，也不应请求下一轮。
        Some("end_turn" | "max_tokens" | "stop_sequence" | "refusal") => Ok(Some(true)),
        Some(reason) => Err(CodexResponseEventMappingError::UnsupportedStopReason {
            reason: reason.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::ModelProviderTool;

    use super::*;

    #[test]
    fn maps_text_stream_into_codex_events() {
        let mut mapper = CodexResponseEventMapper::new(CodexToolKinds::default());

        let started = mapper
            .map_event(ModelWireStreamEvent::MessageStarted {
                id: "msg_1".to_string(),
                model: "claude-sonnet-4-20250514".to_string(),
            })
            .expect("message_start 应该映射成功");
        let text_started = mapper
            .map_event(ModelWireStreamEvent::TextStarted {
                index: 0,
                text: String::new(),
            })
            .expect("text_start 应该映射成功");
        let delta = mapper
            .map_event(ModelWireStreamEvent::TextDelta {
                index: 0,
                text: "你好".to_string(),
            })
            .expect("text_delta 应该映射成功");
        let text_completed = mapper
            .map_event(ModelWireStreamEvent::ContentBlockStopped { index: 0 })
            .expect("content_block_stop 应该映射成功");
        let completed = mapper
            .map_event(ModelWireStreamEvent::MessageCompleted {
                stop_reason: Some("end_turn".to_string()),
                usage: Some(ModelWireUsage {
                    input_tokens: 3,
                    cached_input_tokens: 0,
                    cache_write_input_tokens: 0,
                    output_tokens: 5,
                    reasoning_output_tokens: None,
                }),
            })
            .expect("message_completed 应该映射成功");

        assert!(
            matches!(&started[0], ResponseEvent::ServerModel(model) if model == "claude-sonnet-4-20250514")
        );
        assert!(matches!(
            &text_started[0],
            ResponseEvent::OutputItemAdded(ResponseItem::Message { id: Some(id), role, .. })
                if id.as_str() == "msg_1:text:0" && role == "assistant"
        ));
        assert!(matches!(
            &delta[..],
            [ResponseEvent::OutputTextDelta(text)] if text == "你好"
        ));
        assert!(matches!(
            &text_completed[0],
            ResponseEvent::OutputItemDone(ResponseItem::Message { content, .. })
                if content == &vec![ContentItem::OutputText { text: "你好".to_string(), annotations: None, logprobs: None }]
        ));
        assert!(matches!(
            &completed[0],
            ResponseEvent::Completed {
                response_id,
                engine_timing: None,
                token_usage: Some(TokenUsage {
                    input_tokens: 3,
                    output_tokens: 5,
                    total_tokens: 8,
                    ..
                }),
                usage_metadata: None,
                reasoning_removals: None,
                end_turn: Some(true),
            } if response_id == "msg_1"
        ));
    }

    #[test]
    fn maps_reasoning_stream_and_preserves_signature() {
        let mut mapper = CodexResponseEventMapper::new(CodexToolKinds::default());
        mapper
            .map_event(ModelWireStreamEvent::MessageStarted {
                id: "msg_reasoning".to_string(),
                model: "claude-sonnet-4-20250514".to_string(),
            })
            .expect("message_start 应该映射成功");

        let started = mapper
            .map_event(ModelWireStreamEvent::ReasoningStarted {
                index: 0,
                text: String::new(),
            })
            .expect("thinking start 应该映射成功");
        let first_delta = mapper
            .map_event(ModelWireStreamEvent::ReasoningDelta {
                index: 0,
                text: "先".to_string(),
            })
            .expect("首个 thinking delta 应该映射成功");
        let second_delta = mapper
            .map_event(ModelWireStreamEvent::ReasoningDelta {
                index: 0,
                text: "分析".to_string(),
            })
            .expect("thinking delta 应该映射成功");
        let signature = mapper
            .map_event(ModelWireStreamEvent::ReasoningOpaqueDataDelta {
                index: 0,
                delta: "signature_1".to_string(),
            })
            .expect("signature delta 应该映射成功");
        let completed = mapper
            .map_event(ModelWireStreamEvent::ContentBlockStopped { index: 0 })
            .expect("thinking block 应该结束成功");

        assert!(matches!(
            &started[..],
            [ResponseEvent::OutputItemAdded(ResponseItem::Reasoning { id: Some(id), .. })]
                if id.as_str() == "msg_reasoning:reasoning:0"
        ));
        assert!(matches!(
            &first_delta[..],
            [
                ResponseEvent::ReasoningSummaryPartAdded { summary_index: 0 },
                ResponseEvent::ReasoningSummaryDelta { delta, summary_index: 0 },
            ] if delta == "先"
        ));
        assert!(matches!(
            &second_delta[..],
            [ResponseEvent::ReasoningSummaryDelta { delta, summary_index: 0 }]
                if delta == "分析"
        ));
        assert!(signature.is_empty());
        let ResponseEvent::OutputItemDone(ResponseItem::Reasoning {
            summary,
            content: None,
            encrypted_content: Some(opaque_data),
            ..
        }) = &completed[0]
        else {
            panic!("结束事件应该包含完整 reasoning item");
        };
        assert_eq!(
            summary,
            &vec![ReasoningItemReasoningSummary::SummaryText {
                text: "先分析".to_string(),
            }]
        );
        assert_eq!(
            crate::reasoning_opaque::decode_opaque_reasoning_data(opaque_data)
                .expect("不透明数据应该可解码"),
            OpaqueReasoningData::AnthropicThinkingSignature {
                signature: "signature_1".to_string(),
            }
        );
    }

    #[test]
    fn maps_redacted_reasoning_without_exposing_text() {
        let mut mapper = CodexResponseEventMapper::new(CodexToolKinds::default());
        mapper
            .map_event(ModelWireStreamEvent::MessageStarted {
                id: "msg_redacted".to_string(),
                model: "claude-sonnet-4-20250514".to_string(),
            })
            .expect("message_start 应该映射成功");
        let started = mapper
            .map_event(ModelWireStreamEvent::RedactedReasoningStarted {
                index: 0,
                opaque_data: "redacted_1".to_string(),
            })
            .expect("redacted thinking 应该映射成功");
        let completed = mapper
            .map_event(ModelWireStreamEvent::ContentBlockStopped { index: 0 })
            .expect("redacted thinking 应该结束成功");

        assert!(matches!(
            &started[..],
            [ResponseEvent::OutputItemAdded(ResponseItem::Reasoning {
                content: None,
                encrypted_content: None,
                ..
            })]
        ));
        let ResponseEvent::OutputItemDone(ResponseItem::Reasoning {
            content: None,
            encrypted_content: Some(opaque_data),
            ..
        }) = &completed[0]
        else {
            panic!("结束事件应该包含 redacted reasoning 数据");
        };
        assert_eq!(
            crate::reasoning_opaque::decode_opaque_reasoning_data(opaque_data)
                .expect("不透明数据应该可解码"),
            OpaqueReasoningData::AnthropicRedactedThinking {
                data: "redacted_1".to_string(),
            }
        );
    }

    #[test]
    fn marks_only_agent_message_tool_inputs_as_explicit_plaintext() {
        for (ns, name, marker) in [
            ("collaboration", "spawn_agent", Some(vec![])),
            ("collaboration", "followup_task", Some(vec![])),
            ("collaboration", "send_message", Some(vec![])),
            ("collaboration", "wait_agent", None),
            ("custom", "spawn_agent", None),
        ] {
            let item = function_call_item(
                "call".into(),
                crate::ModelProviderToolName::Namespaced {
                    namespace: ns.into(),
                    name: name.into(),
                },
                json!({"message":"计算 37 × 14"}),
            )
            .unwrap();
            let ResponseItem::FunctionCall {
                encrypted_function_args,
                arguments,
                ..
            } = item
            else {
                panic!("应生成函数调用");
            };
            assert_eq!(encrypted_function_args, marker);
            assert_eq!(
                serde_json::from_str::<Value>(&arguments).unwrap(),
                json!({"message":"计算 37 × 14"})
            );
        }
    }

    #[test]
    fn restores_namespaced_function_and_freeform_calls() {
        for kind in [
            ModelProviderToolKind::JsonSchema,
            ModelProviderToolKind::Freeform,
        ] {
            let identity = crate::ModelProviderToolName::Namespaced {
                namespace: "functions".to_owned(),
                name: "exec".to_owned(),
            };
            let tool = ModelProviderTool {
                name: identity.clone(),
                description: String::new(),
                input_schema: json!({"type": "object"}),
                kind,
            };
            let mut mapper = CodexResponseEventMapper::new(CodexToolKinds::from_tools(&[tool]));
            mapper
                .map_event(ModelWireStreamEvent::MessageStarted {
                    id: "msg".to_owned(),
                    model: "claude-test".to_owned(),
                })
                .unwrap();
            mapper
                .map_event(ModelWireStreamEvent::ToolUseStarted {
                    index: 0,
                    id: "call".to_owned(),
                    name: identity.wire_name(),
                    input: json!({}),
                })
                .unwrap();
            let events = mapper
                .map_event(ModelWireStreamEvent::ToolUseInputCompleted {
                    index: 0,
                    input: match kind {
                        ModelProviderToolKind::JsonSchema => json!({"command": "pwd"}),
                        ModelProviderToolKind::Freeform => json!({"input": "pwd"}),
                    },
                })
                .unwrap();
            match &events[0] {
                ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                    namespace,
                    name,
                    ..
                })
                | ResponseEvent::OutputItemDone(ResponseItem::CustomToolCall {
                    namespace,
                    name,
                    ..
                }) => {
                    assert_eq!(namespace.as_deref(), Some("functions"));
                    assert_eq!(name, "exec");
                }
                event => panic!("unexpected tool event: {event:?}"),
            }
        }
    }

    #[test]
    fn maps_tool_use_stream_into_function_call_events() {
        let tool = ModelProviderTool {
            name: crate::ModelProviderToolName::Plain("read_file".to_string()),
            description: "读取文件".to_string(),
            input_schema: json!({ "type": "object" }),
            kind: ModelProviderToolKind::JsonSchema,
        };
        let mut mapper = CodexResponseEventMapper::new(CodexToolKinds::from_tools(&[tool]));

        let started = mapper
            .map_event(ModelWireStreamEvent::ToolUseStarted {
                index: 1,
                id: "toolu_1".to_string(),
                name: "read_file".to_string(),
                input: json!({}),
            })
            .expect("tool_use_start 应该映射成功");
        let delta = mapper
            .map_event(ModelWireStreamEvent::ToolUseInputJsonDelta {
                index: 1,
                partial_json: r#"{"path":"README.md"}"#.to_string(),
            })
            .expect("tool input delta 应该映射成功");
        let completed = mapper
            .map_event(ModelWireStreamEvent::ToolUseInputCompleted {
                index: 1,
                input: json!({ "path": "README.md" }),
            })
            .expect("tool input completed 应该映射成功");

        assert!(matches!(
            &started[0],
            ResponseEvent::OutputItemAdded(ResponseItem::FunctionCall { call_id, name, .. })
                if call_id == "toolu_1" && name == "read_file"
        ));
        assert!(matches!(
            &delta[..],
            [ResponseEvent::ToolCallInputDelta {
                item_id,
                call_id: Some(call_id),
                delta,
            }] if item_id == "1" && call_id == "toolu_1" && delta == r#"{"path":"README.md"}"#
        ));
        assert!(matches!(
            &completed[0],
            ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                call_id,
                name,
                arguments,
                ..
            }) if call_id == "toolu_1"
                && name == "read_file"
                && arguments == r#"{"path":"README.md"}"#
        ));
    }

    #[test]
    fn maps_freeform_tool_use_into_custom_tool_call_events() {
        let tool = ModelProviderTool {
            name: crate::ModelProviderToolName::Plain("apply_patch".to_string()),
            description: "应用补丁".to_string(),
            input_schema: json!({ "type": "object" }),
            kind: ModelProviderToolKind::Freeform,
        };
        let mut mapper = CodexResponseEventMapper::new(CodexToolKinds::from_tools(&[tool]));

        let started = mapper
            .map_event(ModelWireStreamEvent::ToolUseStarted {
                index: 1,
                id: "toolu_patch".to_string(),
                name: "apply_patch".to_string(),
                input: json!({}),
            })
            .expect("freeform tool_use_start 应该映射成功");
        let delta = mapper
            .map_event(ModelWireStreamEvent::ToolUseInputJsonDelta {
                index: 1,
                partial_json: r#"{"input":"*** Begin"#.to_string(),
            })
            .expect("freeform JSON 增量应该被安全忽略");
        let completed = mapper
            .map_event(ModelWireStreamEvent::ToolUseInputCompleted {
                index: 1,
                input: json!({ "input": "*** Begin Patch\n*** End Patch" }),
            })
            .expect("freeform tool_use 应该结束成功");

        assert!(matches!(
            &started[0],
            ResponseEvent::OutputItemAdded(ResponseItem::CustomToolCall {
                call_id,
                name,
                input,
                ..
            }) if call_id == "toolu_patch" && name == "apply_patch" && input.is_empty()
        ));
        assert!(delta.is_empty());
        assert!(matches!(
            &completed[0],
            ResponseEvent::OutputItemDone(ResponseItem::CustomToolCall {
                call_id,
                name,
                input,
                ..
            }) if call_id == "toolu_patch"
                && name == "apply_patch"
                && input == "*** Begin Patch\n*** End Patch"
        ));
    }

    #[test]
    fn maps_refusal_to_a_completed_turn() {
        let mut mapper = CodexResponseEventMapper::new(CodexToolKinds::default());
        mapper
            .map_event(ModelWireStreamEvent::MessageStarted {
                id: "msg_1".to_string(),
                model: "claude-sonnet-4-20250514".to_string(),
            })
            .unwrap();
        mapper
            .map_event(ModelWireStreamEvent::TextStarted {
                index: 0,
                text: "无法满足此请求。".to_string(),
            })
            .unwrap();
        let text = mapper
            .map_event(ModelWireStreamEvent::ContentBlockStopped { index: 0 })
            .unwrap();
        assert!(matches!(
            text.as_slice(),
            [ResponseEvent::OutputItemDone(ResponseItem::Message { content, .. })]
                if matches!(content.as_slice(), [ContentItem::OutputText { text, .. }] if text == "无法满足此请求。")
        ));

        let events = mapper
            .map_event(ModelWireStreamEvent::MessageCompleted {
                stop_reason: Some("refusal".to_string()),
                usage: None,
            })
            .unwrap();

        assert!(matches!(
            events.as_slice(),
            [ResponseEvent::Completed { response_id, end_turn: Some(true), .. }]
                if response_id == "msg_1"
        ));
    }

    #[test]
    fn rejects_unknown_stop_reason_explicitly() {
        let mut mapper = CodexResponseEventMapper::new(CodexToolKinds::default());
        mapper
            .map_event(ModelWireStreamEvent::MessageStarted {
                id: "msg_1".to_string(),
                model: "claude-sonnet-4-20250514".to_string(),
            })
            .expect("message_start 应该映射成功");

        let error = mapper
            .map_event(ModelWireStreamEvent::MessageCompleted {
                stop_reason: Some("new_reason".to_string()),
                usage: None,
            })
            .expect_err("未知 stop_reason 必须显式失败");

        assert!(matches!(
            error,
            CodexResponseEventMappingError::UnsupportedStopReason { reason }
                if reason == "new_reason"
        ));
    }
}
