mod anthropic;
mod error;

use futures::stream::BoxStream;

use crate::ModelWireStreamEvent;

pub(crate) use anthropic::ANTHROPIC_API_KEY_HEADER;
#[cfg(test)]
pub(crate) use anthropic::ANTHROPIC_VERSION_HEADER;
pub use anthropic::AnthropicMessagesClient;
pub use anthropic::AnthropicMessagesClientConfig;
pub use error::ModelProviderClientError;

pub type ModelProviderEventStream =
    BoxStream<'static, Result<ModelWireStreamEvent, ModelProviderClientError>>;
