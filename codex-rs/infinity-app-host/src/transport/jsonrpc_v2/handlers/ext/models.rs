use codex_protocol::openai_models::ModelPreset;
use infinity_model_provider::catalog::{
    CatalogModel, ReasoningCapability, ReasoningOption, ServiceTier,
};

pub(super) fn model_from_preset(preset: ModelPreset) -> CatalogModel {
    let reasoning = if preset.supported_reasoning_efforts.is_empty() {
        ReasoningCapability::Unsupported
    } else {
        ReasoningCapability::Supported {
            input_aliases: Default::default(),
            options: preset
                .supported_reasoning_efforts
                .into_iter()
                .map(|option| ReasoningOption {
                    reasoning_effort: option.effort.as_str().to_string(),
                    description: option.description,
                })
                .collect(),
            default_effort: Some(preset.default_reasoning_effort.as_str().to_string()),
        }
    };
    CatalogModel {
        id: preset.id,
        model: preset.model,
        display_name: preset.display_name,
        description: preset.description,
        reasoning,
        service_tiers: preset
            .service_tiers
            .into_iter()
            .map(|tier| ServiceTier {
                id: tier.id,
                name: tier.name,
                description: tier.description,
            })
            .collect(),
        default_service_tier: preset.default_service_tier,
        is_default: preset.is_default,
        context_window: None,
        max_output_tokens: None,
        input_modalities: Some(
            preset
                .input_modalities
                .into_iter()
                .map(|modality| match modality {
                    codex_protocol::openai_models::InputModality::Text => "text".into(),
                    codex_protocol::openai_models::InputModality::Image => "image".into(),
                    codex_protocol::openai_models::InputModality::Audio => "audio".into(),
                })
                .collect(),
        ),
        output_modalities: None,
    }
}
