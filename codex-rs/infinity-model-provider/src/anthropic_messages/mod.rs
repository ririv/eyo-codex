//! Anthropic Messages API 的协议模型和流式事件解析。

mod adapter;
mod error;
pub mod protocol;
pub mod request;
pub mod stream;
pub mod tool_input;

pub use adapter::AnthropicMessagesStreamAdapter;
pub use error::AnthropicMessagesAdapterError;
pub use request::anthropic_messages_request_from_model_wire;
pub use stream::AnthropicMessagesStreamTranslator;
pub(crate) use stream::AnthropicUsagePolicy;
pub use tool_input::AnthropicToolInputAssembler;
