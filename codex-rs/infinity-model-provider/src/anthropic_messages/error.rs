use thiserror::Error;

#[derive(Debug, Error)]
pub enum AnthropicMessagesAdapterError {
    #[error("failed to parse Anthropic stream event: {0}")]
    StreamEventJson(#[from] serde_json::Error),

    #[error("Anthropic stream event type mismatch: event={event}, data.type={data_type}")]
    StreamEventTypeMismatch { event: String, data_type: String },

    #[error("Anthropic 工具输入块 {index} 已经开始")]
    DuplicateToolInput { index: u32 },

    #[error("Anthropic 工具输入分片没有对应的开始块：{index}")]
    ToolInputDeltaWithoutStart { index: u32 },

    #[error("failed to parse Anthropic tool input JSON for content block {index}: {source}")]
    ToolInputJson {
        index: u32,
        #[source]
        source: serde_json::Error,
    },
}
