use crate::CodexModelProviderStartError;
use crate::ModelWireProtocol;
use crate::anthropic_messages::AnthropicUsagePolicy;
use crate::connection_settings::DEEPSEEK_API_KEY;
use crate::protocol::MessagesEffort;
use crate::protocol::MessagesReasoning;
use crate::stream_codex_model_provider_turn;
use codex_api::ApiError;
use codex_api::Provider as ApiProvider;
use codex_api::ResponseStream;
use codex_protocol::error::CodexErr;
use codex_protocol::error::Result;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ReasoningEffort;
use codex_tools::ToolSpec;
use futures::StreamExt;
use tokio::sync::mpsc;

// 外部 wire protocol 要求每次请求显式传入输出上限。
// 当前 Codex 配置尚未提供 provider 级输出上限，因此由自有适配层明确给出运行时策略值。
const MODEL_PROVIDER_MAX_OUTPUT_TOKENS: u32 = 4096;

pub struct RuntimeModelSelection<'a> {
    pub model: &'a str,
    pub provider_env_key: Option<&'a str>,
    pub reasoning_effort: Option<&'a ReasoningEffort>,
}

impl RuntimeModelSelection<'_> {
    fn messages_usage_policy(&self) -> AnthropicUsagePolicy {
        match self.provider_env_key {
            Some(DEEPSEEK_API_KEY) => AnthropicUsagePolicy::FinalMessageDelta,
            _ => AnthropicUsagePolicy::MergeSnapshots,
        }
    }

    fn messages_reasoning(&self) -> Result<Option<MessagesReasoning>> {
        let (Some(DEEPSEEK_API_KEY), Some(effort)) = (self.provider_env_key, self.reasoning_effort)
        else {
            return Ok(None);
        };
        // DeepSeek Messages 使用正式档位；按服务文档映射已有的标准档位别名。
        let reasoning = match effort.as_str() {
            "none" => MessagesReasoning::Disabled,
            "minimal" | "low" => MessagesReasoning::Adaptive(MessagesEffort::Low),
            "medium" | "high" | "xhigh" => MessagesReasoning::Adaptive(MessagesEffort::High),
            "max" | "ultra" => MessagesReasoning::Adaptive(MessagesEffort::Max),
            _ => {
                return Err(CodexErr::InvalidRequest(
                    "DeepSeek Messages 不支持此推理强度".into(),
                ));
            }
        };
        Ok(Some(reasoning))
    }
}

pub async fn stream_model_provider_turn(
    protocol: ModelWireProtocol,
    api_provider: ApiProvider,
    selection: RuntimeModelSelection<'_>,
    base_instructions: &BaseInstructions,
    input: &[ResponseItem],
    tools: &[ToolSpec],
) -> Result<ResponseStream> {
    let mut provider_stream = stream_codex_model_provider_turn(
        protocol,
        &api_provider,
        crate::codex_turn::ModelProviderGeneration {
            model: selection.model.to_owned(),
            max_output_tokens: MODEL_PROVIDER_MAX_OUTPUT_TOKENS,
            reasoning: selection.messages_reasoning()?,
            usage_policy: selection.messages_usage_policy(),
        },
        base_instructions,
        input,
        tools,
    )
    .await
    .map_err(map_start_error)?;

    let (tx_event, rx_event) = mpsc::channel(1600);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = tx_event.closed() => break,
                next_event = provider_stream.next() => {
                    let Some(event) = next_event else {
                        break;
                    };
                    let event = event.map_err(|error| ApiError::Stream(error.to_string()));
                    if tx_event.send(event).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    Ok(ResponseStream {
        routing_affinity: None,
        rx_event,
        upstream_request_id: None,
        interrupt: None,
    })
}

fn map_start_error(error: CodexModelProviderStartError) -> CodexErr {
    match error {
        CodexModelProviderStartError::Configuration(_)
        | CodexModelProviderStartError::Prompt(_) => CodexErr::InvalidRequest(error.to_string()),
        CodexModelProviderStartError::Client(_) => CodexErr::Stream(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_configured_deepseek_messages_effort() {
        for (configured, request) in [
            (ReasoningEffort::None, MessagesReasoning::Disabled),
            (
                ReasoningEffort::Low,
                MessagesReasoning::Adaptive(MessagesEffort::Low),
            ),
            (
                ReasoningEffort::Medium,
                MessagesReasoning::Adaptive(MessagesEffort::High),
            ),
            (
                ReasoningEffort::Ultra,
                MessagesReasoning::Adaptive(MessagesEffort::Max),
            ),
        ] {
            let selection = RuntimeModelSelection {
                model: "deepseek-v4-pro",
                provider_env_key: Some(DEEPSEEK_API_KEY),
                reasoning_effort: Some(&configured),
            };
            assert_eq!(selection.messages_reasoning().unwrap(), Some(request));
        }
    }

    #[test]
    fn does_not_send_codex_effort_to_unverified_messages_connection() {
        let selection = RuntimeModelSelection {
            model: "claude-example",
            provider_env_key: Some("CUSTOM_API_KEY"),
            reasoning_effort: Some(&ReasoningEffort::High),
        };
        assert_eq!(selection.messages_reasoning().unwrap(), None);
        assert_eq!(
            selection.messages_usage_policy(),
            AnthropicUsagePolicy::MergeSnapshots
        );
    }

    #[test]
    fn deepseek_keeps_final_usage_policy_without_a_selected_effort() {
        let selection = RuntimeModelSelection {
            model: "deepseek-flash",
            provider_env_key: Some(DEEPSEEK_API_KEY),
            reasoning_effort: None,
        };
        assert_eq!(
            selection.messages_usage_policy(),
            AnthropicUsagePolicy::FinalMessageDelta
        );
    }
}
