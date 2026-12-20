use codex_client::HttpTransport;
use codex_client::ReqwestTransport;

use crate::CodexResponseEventStream;
use crate::CodexToolKinds;
use crate::ModelProviderClientError;
use crate::ModelProviderEventStream;
use crate::ModelProviderTurnRequest;
use crate::client::AnthropicMessagesClient;
use crate::client::AnthropicMessagesClientConfig;
use crate::codex_response_event_stream_from_provider_stream;

#[derive(Debug, Clone)]
pub struct AnthropicMessagesProvider<T = ReqwestTransport> {
    client: AnthropicMessagesClient<T>,
}

impl AnthropicMessagesProvider<ReqwestTransport> {
    pub fn new(config: AnthropicMessagesClientConfig) -> Self {
        Self::with_client(AnthropicMessagesClient::new(config))
    }
}

impl<T> AnthropicMessagesProvider<T> {
    pub fn with_client(client: AnthropicMessagesClient<T>) -> Self {
        Self { client }
    }

    pub fn client(&self) -> &AnthropicMessagesClient<T> {
        &self.client
    }
}

impl<T: HttpTransport> AnthropicMessagesProvider<T> {
    pub async fn stream_turn(
        &self,
        request: ModelProviderTurnRequest,
    ) -> Result<ModelProviderEventStream, ModelProviderClientError> {
        self.client.stream_messages(request.into()).await
    }

    pub async fn stream_codex_turn(
        &self,
        request: ModelProviderTurnRequest,
    ) -> Result<CodexResponseEventStream, ModelProviderClientError> {
        let tool_kinds = CodexToolKinds::from_tools(&request.tools);
        let stream = self.stream_turn(request).await?;
        Ok(codex_response_event_stream_from_provider_stream(
            stream, tool_kinds,
        ))
    }
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use wiremock::Mock;
    use wiremock::MockServer;
    use wiremock::ResponseTemplate;
    use wiremock::matchers::body_json;
    use wiremock::matchers::header;
    use wiremock::matchers::method;
    use wiremock::matchers::path;

    use super::*;
    use crate::ModelProviderContent;
    use crate::ModelProviderMessage;
    use crate::ModelProviderRole;
    use crate::ModelWireStreamEvent;

    #[tokio::test]
    async fn streams_turn_request_through_anthropic_messages_client() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(header("x-api-key", "test-key"))
            .and(body_json(json!({
                "model": "claude-sonnet-4-20250514",
                "max_tokens": 256,
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            {
                                "type": "text",
                                "text": "你好"
                            }
                        ]
                    }
                ],
                "stream": true
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                "event: message_start\n\
                 data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-sonnet-4-20250514\",\"role\":\"assistant\",\"content\":[],\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
            ))
            .mount(&server)
            .await;

        let config = AnthropicMessagesClientConfig::from_api_key(server.uri(), "test-key")
            .expect("api key is valid");
        let provider = AnthropicMessagesProvider::new(config);
        let request = ModelProviderTurnRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            reasoning: None,
            max_output_tokens: 256,
            system: None,
            messages: vec![ModelProviderMessage {
                role: ModelProviderRole::User,
                content: vec![ModelProviderContent::Text {
                    text: "你好".to_string(),
                }],
            }],
            tools: Vec::new(),
        };

        let mut stream = provider.stream_turn(request).await.expect("stream starts");
        let event = stream
            .next()
            .await
            .expect("event exists")
            .expect("event succeeds");

        assert_eq!(
            event,
            ModelWireStreamEvent::MessageStarted {
                id: "msg_1".to_string(),
                model: "claude-sonnet-4-20250514".to_string(),
            }
        );
    }
}
