//! 模型服务商 wire protocol/API 的独立适配层。
//!
//! 这个 crate 承载 provider 协议模型、请求转换、HTTP/SSE 客户端和
//! Codex 事件映射、运行时策略、流生命周期和错误边界。
//! `codex-core` 只接入事件通道与消费方取消令牌。

pub mod anthropic_messages;
pub mod catalog;
pub mod client;
mod codex_event;
mod codex_prompt;
mod codex_provider;
mod codex_stream;
mod codex_tools;
mod codex_turn;
mod collaboration;
pub mod connection_settings;
mod model_presets;
mod protocol;
mod provider;
pub mod provider_config;
mod reasoning_opaque;
pub mod responses_code_mode;
pub mod responses_collaboration;
mod runtime_catalog;
mod runtime_provider;
mod runtime_stream;
mod tool_name;
mod turn_request;

pub use client::ModelProviderClientError;
pub use client::ModelProviderEventStream;
pub use codex_event::CodexResponseEventMapper;
pub use codex_event::CodexResponseEventMappingError;
pub use codex_prompt::CodexPromptMappingError;
pub use codex_prompt::turn_request_from_codex_items;
pub use codex_provider::endpoint_from_codex_api_provider;
pub use codex_stream::CodexResponseEventStream;
pub use codex_stream::CodexResponseEventStreamError;
pub use codex_stream::codex_response_event_stream_from_provider_stream;
pub use codex_tools::CodexToolKinds;
pub use codex_tools::CodexToolMappingError;
pub use codex_turn::CodexModelProviderStartError;
pub(crate) use codex_turn::stream_codex_model_provider_turn;
pub use protocol::MessagesEffort;
pub use protocol::MessagesReasoning;
pub use protocol::ModelWireContent;
pub use protocol::ModelWireMessage;
pub use protocol::ModelWireProtocol;
pub use protocol::ModelWireRequest;
pub use protocol::ModelWireRole;
pub use protocol::ModelWireStreamEvent;
pub use protocol::ModelWireTool;
pub use protocol::ModelWireToolResultContent;
pub use protocol::ModelWireUsage;
pub use provider::AnthropicMessagesProvider;
pub use provider_config::ModelProviderConfigError;
pub use provider_config::ResolvedModelProviderEndpoint;
pub use provider_config::anthropic_messages_config_from_endpoint;
pub use runtime_provider::InfinityModelCatalogFactory;
pub use runtime_provider::adapt_model_provider;
pub use runtime_provider::validate_model_configuration;
pub use runtime_stream::RuntimeModelSelection;
pub use runtime_stream::stream_model_provider_turn;
pub use tool_name::ModelProviderToolName;
pub use turn_request::ModelProviderContent;
pub use turn_request::ModelProviderMessage;
pub use turn_request::ModelProviderRole;
pub use turn_request::ModelProviderTool;
pub use turn_request::ModelProviderToolKind;
pub use turn_request::ModelProviderToolResultContent;
pub use turn_request::ModelProviderToolResultStatus;
pub use turn_request::ModelProviderTurnRequest;
