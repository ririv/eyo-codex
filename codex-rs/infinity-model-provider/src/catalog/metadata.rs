use super::CatalogAdapter;
use super::CatalogError;
use super::CatalogModel;
use serde_json::Value;
use std::collections::HashSet;

// 目录返回的是输入/输出模态，有些网关按 MIME 细分图片。消费方统一判断 image。
fn modalities(value: &Value) -> Result<Option<Vec<String>>, CatalogError> {
    if value.is_null() {
        return Ok(None);
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    let invalid = || CatalogError::InvalidResponse("invalid model modalities".into());
    for item in value.as_array().ok_or_else(invalid)? {
        let value = item.as_str().ok_or_else(invalid)?;
        let modality = match value.split_once('/') {
            Some((kind, format)) if kind.eq_ignore_ascii_case("image") && !format.is_empty() => {
                "image"
            }
            _ => value,
        };
        if seen.insert(modality) {
            result.push(modality.to_owned());
        }
    }
    Ok(Some(result))
}

pub(super) fn apply(
    entry: &mut CatalogModel,
    fields: &Value,
    adapter: CatalogAdapter,
) -> Result<(), CatalogError> {
    match fields["name"].as_str() {
        Some(name) => entry.display_name = name.to_owned(),
        None if matches!(adapter, CatalogAdapter::OpencodeGo) => {
            return Err(CatalogError::InvalidResponse(
                "missing OpenCode Go model name".into(),
            ));
        }
        None => {}
    }
    if let Some(description) = fields["description"].as_str() {
        entry.description = description.to_owned();
    }
    entry.context_window = fields["context_window"]
        .as_u64()
        .or_else(|| fields["limit"]["context"].as_u64());
    entry.max_output_tokens = fields["max_output_tokens"]
        .as_u64()
        .or_else(|| fields["limit"]["output"].as_u64());
    entry.input_modalities = modalities(
        fields
            .get("input_modalities")
            .unwrap_or(&fields["modalities"]["input"]),
    )?;
    entry.output_modalities = modalities(
        fields
            .get("output_modalities")
            .unwrap_or(&fields["modalities"]["output"]),
    )?;
    entry.reasoning = super::reasoning::read(fields, adapter.reasoning_profile(&entry.model))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{CatalogAdapter, ReasoningCapability, parse_model_catalog};

    #[test]
    fn reads_official_chat_rows_without_inventing_missing_capabilities() {
        let models = parse_model_catalog(br#"{
            "object":"list","data":[
                {"object":"model","id":"deepseek-v4-pro","name":"DeepSeek V4 Pro","type":"chat",
                 "limit":{"context":1000000,"output":384000},"modalities":{"input":["text"],"output":["text"]}},
                {"object":"model","id":"embedding","name":"Embedding","type":"embedding"},
                {"object":"model","id":"a-model","name":"a-model"}
            ]
        }"#, CatalogAdapter::OpencodeGo).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].display_name, "DeepSeek V4 Pro");
        assert_eq!(models[0].context_window, Some(1_000_000));
        assert_eq!(models[1].id, "a-model");
        assert_eq!(models[1].reasoning, ReasoningCapability::Unknown);
    }
}
