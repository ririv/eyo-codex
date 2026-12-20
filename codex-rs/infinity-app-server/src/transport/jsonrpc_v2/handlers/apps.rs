use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::handlers::apps_mapping::app_info_to_api;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_connectors::AppToolPolicyEvaluator;
use codex_core::config::ConfigBuilder;
use codex_core::connectors::list_accessible_connectors_from_mcp_tools_with_options;
use codex_core::connectors::list_cached_accessible_connectors_from_mcp_tools;

pub async fn handle_apps_list(
    ctx: &JsonRpcContext,
    params: v2::AppsListParams,
) -> Result<v2::AppsListResponse, JSONRPCErrorError> {
    let mut config = ConfigBuilder::default()
        .codex_home(ctx.codex_home.clone())
        .build()
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("Failed to load config for app/list: {err}"),
            data: None,
        })?;
    crate::domain::config_policy::apply(&mut config);

    let data = if params.force_refetch {
        list_accessible_connectors_from_mcp_tools_with_options(&config, true)
            .await
            .map_err(|err| JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: format!("Failed to list connectors: {err}"),
                data: None,
            })?
    } else {
        let auth = ctx.auth_manager.auth_cached();
        list_cached_accessible_connectors_from_mcp_tools(&config, auth.as_ref()).unwrap_or_default()
    };
    let data =
        AppToolPolicyEvaluator::new(&config.config_layer_stack).apply_app_enabled_state(data);

    let start = match params.cursor {
        Some(cursor) => cursor.parse::<usize>().map_err(|_| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("invalid cursor: {cursor}"),
            data: None,
        })?,
        None => 0,
    };
    let limit = params.limit.unwrap_or(data.len() as u32).max(1) as usize;
    let end = start.saturating_add(limit).min(data.len());
    let page = if start < data.len() {
        data[start..end].to_vec()
    } else {
        Vec::new()
    };
    let next_cursor = (end < data.len()).then(|| end.to_string());

    Ok(v2::AppsListResponse {
        data: page.into_iter().map(app_info_to_api).collect(),
        next_cursor,
    })
}
