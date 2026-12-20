use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_features::FEATURES;

pub async fn handle_experimental_feature_list(
    params: v2::ExperimentalFeatureListParams,
) -> Result<v2::ExperimentalFeatureListResponse, JSONRPCErrorError> {
    let data = FEATURES
        .iter()
        .map(|spec| v2::ExperimentalFeature {
            name: spec.key.to_string(),
            stage: match spec.stage {
                codex_features::Stage::Experimental { .. } => v2::ExperimentalFeatureStage::Beta,
                codex_features::Stage::UnderDevelopment => {
                    v2::ExperimentalFeatureStage::UnderDevelopment
                }
                codex_features::Stage::Stable => v2::ExperimentalFeatureStage::Stable,
                codex_features::Stage::Deprecated => v2::ExperimentalFeatureStage::Deprecated,
                codex_features::Stage::Removed => v2::ExperimentalFeatureStage::Removed,
            },
            display_name: None,
            description: None,
            announcement: None,
            enabled: spec.default_enabled,
            default_enabled: spec.default_enabled,
        })
        .collect::<Vec<_>>();

    let total = data.len();
    let start = match params.cursor {
        Some(cursor) => cursor.parse::<usize>().map_err(|_| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("invalid cursor: {cursor}"),
            data: None,
        })?,
        None => 0,
    };
    let limit = params.limit.unwrap_or(total as u32).max(1) as usize;
    let end = start.saturating_add(limit).min(total);
    let page = if start < total {
        data[start..end].to_vec()
    } else {
        Vec::new()
    };
    let next_cursor = (end < total).then(|| end.to_string());

    Ok(v2::ExperimentalFeatureListResponse {
        data: page,
        next_cursor,
    })
}

pub async fn handle_mock_experimental_method(
    params: v2::MockExperimentalMethodParams,
) -> Result<v2::MockExperimentalMethodResponse, JSONRPCErrorError> {
    Ok(v2::MockExperimentalMethodResponse {
        echoed: params.value,
    })
}
