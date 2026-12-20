//! 应用模型目录契约：目录协议、能力适配与模型调用协议相互独立。

mod client;
mod metadata;
mod openai_compatible;
mod reasoning;
mod reasoning_profiles;
#[cfg(test)]
mod tests;

pub use client::fetch_model_catalog;
pub use openai_compatible::parse_model_catalog;

use serde::Deserialize;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CatalogAdapter {
    OpenaiCompatible,
    Deepseek,
    OpencodeGo,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ReasoningCapability {
    Unknown,
    Unsupported,
    Toggle {
        #[serde(rename = "offEffort")]
        off_effort: String,
    },
    Supported {
        options: Vec<ReasoningOption>,
        #[serde(rename = "inputAliases")]
        input_aliases: std::collections::BTreeMap<String, String>,
        #[serde(rename = "defaultEffort")]
        default_effort: Option<String>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningOption {
    pub reasoning_effort: String,
    pub description: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServiceTier {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModel {
    pub id: String,
    pub model: String,
    pub display_name: String,
    pub description: String,
    pub reasoning: ReasoningCapability,
    pub service_tiers: Vec<ServiceTier>,
    pub default_service_tier: Option<String>,
    pub is_default: bool,
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub input_modalities: Option<Vec<String>>,
    pub output_modalities: Option<Vec<String>>,
}

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("invalid model catalog endpoint")]
    InvalidEndpoint,
    #[error("model catalog request failed (HTTP {0})")]
    Http(u16),
    #[error("model catalog request failed: {0}")]
    Transport(String),
    #[error("invalid model catalog response: {0}")]
    InvalidResponse(String),
}
