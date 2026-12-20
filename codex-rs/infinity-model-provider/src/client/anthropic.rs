use codex_client::HttpTransport;
use codex_client::Request;
use codex_client::RequestBody;
use codex_client::RequestCompression;
use codex_client::ReqwestTransport;
use codex_client::StreamResponse;
use codex_client::TransportError;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use http::HeaderMap;
use http::HeaderValue;
use http::Method;

use crate::ModelWireRequest;
use crate::ModelWireStreamEvent;
use crate::anthropic_messages::AnthropicMessagesStreamAdapter;
use crate::anthropic_messages::AnthropicUsagePolicy;
use crate::anthropic_messages::anthropic_messages_request_from_model_wire;
use crate::client::ModelProviderClientError;
use crate::client::ModelProviderEventStream;

const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";
pub(crate) const ANTHROPIC_API_KEY_HEADER: &str = "x-api-key";
pub(crate) const ANTHROPIC_VERSION_HEADER: &str = "anthropic-version";

#[derive(Debug, Clone)]
pub struct AnthropicMessagesClientConfig {
    pub base_url: String,
    pub headers: HeaderMap,
    usage_policy: AnthropicUsagePolicy,
}

impl AnthropicMessagesClientConfig {
    pub fn new(base_url: impl Into<String>, headers: HeaderMap) -> Self {
        Self {
            base_url: base_url.into(),
            headers,
            usage_policy: AnthropicUsagePolicy::MergeSnapshots,
        }
    }

    pub(crate) fn with_usage_policy(mut self, usage_policy: AnthropicUsagePolicy) -> Self {
        self.usage_policy = usage_policy;
        self
    }

    pub fn from_api_key(
        base_url: impl Into<String>,
        api_key: impl AsRef<str>,
    ) -> Result<Self, ModelProviderClientError> {
        let mut headers = HeaderMap::new();
        headers.insert(
            ANTHROPIC_API_KEY_HEADER,
            HeaderValue::from_str(api_key.as_ref())
                .map_err(|error| ModelProviderClientError::BuildRequest(error.to_string()))?,
        );
        Ok(Self::new(base_url, headers))
    }

    pub fn try_with_anthropic_version(
        mut self,
        anthropic_version: impl AsRef<str>,
    ) -> Result<Self, ModelProviderClientError> {
        self.headers.insert(
            ANTHROPIC_VERSION_HEADER,
            HeaderValue::from_str(anthropic_version.as_ref())
                .map_err(|error| ModelProviderClientError::BuildRequest(error.to_string()))?,
        );
        Ok(self)
    }
}

#[derive(Debug, Clone)]
pub struct AnthropicMessagesClient<T = ReqwestTransport> {
    transport: T,
    config: AnthropicMessagesClientConfig,
}

impl AnthropicMessagesClient<ReqwestTransport> {
    pub fn new(config: AnthropicMessagesClientConfig) -> Self {
        Self::with_transport(ReqwestTransport::new(reqwest::Client::new()), config)
    }
}

impl<T> AnthropicMessagesClient<T> {
    pub fn with_transport(transport: T, config: AnthropicMessagesClientConfig) -> Self {
        Self { transport, config }
    }
}

impl<T: HttpTransport> AnthropicMessagesClient<T> {
    pub async fn stream_messages(
        &self,
        request: ModelWireRequest,
    ) -> Result<ModelProviderEventStream, ModelProviderClientError> {
        let response = self.send_messages_request(request).await?;
        let stream = response
            .bytes
            .map(|chunk| chunk.map_err(|error| error.to_string()))
            .eventsource();
        let state = AnthropicStreamState {
            stream: Box::pin(stream),
            adapter: AnthropicMessagesStreamAdapter::with_usage_policy(self.config.usage_policy),
            pending_events: Vec::new(),
        };

        Ok(Box::pin(futures::stream::unfold(
            state,
            |mut state| async move {
                loop {
                    if let Some(event) = state.pending_events.pop() {
                        return Some((Ok(event), state));
                    }

                    let event = match state.stream.next().await {
                        Some(Ok(event)) => event,
                        Some(Err(error)) => {
                            return Some((
                                Err(ModelProviderClientError::Sse(error.to_string())),
                                state,
                            ));
                        }
                        None => return None,
                    };

                    match state
                        .adapter
                        .accept_sse_event(Some(event.event.as_str()), event.data.as_str())
                    {
                        Ok(events) => {
                            state.pending_events = events.into_iter().rev().collect();
                        }
                        Err(error) => {
                            return Some((Err(ModelProviderClientError::Adapter(error)), state));
                        }
                    }
                }
            },
        )))
    }

    async fn send_messages_request(
        &self,
        mut request: ModelWireRequest,
    ) -> Result<StreamResponse, ModelProviderClientError> {
        request.stream = true;
        let request = anthropic_messages_request_from_model_wire(request);
        let url = self.messages_url()?;
        let body = serde_json::to_value(&request)
            .map_err(|error| ModelProviderClientError::BuildRequest(error.to_string()))?;
        let request = Request {
            method: Method::POST,
            url,
            headers: self.request_headers()?,
            body: Some(RequestBody::Json(body)),
            compression: RequestCompression::None,
            timeout: None,
            response_body_limit_bytes: None,
        };

        self.transport
            .stream(request)
            .await
            .map_err(Self::map_transport_error)
    }

    fn messages_url(&self) -> Result<String, ModelProviderClientError> {
        let base = self.config.base_url.trim_end_matches('/');
        let url = format!("{base}/v1/messages");
        reqwest::Url::parse(&url)
            .map_err(|error| ModelProviderClientError::InvalidUrl(error.to_string()))?;
        Ok(url)
    }

    fn request_headers(&self) -> Result<HeaderMap, ModelProviderClientError> {
        let mut headers = self.config.headers.clone();
        if !headers.contains_key(ANTHROPIC_VERSION_HEADER) {
            headers.insert(
                ANTHROPIC_VERSION_HEADER,
                HeaderValue::from_static(DEFAULT_ANTHROPIC_VERSION),
            );
        }
        headers.insert(
            http::header::ACCEPT,
            HeaderValue::from_static("text/event-stream"),
        );
        headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        Ok(headers)
    }

    fn map_transport_error(error: TransportError) -> ModelProviderClientError {
        match error {
            TransportError::Http { status, body, .. } => ModelProviderClientError::HttpStatus {
                status,
                body: body.unwrap_or_default(),
            },
            other => ModelProviderClientError::Transport(other),
        }
    }
}

struct AnthropicStreamState {
    stream: futures::stream::BoxStream<
        'static,
        Result<eventsource_stream::Event, eventsource_stream::EventStreamError<String>>,
    >,
    adapter: AnthropicMessagesStreamAdapter,
    pending_events: Vec<ModelWireStreamEvent>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModelWireContent;
    use crate::ModelWireMessage;
    use crate::ModelWireRole;
    use crate::ModelWireTool;
    use crate::ModelWireUsage;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use wiremock::Mock;
    use wiremock::MockServer;
    use wiremock::ResponseTemplate;
    use wiremock::matchers::body_json;
    use wiremock::matchers::header;
    use wiremock::matchers::method;
    use wiremock::matchers::path;

    #[test]
    fn request_headers_use_official_default_anthropic_version() {
        let config =
            AnthropicMessagesClientConfig::from_api_key("https://api.example.com", "test-key")
                .expect("api key header is valid");
        let client = AnthropicMessagesClient::new(config);
        let headers = client.request_headers().expect("headers build");

        assert_eq!(
            headers
                .get(ANTHROPIC_API_KEY_HEADER)
                .expect("api key exists")
                .to_str()
                .expect("api key is visible"),
            "test-key"
        );
        assert_eq!(
            headers
                .get(ANTHROPIC_VERSION_HEADER)
                .expect("version exists")
                .to_str()
                .expect("version is visible"),
            "2023-06-01"
        );
    }

    #[test]
    fn request_headers_allow_explicit_anthropic_version_override() {
        let config =
            AnthropicMessagesClientConfig::from_api_key("https://api.example.com", "test-key")
                .expect("api key header is valid")
                .try_with_anthropic_version("2099-01-01")
                .expect("version header is valid");
        let client = AnthropicMessagesClient::new(config);
        let headers = client.request_headers().expect("headers build");

        assert_eq!(
            headers
                .get(ANTHROPIC_VERSION_HEADER)
                .expect("version exists")
                .to_str()
                .expect("version is visible"),
            "2099-01-01"
        );
    }

    #[test]
    fn messages_url_trims_base_url_trailing_slash() {
        let client = AnthropicMessagesClient::new(
            AnthropicMessagesClientConfig::from_api_key("https://api.example.com/", "test-key")
                .expect("api key header is valid"),
        );

        assert_eq!(
            client.messages_url().expect("url parses").as_str(),
            "https://api.example.com/v1/messages"
        );
    }

    #[tokio::test]
    async fn stream_messages_sends_anthropic_messages_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(header("x-api-key", "test-key"))
            .and(header("anthropic-version", "2023-06-01"))
            .and(header("accept", "text/event-stream"))
            .and(header("content-type", "application/json"))
            .and(body_json(json!({
                "model": "claude-example",
                "max_tokens": 128,
                "system": "你是一个代码助手。",
                "messages": [{
                    "role": "user",
                    "content": [{
                        "type": "text",
                        "text": "你好"
                    }]
                }],
                "tools": [{
                    "name": "read_file",
                    "description": "读取文件",
                    "input_schema": { "type": "object" }
                }],
                "stream": true
            })))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"event: message_stop
data: {"type":"message_stop"}

"#,
                "text/event-stream",
            ))
            .expect(1)
            .mount(&server)
            .await;

        let client = AnthropicMessagesClient::new(
            AnthropicMessagesClientConfig::from_api_key(server.uri(), "test-key")
                .expect("api key header is valid"),
        );
        let mut stream = client
            .stream_messages(test_request())
            .await
            .expect("stream starts");

        assert_eq!(
            stream.next().await.expect("event").expect("event succeeds"),
            ModelWireStreamEvent::MessageCompleted {
                stop_reason: None,
                usage: None,
            }
        );
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn stream_messages_translates_sse_events() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_1","model":"claude-example","role":"assistant","content":[],"usage":{"input_tokens":1,"output_tokens":0}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"你好"}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":1,"output_tokens":2}}

event: message_stop
data: {"type":"message_stop"}

"#,
                "text/event-stream",
            ))
            .mount(&server)
            .await;

        let client = AnthropicMessagesClient::new(
            AnthropicMessagesClientConfig::from_api_key(server.uri(), "test-key")
                .expect("api key header is valid"),
        );
        let mut stream = client
            .stream_messages(test_request())
            .await
            .expect("stream starts");
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.expect("event succeeds"));
        }

        assert_eq!(
            events,
            vec![
                ModelWireStreamEvent::MessageStarted {
                    id: "msg_1".to_string(),
                    model: "claude-example".to_string(),
                },
                ModelWireStreamEvent::TextDelta {
                    index: 0,
                    text: "你好".to_string(),
                },
                ModelWireStreamEvent::MessageCompleted {
                    stop_reason: Some("end_turn".to_string()),
                    usage: Some(ModelWireUsage {
                        input_tokens: 1,
                        cached_input_tokens: 0,
                        cache_write_input_tokens: 0,
                        output_tokens: 2,
                        reasoning_output_tokens: None,
                    }),
                },
            ]
        );
    }

    #[tokio::test]
    async fn stream_messages_does_not_complete_without_message_stop() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_1","model":"claude-example","role":"assistant","content":[],"usage":{"input_tokens":1,"output_tokens":0}}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}

"#,
                "text/event-stream",
            ))
            .expect(1)
            .mount(&server)
            .await;

        let client = AnthropicMessagesClient::new(
            AnthropicMessagesClientConfig::from_api_key(server.uri(), "test-key").unwrap(),
        );
        let mut stream = client.stream_messages(test_request()).await.unwrap();

        assert!(matches!(
            stream.next().await,
            Some(Ok(ModelWireStreamEvent::MessageStarted { .. }))
        ));
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn stream_messages_translates_anthropic_error_event() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"event: error
data: {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}

"#,
                "text/event-stream",
            ))
            .mount(&server)
            .await;

        let client = AnthropicMessagesClient::new(
            AnthropicMessagesClientConfig::from_api_key(server.uri(), "test-key")
                .expect("api key header is valid"),
        );
        let mut stream = client
            .stream_messages(test_request())
            .await
            .expect("stream starts");

        assert_eq!(
            stream.next().await.expect("event").expect("event succeeds"),
            ModelWireStreamEvent::Error {
                kind: "overloaded_error".to_string(),
                message: "Overloaded".to_string(),
            }
        );
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn stream_messages_rejects_invalid_sse_json() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"event: message_start
data: {"type":"message_start"

"#,
                "text/event-stream",
            ))
            .mount(&server)
            .await;

        let client = AnthropicMessagesClient::new(
            AnthropicMessagesClientConfig::from_api_key(server.uri(), "test-key")
                .expect("api key header is valid"),
        );
        let mut stream = client
            .stream_messages(test_request())
            .await
            .expect("stream starts");

        let err = stream
            .next()
            .await
            .expect("event")
            .expect_err("invalid JSON must fail");

        assert!(matches!(err, ModelProviderClientError::Adapter(_)));
    }

    #[tokio::test]
    async fn stream_messages_returns_http_status_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(401).set_body_string("bad key"))
            .mount(&server)
            .await;

        let client = AnthropicMessagesClient::new(
            AnthropicMessagesClientConfig::from_api_key(server.uri(), "test-key")
                .expect("api key header is valid"),
        );
        let err = match client.stream_messages(test_request()).await {
            Ok(_) => panic!("non-success HTTP must fail"),
            Err(err) => err,
        };

        match err {
            ModelProviderClientError::HttpStatus { status, body } => {
                assert_eq!(status.as_u16(), 401);
                assert_eq!(body, "bad key");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    fn test_request() -> ModelWireRequest {
        ModelWireRequest {
            model: "claude-example".to_string(),
            reasoning: None,
            max_output_tokens: 128,
            system: Some("你是一个代码助手。".to_string()),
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
            stream: false,
        }
    }
}
