use reqwest::StatusCode;
use thiserror::Error;

use crate::anthropic_messages::AnthropicMessagesAdapterError;

#[derive(Debug, Error)]
pub enum ModelProviderClientError {
    #[error("invalid model provider URL: {0}")]
    InvalidUrl(String),

    #[error("failed to build model provider request: {0}")]
    BuildRequest(String),

    #[error("model provider transport failed: {0}")]
    Transport(#[from] codex_client::TransportError),

    #[error("model provider returned HTTP {status}: {body}")]
    HttpStatus { status: StatusCode, body: String },

    #[error("failed to parse model provider SSE event: {0}")]
    Sse(String),

    #[error("failed to adapt model provider event: {0}")]
    Adapter(#[from] AnthropicMessagesAdapterError),
}
