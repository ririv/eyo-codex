use super::CatalogAdapter;
use super::CatalogError;
use super::CatalogModel;
use super::ReasoningCapability;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;

#[derive(Deserialize)]
struct ModelList {
    object: String,
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
    object: String,
    #[serde(flatten)]
    extensions: serde_json::Map<String, Value>,
}

pub fn parse_model_catalog(
    bytes: &[u8],
    adapter: CatalogAdapter,
) -> Result<Vec<CatalogModel>, CatalogError> {
    let list: ModelList = serde_json::from_slice(bytes).map_err(|error| {
        CatalogError::InvalidResponse(format!(
            "invalid model list at line {}, column {}",
            error.line(),
            error.column()
        ))
    })?;
    if list.object != "list" {
        return Err(CatalogError::InvalidResponse(
            "expected a model list".into(),
        ));
    }
    let mut ids = HashSet::new();
    let mut models = Vec::new();
    for model in list.data {
        if model.object != "model" || model.id.trim().is_empty() || !ids.insert(model.id.clone()) {
            return Err(CatalogError::InvalidResponse(
                "invalid or duplicate model identifier".into(),
            ));
        }
        let mut entry = CatalogModel {
            id: model.id.clone(),
            model: model.id.clone(),
            display_name: model.id,
            description: String::new(),
            reasoning: ReasoningCapability::Unknown,
            service_tiers: Vec::new(),
            default_service_tier: None,
            is_default: false,
            context_window: None,
            max_output_tokens: None,
            input_modalities: None,
            output_modalities: None,
        };
        let fields = Value::Object(model.extensions);
        // Go 的公开目录也包含嵌入、路由等非聊天模型。
        if matches!(adapter, CatalogAdapter::OpencodeGo)
            && fields["type"].as_str().is_some_and(|kind| kind != "chat")
        {
            continue;
        }
        super::metadata::apply(&mut entry, &fields, adapter)?;
        if entry.display_name.trim().is_empty() {
            return Err(CatalogError::InvalidResponse("empty model name".into()));
        }
        models.push(entry);
    }
    Ok(models)
}
