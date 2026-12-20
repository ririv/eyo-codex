use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessagesReasoning {
    Disabled,
    Adaptive(MessagesEffort),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessagesEffort {
    Low,
    High,
    Max,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelWireProtocol {
    AnthropicMessages,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelWireRequest {
    pub model: String,
    pub reasoning: Option<MessagesReasoning>,
    pub max_output_tokens: u32,
    pub system: Option<String>,
    pub messages: Vec<ModelWireMessage>,
    pub tools: Vec<ModelWireTool>,
    pub stream: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelWireRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelWireMessage {
    pub role: ModelWireRole,
    pub content: Vec<ModelWireContent>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ModelWireContent {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
        opaque_data: String,
    },
    RedactedReasoning {
        opaque_data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: Vec<ModelWireToolResultContent>,
        is_error: Option<bool>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelWireToolResultContent {
    Text { text: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelWireTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelWireUsage {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_write_input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_output_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ModelWireStreamEvent {
    MessageStarted {
        id: String,
        model: String,
    },
    TextStarted {
        index: u32,
        text: String,
    },
    TextDelta {
        index: u32,
        text: String,
    },
    ReasoningStarted {
        index: u32,
        text: String,
    },
    ReasoningDelta {
        index: u32,
        text: String,
    },
    ReasoningOpaqueDataDelta {
        index: u32,
        delta: String,
    },
    RedactedReasoningStarted {
        index: u32,
        opaque_data: String,
    },
    ToolUseStarted {
        index: u32,
        id: String,
        name: String,
        input: Value,
    },
    ToolUseInputJsonDelta {
        index: u32,
        partial_json: String,
    },
    ToolUseInputCompleted {
        index: u32,
        input: Value,
    },
    ContentBlockStopped {
        index: u32,
    },
    MessageCompleted {
        stop_reason: Option<String>,
        usage: Option<ModelWireUsage>,
    },
    Ping,
    Error {
        kind: String,
        message: String,
    },
}
