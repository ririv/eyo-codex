use codex_api::Provider as CodexApiProvider;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ResponseItem;
use codex_tools::ToolSpec;
use thiserror::Error;

use crate::AnthropicMessagesProvider;
use crate::CodexPromptMappingError;
use crate::CodexResponseEventStream;
use crate::ModelProviderClientError;
use crate::ModelProviderConfigError;
use crate::ModelWireProtocol;
use crate::anthropic_messages::AnthropicUsagePolicy;
use crate::anthropic_messages_config_from_endpoint;
use crate::endpoint_from_codex_api_provider;
use crate::protocol::MessagesReasoning;
use crate::turn_request_from_codex_items;

#[derive(Debug, Error)]
pub enum CodexModelProviderStartError {
    #[error("模型服务商配置无效：{0}")]
    Configuration(#[from] ModelProviderConfigError),
    #[error("Codex 请求无法映射到模型服务商请求：{0}")]
    Prompt(#[from] CodexPromptMappingError),
    #[error("模型服务商流启动失败：{0}")]
    Client(#[from] ModelProviderClientError),
}

pub(crate) struct ModelProviderGeneration {
    pub model: String,
    pub max_output_tokens: u32,
    pub reasoning: Option<MessagesReasoning>,
    pub usage_policy: AnthropicUsagePolicy,
}

pub(crate) async fn stream_codex_model_provider_turn(
    protocol: ModelWireProtocol,
    api_provider: &CodexApiProvider,
    generation: ModelProviderGeneration,
    base_instructions: &BaseInstructions,
    input: &[ResponseItem],
    tools: &[ToolSpec],
) -> Result<CodexResponseEventStream, CodexModelProviderStartError> {
    let endpoint = endpoint_from_codex_api_provider(api_provider)?;
    let mut request = turn_request_from_codex_items(
        generation.model,
        generation.max_output_tokens,
        base_instructions,
        input,
        tools,
    )?;
    request.reasoning = generation.reasoning;

    match protocol {
        ModelWireProtocol::AnthropicMessages => {
            let config = anthropic_messages_config_from_endpoint(endpoint)?
                .with_usage_policy(generation.usage_policy);
            AnthropicMessagesProvider::new(config)
                .stream_codex_turn(request)
                .await
                .map_err(Into::into)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use codex_api::ResponseEvent;
    use codex_api::RetryConfig;
    use codex_protocol::models::ContentItem;
    use futures::StreamExt;
    use http::HeaderMap;
    use http::HeaderValue;
    use serde_json::json;
    use wiremock::Mock;
    use wiremock::MockServer;
    use wiremock::ResponseTemplate;
    use wiremock::matchers::body_json;
    use wiremock::matchers::header;
    use wiremock::matchers::method;
    use wiremock::matchers::path;

    use super::*;
    use crate::client::ANTHROPIC_API_KEY_HEADER;

    #[tokio::test]
    async fn sends_deepseek_effort_and_uses_final_usage_from_codex_provider() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/anthropic/v1/messages"))
            .and(header("x-api-key", "test-key"))
            .and(body_json(json!({
                "model": "deepseek-v4-pro",
                "max_tokens": 256,
                "messages": [{
                    "role": "user",
                    "content": [{"type": "text", "text": "用户消息"}]
                }],
                "system": "基础指令\n\n开发者指令",
                "thinking": {"type": "adaptive"},
                "output_config": {"effort": "high"},
                "stream": true
            })))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_1","model":"deepseek-v4-pro","role":"assistant","content":[],"usage":{"input_tokens":30,"cache_read_input_tokens":8,"cache_creation_input_tokens":11,"output_tokens":0}}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":18,"cache_read_input_tokens":8,"cache_creation_input_tokens":3,"output_tokens":7,"output_tokens_details":{"thinking_tokens":2}}}

event: message_delta
data: {"type":"message_delta","delta":{},"usage":{"input_tokens":12,"cache_read_input_tokens":4,"output_tokens":7,"output_tokens_details":{"thinking_tokens":3}}}

event: message_stop
data: {"type":"message_stop"}

"#,
                "text/event-stream",
            ))
            .mount(&server)
            .await;

        let mut headers = HeaderMap::new();
        headers.insert(
            ANTHROPIC_API_KEY_HEADER,
            HeaderValue::from_static("test-key"),
        );
        let api_provider = CodexApiProvider {
            name: "DeepSeek".to_string(),
            base_url: format!("{}/anthropic", server.uri()),
            query_params: None,
            headers,
            retry: RetryConfig {
                max_attempts: 1,
                base_delay: Duration::from_millis(1),
                retry_429: false,
                retry_5xx: false,
                retry_transport: false,
            },
            stream_idle_timeout: Duration::from_secs(30),
        };

        let input = vec![
            ResponseItem::Message {
                encrypted_content: None,
                status: None,
                id: None,
                role: "developer".to_string(),
                content: vec![ContentItem::InputText {
                    text: "开发者指令".to_string(),
                }],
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
        let mut stream = stream_codex_model_provider_turn(
            ModelWireProtocol::AnthropicMessages,
            &api_provider,
            ModelProviderGeneration {
                model: "deepseek-v4-pro".to_string(),
                max_output_tokens: 256,
                reasoning: Some(MessagesReasoning::Adaptive(
                    crate::protocol::MessagesEffort::High,
                )),
                usage_policy: AnthropicUsagePolicy::FinalMessageDelta,
            },
            &BaseInstructions {
                text: "基础指令".to_string(),
                provenance: None,
            },
            &input,
            &[],
        )
        .await
        .expect("模型服务商流应该成功启动");

        assert!(matches!(
            stream.next().await,
            Some(Ok(ResponseEvent::ServerModel(model))) if model == "deepseek-v4-pro"
        ));
        assert!(matches!(
            stream.next().await,
            Some(Ok(ResponseEvent::Completed { token_usage: Some(usage), .. }))
                if usage.input_tokens == 16 && usage.cached_input_tokens == 4
                    && usage.cache_write_input_tokens == 0 && usage.output_tokens == 7
                    && usage.reasoning_output_tokens == 3 && usage.total_tokens == 23
        ));
    }
}
