use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_core::config::edit::ConfigEdit;
use codex_core::config::edit::ConfigEditsBuilder;

pub async fn handle_skills_config_write(
    ctx: &JsonRpcContext,
    params: v2::SkillsConfigWriteParams,
) -> Result<v2::SkillsConfigWriteResponse, JSONRPCErrorError> {
    let v2::SkillsConfigWriteParams {
        path,
        name,
        enabled,
    } = params;
    let edit = match (path, name) {
        (Some(path), None) => ConfigEdit::SetSkillConfig {
            path: path.into_path_buf(),
            enabled,
        },
        (None, Some(name)) if !name.trim().is_empty() => {
            ConfigEdit::SetSkillConfigByName { name, enabled }
        }
        _ => {
            return Err(JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message: "skills/config/write requires exactly one of path or name".to_string(),
                data: None,
            });
        }
    };

    ConfigEditsBuilder::new(&ctx.codex_home)
        .with_edits([edit])
        .apply()
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("failed to update skill settings: {err}"),
            data: None,
        })?;
    ctx.thread_manager.plugins_manager().clear_cache();
    ctx.thread_manager.skills_service().clear_cache();
    Ok(v2::SkillsConfigWriteResponse {
        effective_enabled: enabled,
    })
}
