use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ContentItem;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ReasoningItemReasoningSummary;
use codex_protocol::models::ResponseItem;
use codex_tools::ToolSpec;
use serde_json::Value;
use thiserror::Error;

use crate::ModelProviderContent;
use crate::ModelProviderMessage;
use crate::ModelProviderRole;
use crate::ModelProviderTool;
use crate::ModelProviderToolKind;
use crate::ModelProviderToolResultContent;
use crate::ModelProviderToolResultStatus;
use crate::ModelProviderTurnRequest;
use crate::codex_tools::freeform_input_schema;
use crate::codex_tools::wrap_freeform_input;
use crate::reasoning_opaque::OpaqueReasoningData;
use crate::reasoning_opaque::decode_opaque_reasoning_data;

#[derive(Debug, Error)]
pub enum CodexPromptMappingError {
    #[error("不支持的 Codex 历史项：{kind}")]
    UnsupportedResponseItem { kind: &'static str },
    #[error("Messages 无法发送加密或空的 Agent 协作消息")]
    AgentMessageRequiresPlaintext,
    #[error("不支持的消息角色：{role}")]
    UnsupportedMessageRole { role: String },
    #[error("不支持的消息内容：{kind}")]
    UnsupportedContentItem { kind: &'static str },
    #[error("工具映射后的 wire 名称重复：{name}")]
    DuplicateToolName { name: String },
    #[error("工具调用参数不是合法 JSON：tool={name}, error={source}")]
    InvalidToolArguments {
        name: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("不支持的工具结果内容：{kind}")]
    UnsupportedToolResultContent { kind: &'static str },
    #[error(
        "Anthropic Messages 不支持没有 call_id 的独立函数输出：namespace={namespace:?}, name={name:?}"
    )]
    UnsupportedStandaloneFunctionCallOutput {
        namespace: Option<String>,
        name: Option<String>,
    },
    #[error("不支持的工具定义：{kind}")]
    UnsupportedToolSpec { kind: &'static str },
    #[error("不支持的工具特性：tool={name}, feature={feature}")]
    UnsupportedToolFeature { name: String, feature: &'static str },
    #[error("工具参数 schema 无法序列化：tool={name}, error={source}")]
    ToolSchemaSerialization {
        name: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("reasoning 历史项缺少模型服务商不透明数据")]
    MissingReasoningOpaqueData,
    #[error("reasoning 历史项的不透明数据无法识别：{0}")]
    InvalidReasoningOpaqueData(#[source] serde_json::Error),
    #[error("Anthropic reasoning 历史项不能包含 raw content")]
    AnthropicReasoningContainsRawContent,
    #[error("Anthropic redacted reasoning 历史项不能包含可见摘要")]
    AnthropicRedactedReasoningContainsSummary,
}

pub fn turn_request_from_codex_items(
    model: String,
    max_output_tokens: u32,
    base_instructions: &BaseInstructions,
    input: &[ResponseItem],
    tools: &[ToolSpec],
) -> Result<ModelProviderTurnRequest, CodexPromptMappingError> {
    let mut system_parts = Vec::new();
    push_instruction_part(&mut system_parts, base_instructions.text.clone());
    let mut messages = Vec::new();
    for item in input {
        match item {
            ResponseItem::Message { role, content, .. }
                if matches!(role.as_str(), "system" | "developer") =>
            {
                push_instruction_part(&mut system_parts, instruction_text_from_content(content)?);
            }
            item => messages.push(message_from_response_item(item)?),
        }
    }
    let messages = coalesce_adjacent_messages(messages);
    let tools = tools_from_codex_tool_specs(tools)?;
    let system = (!system_parts.is_empty()).then(|| system_parts.join("\n\n"));

    Ok(ModelProviderTurnRequest {
        model,
        reasoning: None,
        max_output_tokens,
        system,
        messages,
        tools,
    })
}

fn push_instruction_part(parts: &mut Vec<String>, part: String) {
    if !part.trim().is_empty() {
        parts.push(part);
    }
}

fn instruction_text_from_content(
    content: &[ContentItem],
) -> Result<String, CodexPromptMappingError> {
    content
        .iter()
        .map(|item| match item {
            ContentItem::InputText { text } | ContentItem::OutputText { text, .. } => {
                Ok(text.as_str())
            }
            ContentItem::InputImage { .. } => {
                Err(CodexPromptMappingError::UnsupportedContentItem {
                    kind: "instruction_input_image",
                })
            }
            ContentItem::InputAudio { .. } => {
                Err(CodexPromptMappingError::UnsupportedContentItem {
                    kind: "instruction_input_audio",
                })
            }
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|parts| parts.join("\n"))
}

fn message_from_response_item(
    item: &ResponseItem,
) -> Result<ModelProviderMessage, CodexPromptMappingError> {
    match item {
        ResponseItem::Message { role, content, .. } => Ok(ModelProviderMessage {
            role: role_from_codex_role(role)?,
            content: content
                .iter()
                .map(content_from_codex_content_item)
                .collect::<Result<Vec<_>, _>>()?,
        }),
        ResponseItem::FunctionCall {
            name,
            namespace,
            arguments,
            call_id,
            ..
        } => {
            let input = serde_json::from_str::<Value>(arguments).map_err(|source| {
                CodexPromptMappingError::InvalidToolArguments {
                    name: crate::ModelProviderToolName::from_parts(namespace.clone(), name.clone())
                        .wire_name(),
                    source,
                }
            })?;
            Ok(ModelProviderMessage {
                role: ModelProviderRole::Assistant,
                content: vec![ModelProviderContent::ToolUse {
                    id: call_id.clone(),
                    name: crate::ModelProviderToolName::from_parts(namespace.clone(), name.clone())
                        .wire_name(),
                    input,
                }],
            })
        }
        ResponseItem::FunctionCallOutput {
            call_id: Some(call_id),
            output,
            ..
        } => Ok(ModelProviderMessage {
            role: ModelProviderRole::User,
            content: vec![ModelProviderContent::ToolResult {
                tool_use_id: call_id.clone(),
                content: tool_result_content_from_payload(output)?,
                status: tool_result_status(output.success),
            }],
        }),
        ResponseItem::FunctionCallOutput {
            call_id: None,
            name,
            namespace,
            ..
        } => Err(
            CodexPromptMappingError::UnsupportedStandaloneFunctionCallOutput {
                namespace: namespace.clone(),
                name: name.clone(),
            },
        ),
        ResponseItem::AgentMessage {
            author,
            recipient,
            content,
            ..
        } => {
            let text = crate::collaboration::attributed_agent_text(author, recipient, content)
                .ok_or(CodexPromptMappingError::AgentMessageRequiresPlaintext)?;
            Ok(ModelProviderMessage {
                role: ModelProviderRole::User,
                content: vec![ModelProviderContent::Text { text }],
            })
        }
        ResponseItem::Reasoning {
            summary,
            content,
            encrypted_content,
            ..
        } => reasoning_message(
            summary,
            content.as_ref().is_some_and(|content| !content.is_empty()),
            encrypted_content.as_deref(),
        ),
        ResponseItem::LocalShellCall { .. } => unsupported_response_item("local_shell_call"),
        ResponseItem::ToolSearchCall { .. } => unsupported_response_item("tool_search_call"),
        ResponseItem::CustomToolCall {
            call_id,
            name,
            namespace,
            input,
            ..
        } => Ok(ModelProviderMessage {
            role: ModelProviderRole::Assistant,
            content: vec![ModelProviderContent::ToolUse {
                id: call_id.clone(),
                name: crate::ModelProviderToolName::from_parts(namespace.clone(), name.clone())
                    .wire_name(),
                input: wrap_freeform_input(input),
            }],
        }),
        ResponseItem::CustomToolCallOutput {
            call_id, output, ..
        } => Ok(ModelProviderMessage {
            role: ModelProviderRole::User,
            content: vec![ModelProviderContent::ToolResult {
                tool_use_id: call_id.clone(),
                content: tool_result_content_from_payload(output)?,
                status: tool_result_status(output.success),
            }],
        }),
        ResponseItem::ToolSearchOutput { .. } => unsupported_response_item("tool_search_output"),
        ResponseItem::WebSearchCall { .. } => unsupported_response_item("web_search_call"),
        ResponseItem::ImageGenerationCall { .. } => {
            unsupported_response_item("image_generation_call")
        }
        ResponseItem::Compaction { .. } => unsupported_response_item("compaction"),
        ResponseItem::CompactionTrigger { .. } => unsupported_response_item("compaction_trigger"),
        ResponseItem::ContextCompaction { .. } => unsupported_response_item("context_compaction"),
        ResponseItem::AdditionalTools { .. } => unsupported_response_item("additional_tools"),
        ResponseItem::ConfigurationUpdate { .. } => {
            unsupported_response_item("configuration_update")
        }
        ResponseItem::Other => unsupported_response_item("other"),
    }
}

fn reasoning_message(
    summary: &[ReasoningItemReasoningSummary],
    has_raw_content: bool,
    encrypted_content: Option<&str>,
) -> Result<ModelProviderMessage, CodexPromptMappingError> {
    let opaque_data = encrypted_content
        .ok_or(CodexPromptMappingError::MissingReasoningOpaqueData)
        .and_then(|data| {
            decode_opaque_reasoning_data(data)
                .map_err(CodexPromptMappingError::InvalidReasoningOpaqueData)
        })?;
    if has_raw_content {
        return Err(CodexPromptMappingError::AnthropicReasoningContainsRawContent);
    }
    let content = match opaque_data {
        OpaqueReasoningData::AnthropicThinkingSignature { signature } => {
            let text = summary
                .iter()
                .map(|item| match item {
                    ReasoningItemReasoningSummary::SummaryText { text } => text.as_str(),
                })
                .collect::<String>();
            ModelProviderContent::Reasoning {
                text,
                opaque_data: signature,
            }
        }
        OpaqueReasoningData::AnthropicRedactedThinking { data } => {
            if !summary.is_empty() {
                return Err(CodexPromptMappingError::AnthropicRedactedReasoningContainsSummary);
            }
            ModelProviderContent::RedactedReasoning { opaque_data: data }
        }
    };
    Ok(ModelProviderMessage {
        role: ModelProviderRole::Assistant,
        content: vec![content],
    })
}

fn coalesce_adjacent_messages(messages: Vec<ModelProviderMessage>) -> Vec<ModelProviderMessage> {
    let mut coalesced: Vec<ModelProviderMessage> = Vec::new();
    for message in messages {
        if let Some(previous) = coalesced.last_mut()
            && previous.role == message.role
        {
            previous.content.extend(message.content);
        } else {
            coalesced.push(message);
        }
    }
    coalesced
}

fn unsupported_response_item(
    kind: &'static str,
) -> Result<ModelProviderMessage, CodexPromptMappingError> {
    Err(CodexPromptMappingError::UnsupportedResponseItem { kind })
}

fn role_from_codex_role(role: &str) -> Result<ModelProviderRole, CodexPromptMappingError> {
    match role {
        "user" => Ok(ModelProviderRole::User),
        "assistant" => Ok(ModelProviderRole::Assistant),
        role => Err(CodexPromptMappingError::UnsupportedMessageRole {
            role: role.to_string(),
        }),
    }
}

fn content_from_codex_content_item(
    item: &ContentItem,
) -> Result<ModelProviderContent, CodexPromptMappingError> {
    match item {
        ContentItem::InputText { text } | ContentItem::OutputText { text, .. } => {
            Ok(ModelProviderContent::Text { text: text.clone() })
        }
        ContentItem::InputImage { .. } => Err(CodexPromptMappingError::UnsupportedContentItem {
            kind: "input_image",
        }),
        ContentItem::InputAudio { .. } => Err(CodexPromptMappingError::UnsupportedContentItem {
            kind: "input_audio",
        }),
    }
}

fn tool_result_content_from_payload(
    payload: &FunctionCallOutputPayload,
) -> Result<Vec<ModelProviderToolResultContent>, CodexPromptMappingError> {
    match &payload.body {
        FunctionCallOutputBody::Text(text) => Ok(vec![ModelProviderToolResultContent::Text {
            text: text.clone(),
        }]),
        FunctionCallOutputBody::ContentItems(items) => items
            .iter()
            .map(tool_result_content_from_content_item)
            .collect(),
    }
}

fn tool_result_content_from_content_item(
    item: &FunctionCallOutputContentItem,
) -> Result<ModelProviderToolResultContent, CodexPromptMappingError> {
    match item {
        FunctionCallOutputContentItem::InputText { text } => {
            Ok(ModelProviderToolResultContent::Text { text: text.clone() })
        }
        FunctionCallOutputContentItem::InputImage { .. } => {
            Err(CodexPromptMappingError::UnsupportedToolResultContent {
                kind: "input_image",
            })
        }
        FunctionCallOutputContentItem::InputAudio { .. } => {
            Err(CodexPromptMappingError::UnsupportedToolResultContent {
                kind: "input_audio",
            })
        }
        FunctionCallOutputContentItem::EncryptedContent { .. } => {
            Err(CodexPromptMappingError::UnsupportedToolResultContent {
                kind: "encrypted_content",
            })
        }
    }
}

fn tool_result_status(success: Option<bool>) -> ModelProviderToolResultStatus {
    match success {
        Some(false) => ModelProviderToolResultStatus::Error,
        Some(true) | None => ModelProviderToolResultStatus::Success,
    }
}

fn tool_from_codex_tool_spec(
    tool: &ToolSpec,
) -> Result<ModelProviderTool, CodexPromptMappingError> {
    match tool {
        ToolSpec::Function(tool) => {
            if tool.defer_loading.is_some() {
                return Err(CodexPromptMappingError::UnsupportedToolFeature {
                    name: tool.name.clone(),
                    feature: "defer_loading",
                });
            }
            Ok(ModelProviderTool {
                name: crate::ModelProviderToolName::Plain(tool.name.clone()),
                description: tool.description.clone(),
                input_schema: serde_json::to_value(&tool.parameters).map_err(|source| {
                    CodexPromptMappingError::ToolSchemaSerialization {
                        name: tool.name.clone(),
                        source,
                    }
                })?,
                kind: ModelProviderToolKind::JsonSchema,
            })
        }
        ToolSpec::Namespace { .. } => unsupported_tool_spec("namespace"),
        ToolSpec::ToolSearch { .. } => unsupported_tool_spec("tool_search"),
        ToolSpec::WebSearch { .. } => unsupported_tool_spec("web_search"),
        ToolSpec::Freeform(tool) => {
            let input_description = format!(
                "完整的 freeform 输入文本。格式类型：{}；语法：{}；语法定义：\n{}",
                tool.format.r#type, tool.format.syntax, tool.format.definition
            );
            Ok(ModelProviderTool {
                name: crate::ModelProviderToolName::Plain(tool.name.clone()),
                description: tool.description.clone(),
                input_schema: freeform_input_schema(&input_description),
                kind: ModelProviderToolKind::Freeform,
            })
        }
    }
}

fn tools_from_codex_tool_specs(
    tools: &[ToolSpec],
) -> Result<Vec<ModelProviderTool>, CodexPromptMappingError> {
    let mut mapped = Vec::new();
    for spec in tools {
        match spec {
            ToolSpec::Namespace(namespace) => {
                for member in &namespace.tools {
                    let member = match member {
                        codex_tools::ResponsesApiNamespaceTool::Function(tool) => {
                            ToolSpec::Function(tool.clone())
                        }
                        codex_tools::ResponsesApiNamespaceTool::Custom(tool) => {
                            ToolSpec::Freeform(tool.clone())
                        }
                    };
                    let mut tool = tool_from_codex_tool_spec(&member)?;
                    tool.name = crate::ModelProviderToolName::from_parts(
                        Some(namespace.name.clone()),
                        member.name().to_owned(),
                    );
                    if !namespace.description.is_empty() {
                        tool.description =
                            format!("{}\n\n{}", namespace.description, tool.description);
                    }
                    mapped.push(tool);
                }
            }
            spec => mapped.push(tool_from_codex_tool_spec(spec)?),
        }
    }
    let mut wire_names = std::collections::BTreeSet::new();
    for tool in &mapped {
        let name = tool.name.wire_name();
        if !wire_names.insert(name.clone()) {
            return Err(CodexPromptMappingError::DuplicateToolName { name });
        }
    }
    Ok(mapped)
}

fn unsupported_tool_spec(kind: &'static str) -> Result<ModelProviderTool, CodexPromptMappingError> {
    Err(CodexPromptMappingError::UnsupportedToolSpec { kind })
}

#[cfg(test)]
mod tests {
    use codex_protocol::ResponseItemId;
    use codex_protocol::models::FunctionCallOutputContentItem;
    use codex_protocol::models::FunctionCallOutputPayload;
    use codex_protocol::models::ResponseItem;
    use codex_tools::AdditionalProperties;
    use codex_tools::FreeformTool;
    use codex_tools::FreeformToolFormat;
    use codex_tools::JsonSchema;
    use codex_tools::JsonSchemaPrimitiveType;
    use codex_tools::JsonSchemaType;
    use codex_tools::ResponsesApiTool;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn sends_attributed_tasks_followups_and_replies_as_messages_user_text() {
        for (author, recipient, text, trigger_turn) in [
            ("/root", "/root/child", "计算 37 × 14", true),
            ("/root", "/root/child", "再算一次", true),
            ("/root/child", "/root", "结果是 518", false),
        ] {
            let item = codex_protocol::protocol::InterAgentCommunication::new(
                author.parse().unwrap(),
                recipient.parse().unwrap(),
                vec![],
                text.into(),
                trigger_turn,
            )
            .to_model_input_item();
            let request = turn_request_from_codex_items(
                "test".into(),
                128,
                &BaseInstructions {
                    text: String::new(),
                    provenance: None,
                },
                &[item],
                &[],
            )
            .unwrap();
            let body = serde_json::to_value(
                crate::anthropic_messages::anthropic_messages_request_from_model_wire(
                    request.into(),
                ),
            )
            .unwrap();
            assert!(body.get("system").is_none());
            assert_eq!(
                body["messages"],
                json!([{
                    "role":"user", "content":[{"type":"text","text":format!("Inter-agent message ({author} → {recipient}):\n{text}")}]
                }])
            );
        }
    }

    #[test]
    fn rejects_unreadable_agent_payloads_without_sending_partial_text() {
        for content in [
            json!([]),
            json!([{"type":"input_text","text":"Payload:"},{"type":"encrypted_content","encrypted_content":"opaque"}]),
        ] {
            let item = serde_json::from_value(json!({
                "type":"agent_message", "author":"/root", "recipient":"/root/child", "content":content,
            })).unwrap();
            assert!(matches!(
                message_from_response_item(&item),
                Err(CodexPromptMappingError::AgentMessageRequiresPlaintext)
            ));
        }
    }

    #[test]
    fn maps_text_messages_and_function_tool() {
        let base_instructions = BaseInstructions {
            text: "你是编码助手".to_string(),
            provenance: None,
        };
        let input = vec![
            ResponseItem::Message {
                encrypted_content: None,
                status: None,
                id: None,
                role: "user".to_string(),
                content: vec![ContentItem::InputText {
                    text: "读一下 README".to_string(),
                }],
                phase: None,
                internal_chat_message_metadata_passthrough: None,
            },
            ResponseItem::FunctionCall {
                encrypted_content: None,
                status: None,
                id: None,
                name: "read_file".to_string(),
                namespace: None,
                arguments: r#"{"path":"README.md"}"#.to_string(),
                encrypted_function_args: None,
                call_id: "call_1".to_string(),
                internal_chat_message_metadata_passthrough: None,
            },
            ResponseItem::FunctionCallOutput {
                id: None,
                call_id: Some("call_1".to_string()),
                name: None,
                namespace: None,
                output: FunctionCallOutputPayload::from_text("项目说明".to_string()),
                internal_chat_message_metadata_passthrough: None,
            },
        ];
        let tools = vec![ToolSpec::Function(ResponsesApiTool {
            name: "read_file".to_string(),
            description: "读取文件".to_string(),
            strict: true,
            defer_loading: None,
            parameters: object_schema(),
            output_schema: None,
        })];

        let request = turn_request_from_codex_items(
            "claude-sonnet-4-20250514".to_string(),
            2048,
            &base_instructions,
            &input,
            &tools,
        )
        .expect("映射应该成功");

        assert_eq!(request.model, "claude-sonnet-4-20250514");
        assert_eq!(request.max_output_tokens, 2048);
        assert_eq!(request.system.as_deref(), Some("你是编码助手"));
        assert_eq!(request.messages.len(), 3);
        assert_eq!(
            request.messages[1].content,
            vec![ModelProviderContent::ToolUse {
                id: "call_1".to_string(),
                name: "read_file".to_string(),
                input: json!({ "path": "README.md" }),
            }]
        );
        assert_eq!(
            request.messages[2].content,
            vec![ModelProviderContent::ToolResult {
                tool_use_id: "call_1".to_string(),
                content: vec![ModelProviderToolResultContent::Text {
                    text: "项目说明".to_string(),
                }],
                status: ModelProviderToolResultStatus::Success,
            }]
        );
        assert_eq!(request.tools.len(), 1);
        assert_eq!(
            request.tools[0].name,
            crate::ModelProviderToolName::Plain("read_file".to_owned())
        );
        assert_eq!(request.tools[0].input_schema["type"], "object");
    }

    #[test]
    fn maps_namespaced_definitions_and_history_without_losing_identity() {
        let definition = codex_tools::ResponsesApiNamespaceTool::Function(ResponsesApiTool {
            name: "read_file".to_owned(),
            description: "读取文件".to_owned(),
            strict: true,
            defer_loading: None,
            parameters: object_schema(),
            output_schema: None,
        });
        let specs = [ToolSpec::Namespace(codex_tools::ResponsesApiNamespace {
            name: "workspace".to_owned(),
            description: "工作区工具".to_owned(),
            tools: vec![definition],
        })];
        let input = [ResponseItem::FunctionCall {
            encrypted_content: None,
            status: None,
            id: None,
            name: "read_file".to_owned(),
            namespace: Some("workspace".to_owned()),
            arguments: "{}".to_owned(),
            encrypted_function_args: None,
            call_id: "call".to_owned(),
            internal_chat_message_metadata_passthrough: None,
        }];
        let request = turn_request_from_codex_items(
            "claude-test".to_owned(),
            128,
            &BaseInstructions::default(),
            &input,
            &specs,
        )
        .unwrap();
        assert_eq!(
            request.tools[0].name.wire_name(),
            "ns_9_workspace_read_file"
        );
        assert!(request.tools[0].description.contains("工作区工具"));
        assert!(
            matches!(&request.messages[0].content[0], ModelProviderContent::ToolUse {name, ..} if name == "ns_9_workspace_read_file")
        );
        let mut colliding = specs.to_vec();
        colliding.push(ToolSpec::Function(ResponsesApiTool {
            name: "ns_9_workspace_read_file".to_owned(),
            description: String::new(),
            strict: true,
            defer_loading: None,
            parameters: object_schema(),
            output_schema: None,
        }));
        assert!(matches!(
            turn_request_from_codex_items(
                "claude-test".to_owned(),
                128,
                &BaseInstructions::default(),
                &[],
                &colliding
            ),
            Err(CodexPromptMappingError::DuplicateToolName { .. })
        ));
    }

    #[test]
    fn maps_freeform_tool_definition_and_history() {
        let input = vec![
            ResponseItem::CustomToolCall {
                encrypted_content: None,
                id: None,
                status: None,
                call_id: "call_patch".to_string(),
                name: "apply_patch".to_string(),
                namespace: None,
                input: "*** Begin Patch\n*** End Patch".to_string(),
                internal_chat_message_metadata_passthrough: None,
            },
            ResponseItem::CustomToolCallOutput {
                id: None,
                call_id: "call_patch".to_string(),
                name: Some("apply_patch".to_string()),
                output: FunctionCallOutputPayload::from_text("Done!".to_string()),
                internal_chat_message_metadata_passthrough: None,
            },
        ];
        let tools = vec![ToolSpec::Freeform(FreeformTool {
            name: "apply_patch".to_string(),
            description: "应用补丁".to_string(),
            defer_loading: None,
            format: FreeformToolFormat {
                r#type: "grammar".to_string(),
                syntax: "lark".to_string(),
                definition: "start: patch".to_string(),
            },
        })];

        let request = turn_request_from_codex_items(
            "claude-sonnet-4-20250514".to_string(),
            2048,
            &BaseInstructions::default(),
            &input,
            &tools,
        )
        .expect("freeform 工具定义和历史应该映射成功");

        assert_eq!(
            request.tools,
            vec![ModelProviderTool {
                name: crate::ModelProviderToolName::Plain("apply_patch".to_string()),
                description: "应用补丁".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "input": {
                            "type": "string",
                            "description": "完整的 freeform 输入文本。格式类型：grammar；语法：lark；语法定义：\nstart: patch",
                        }
                    },
                    "required": ["input"],
                    "additionalProperties": false,
                }),
                kind: ModelProviderToolKind::Freeform,
            }]
        );
        assert_eq!(
            request.messages,
            vec![
                ModelProviderMessage {
                    role: ModelProviderRole::Assistant,
                    content: vec![ModelProviderContent::ToolUse {
                        id: "call_patch".to_string(),
                        name: "apply_patch".to_string(),
                        input: json!({
                            "input": "*** Begin Patch\n*** End Patch",
                        }),
                    }],
                },
                ModelProviderMessage {
                    role: ModelProviderRole::User,
                    content: vec![ModelProviderContent::ToolResult {
                        tool_use_id: "call_patch".to_string(),
                        content: vec![ModelProviderToolResultContent::Text {
                            text: "Done!".to_string(),
                        }],
                        status: ModelProviderToolResultStatus::Success,
                    }],
                },
            ]
        );
    }

    #[test]
    fn merges_system_and_developer_messages_into_system_prompt() {
        let input = vec![
            ResponseItem::Message {
                encrypted_content: None,
                status: None,
                id: None,
                role: "system".to_string(),
                content: vec![ContentItem::InputText {
                    text: "系统历史指令".to_string(),
                }],
                phase: None,
                internal_chat_message_metadata_passthrough: None,
            },
            ResponseItem::Message {
                encrypted_content: None,
                status: None,
                id: None,
                role: "developer".to_string(),
                content: vec![
                    ContentItem::InputText {
                        text: "开发者指令一".to_string(),
                    },
                    ContentItem::InputText {
                        text: "开发者指令二".to_string(),
                    },
                ],
                phase: None,
                internal_chat_message_metadata_passthrough: None,
            },
            ResponseItem::Message {
                encrypted_content: None,
                status: None,
                id: None,
                role: "user".to_string(),
                content: vec![ContentItem::InputText {
                    text: "用户消息".to_string(),
                }],
                phase: None,
                internal_chat_message_metadata_passthrough: None,
            },
        ];

        let request = turn_request_from_codex_items(
            "claude-sonnet-4-20250514".to_string(),
            2048,
            &BaseInstructions {
                text: "基础指令".to_string(),
                provenance: None,
            },
            &input,
            &[],
        )
        .expect("指令消息应该映射成功");

        assert_eq!(
            request.system.as_deref(),
            Some("基础指令\n\n系统历史指令\n\n开发者指令一\n开发者指令二")
        );
        assert_eq!(
            request.messages,
            vec![ModelProviderMessage {
                role: ModelProviderRole::User,
                content: vec![ModelProviderContent::Text {
                    text: "用户消息".to_string(),
                }],
            }]
        );
    }

    #[test]
    fn rejects_unknown_message_role() {
        let input = vec![ResponseItem::Message {
            encrypted_content: None,
            status: None,
            id: None,
            role: "tool".to_string(),
            content: vec![ContentItem::InputText {
                text: "未知角色".to_string(),
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        }];

        let error = turn_request_from_codex_items(
            "claude-sonnet-4-20250514".to_string(),
            2048,
            &BaseInstructions::default(),
            &input,
            &[],
        )
        .expect_err("未知角色必须显式失败");

        assert!(matches!(
            error,
            CodexPromptMappingError::UnsupportedMessageRole { role } if role == "tool"
        ));
    }

    #[test]
    fn omits_empty_instruction_messages() {
        let input = vec![ResponseItem::Message {
            encrypted_content: None,
            status: None,
            id: None,
            role: "developer".to_string(),
            content: vec![ContentItem::InputText {
                text: "  \n".to_string(),
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        }];

        let request = turn_request_from_codex_items(
            "claude-sonnet-4-20250514".to_string(),
            2048,
            &BaseInstructions {
                text: String::new(),
                provenance: None,
            },
            &input,
            &[],
        )
        .expect("空指令应该被忽略");

        assert_eq!(request.system, None);
        assert!(request.messages.is_empty());
    }

    #[test]
    fn maps_reasoning_and_coalesces_adjacent_assistant_content() {
        let opaque_data = crate::reasoning_opaque::encode_opaque_reasoning_data(
            &OpaqueReasoningData::AnthropicThinkingSignature {
                signature: "signature_1".to_string(),
            },
        )
        .expect("不透明数据应该可编码");
        let input = vec![
            ResponseItem::Reasoning {
                id: Some(ResponseItemId::from_server("reasoning_1".to_string())),
                summary: vec![ReasoningItemReasoningSummary::SummaryText {
                    text: "先分析".to_string(),
                }],
                content: None,
                encrypted_content: Some(opaque_data),
                internal_chat_message_metadata_passthrough: None,
            },
            ResponseItem::Message {
                encrypted_content: None,
                status: None,
                id: Some(ResponseItemId::from_server("message_1".to_string())),
                role: "assistant".to_string(),
                content: vec![ContentItem::OutputText {
                    text: "准备读取文件".to_string(),
                    annotations: None,
                    logprobs: None,
                }],
                phase: None,
                internal_chat_message_metadata_passthrough: None,
            },
            ResponseItem::FunctionCall {
                encrypted_content: None,
                status: None,
                id: None,
                name: "read_file".to_string(),
                namespace: None,
                arguments: r#"{"path":"README.md"}"#.to_string(),
                encrypted_function_args: None,
                call_id: "call_1".to_string(),
                internal_chat_message_metadata_passthrough: None,
            },
        ];

        let request = turn_request_from_codex_items(
            "claude-sonnet-4-20250514".to_string(),
            2048,
            &BaseInstructions::default(),
            &input,
            &[],
        )
        .expect("reasoning 历史应该映射成功");

        assert_eq!(request.messages.len(), 1);
        assert_eq!(request.messages[0].role, ModelProviderRole::Assistant);
        assert_eq!(
            request.messages[0].content,
            vec![
                ModelProviderContent::Reasoning {
                    text: "先分析".to_string(),
                    opaque_data: "signature_1".to_string(),
                },
                ModelProviderContent::Text {
                    text: "准备读取文件".to_string(),
                },
                ModelProviderContent::ToolUse {
                    id: "call_1".to_string(),
                    name: "read_file".to_string(),
                    input: json!({ "path": "README.md" }),
                },
            ]
        );
    }

    #[test]
    fn maps_redacted_reasoning_without_constructing_visible_text() {
        let opaque_data = crate::reasoning_opaque::encode_opaque_reasoning_data(
            &OpaqueReasoningData::AnthropicRedactedThinking {
                data: "redacted_1".to_string(),
            },
        )
        .expect("不透明数据应该可编码");
        let input = vec![ResponseItem::Reasoning {
            id: Some(ResponseItemId::from_server("reasoning_1".to_string())),
            summary: Vec::new(),
            content: None,
            encrypted_content: Some(opaque_data),
            internal_chat_message_metadata_passthrough: None,
        }];

        let request = turn_request_from_codex_items(
            "claude-sonnet-4-20250514".to_string(),
            2048,
            &BaseInstructions::default(),
            &input,
            &[],
        )
        .expect("redacted reasoning 历史应该映射成功");

        assert_eq!(
            request.messages[0].content,
            vec![ModelProviderContent::RedactedReasoning {
                opaque_data: "redacted_1".to_string(),
            }]
        );
    }

    #[test]
    fn rejects_anthropic_reasoning_stored_as_raw_content() {
        let opaque_data = crate::reasoning_opaque::encode_opaque_reasoning_data(
            &OpaqueReasoningData::AnthropicThinkingSignature {
                signature: "signature_1".to_string(),
            },
        )
        .expect("不透明数据应该可编码");
        let input = vec![ResponseItem::Reasoning {
            id: Some(ResponseItemId::from_server("reasoning_1".to_string())),
            summary: Vec::new(),
            content: Some(vec![
                codex_protocol::models::ReasoningItemContent::ReasoningText {
                    text: "不能当作原始推理".to_string(),
                },
            ]),
            encrypted_content: Some(opaque_data),
            internal_chat_message_metadata_passthrough: None,
        }];

        let error = turn_request_from_codex_items(
            "claude-sonnet-4-20250514".to_string(),
            2048,
            &BaseInstructions::default(),
            &input,
            &[],
        )
        .expect_err("Anthropic thinking 不能从 raw content 恢复");

        assert!(matches!(
            error,
            CodexPromptMappingError::AnthropicReasoningContainsRawContent
        ));
    }

    #[test]
    fn rejects_redacted_reasoning_with_visible_summary() {
        let opaque_data = crate::reasoning_opaque::encode_opaque_reasoning_data(
            &OpaqueReasoningData::AnthropicRedactedThinking {
                data: "redacted_1".to_string(),
            },
        )
        .expect("不透明数据应该可编码");
        let input = vec![ResponseItem::Reasoning {
            id: Some(ResponseItemId::from_server("reasoning_1".to_string())),
            summary: vec![ReasoningItemReasoningSummary::SummaryText {
                text: "不应出现".to_string(),
            }],
            content: None,
            encrypted_content: Some(opaque_data),
            internal_chat_message_metadata_passthrough: None,
        }];

        let error = turn_request_from_codex_items(
            "claude-sonnet-4-20250514".to_string(),
            2048,
            &BaseInstructions::default(),
            &input,
            &[],
        )
        .expect_err("redacted thinking 不能携带可见摘要");

        assert!(matches!(
            error,
            CodexPromptMappingError::AnthropicRedactedReasoningContainsSummary
        ));
    }

    #[test]
    fn rejects_reasoning_without_anthropic_opaque_data() {
        let input = vec![ResponseItem::Reasoning {
            id: Some(ResponseItemId::from_server("reasoning_1".to_string())),
            summary: vec![ReasoningItemReasoningSummary::SummaryText {
                text: "不能猜测来源".to_string(),
            }],
            content: None,
            encrypted_content: None,
            internal_chat_message_metadata_passthrough: None,
        }];

        let error = turn_request_from_codex_items(
            "claude-sonnet-4-20250514".to_string(),
            2048,
            &BaseInstructions::default(),
            &input,
            &[],
        )
        .expect_err("缺少不透明数据时必须显式失败");

        assert!(matches!(
            error,
            CodexPromptMappingError::MissingReasoningOpaqueData
        ));
    }

    #[test]
    fn rejects_unsupported_tool_specs_explicitly() {
        let error = turn_request_from_codex_items(
            "claude-sonnet-4-20250514".to_string(),
            2048,
            &BaseInstructions::default(),
            &[],
            &[ToolSpec::WebSearch {
                external_web_access: None,
                indexed_web_access: None,
                filters: None,
                user_location: None,
                search_context_size: None,
                search_content_types: None,
            }],
        )
        .expect_err("web_search 不能被隐式降级");

        assert!(matches!(
            error,
            CodexPromptMappingError::UnsupportedToolSpec { kind: "web_search" }
        ));
    }

    #[test]
    fn rejects_non_text_tool_result_content_explicitly() {
        let input = vec![ResponseItem::FunctionCallOutput {
            id: None,
            call_id: Some("call_1".to_string()),
            name: None,
            namespace: None,
            output: FunctionCallOutputPayload::from_content_items(vec![
                FunctionCallOutputContentItem::InputImage {
                    image: codex_protocol::models::ImageReference::Inline {
                        image_url: "data:image/png;base64,xxx".to_string(),
                    },
                    detail: None,
                },
            ]),
            internal_chat_message_metadata_passthrough: None,
        }];

        let error = turn_request_from_codex_items(
            "claude-sonnet-4-20250514".to_string(),
            2048,
            &BaseInstructions::default(),
            &input,
            &[],
        )
        .expect_err("图片工具结果不能被转成文本");

        assert!(matches!(
            error,
            CodexPromptMappingError::UnsupportedToolResultContent {
                kind: "input_image"
            }
        ));
    }

    fn object_schema() -> JsonSchema {
        JsonSchema {
            schema_type: Some(JsonSchemaType::Single(JsonSchemaPrimitiveType::Object)),
            additional_properties: Some(AdditionalProperties::Boolean(false)),
            ..Default::default()
        }
    }
}
