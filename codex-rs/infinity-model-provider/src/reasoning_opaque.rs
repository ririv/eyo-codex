use serde::Deserialize;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum OpaqueReasoningData {
    AnthropicThinkingSignature { signature: String },
    AnthropicRedactedThinking { data: String },
}

pub(crate) fn encode_opaque_reasoning_data(
    data: &OpaqueReasoningData,
) -> Result<String, serde_json::Error> {
    serde_json::to_string(data)
}

pub(crate) fn decode_opaque_reasoning_data(
    data: &str,
) -> Result<OpaqueReasoningData, serde_json::Error> {
    serde_json::from_str(data)
}
