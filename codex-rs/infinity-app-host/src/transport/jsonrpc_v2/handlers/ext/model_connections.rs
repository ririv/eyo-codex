use std::collections::BTreeMap;
use std::future::Future;

use codex_app_server_protocol::{
    ConfigBatchWriteParams, ConfigEdit, ConfigReadParams, ConfigReadResponse, ConfigWriteResponse,
    JSONRPCErrorError, JSONRPCMessage, JSONRPCRequest, MergeStrategy, RequestId, WriteStatus,
};
use infinity_model_provider::connection_settings::{
    ApiProvider, ModelConnectionPreferences, ModelConnectionSettings, PreparedModelConnection,
    prepare_model_connection,
};
use serde::{Deserialize, Serialize};

use crate::app::ui::bridge::settings;
use crate::domain::storage::{PersistedEnvVars, read_env_vars};
use crate::transport::jsonrpc_v2::{
    INVALID_PARAMS_ERROR_CODE, INVALID_REQUEST_ERROR_CODE, JsonRpcContext, jsonrpc_error,
    jsonrpc_response,
};

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum SaveModelConnection {
    Saved { env: BTreeMap<String, String> },
    EnvironmentFailed,
    DefinitionFailed,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RemoveParams {
    provider_id: ApiProvider,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum RemoveModelConnection {
    Removed { env: BTreeMap<String, String> },
    DefaultProvider,
    DefinitionFailed,
    EnvironmentFailed,
}

pub(super) fn invalid_form(id: RequestId, message: &str) -> JSONRPCMessage {
    jsonrpc_error(
        id,
        JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: message.to_owned(),
            data: None,
        },
    )
}

pub(super) async fn save(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection_id: u64,
    settings: ModelConnectionSettings,
) -> JSONRPCMessage {
    if !ctx.jsonrpc_state.initialized(connection_id) {
        return jsonrpc_error(
            id,
            JSONRPCErrorError {
                code: INVALID_REQUEST_ERROR_CODE,
                message: "Not initialized".to_owned(),
                data: None,
            },
        );
    }
    let prepared = match prepare_model_connection(settings) {
        Ok(prepared) => prepared,
        Err(message) => return invalid_form(id, message),
    };
    // 串行完成环境、定义和宿主记录的更新，避免两次保存交错。
    let _guard = ctx.jsonrpc_state.model_connection_save.lock().await;
    let credential_home = ctx.codex_home.clone();
    let connections = ctx.jsonrpc_state.model_connections.clone();
    let upstream_id = id.clone();
    let provider_id = prepared.provider_id;
    let wire_api = prepared.wire_api;
    let standalone_search = prepared.preferences.standalone_web_search;
    let endpoint = prepared.responses_endpoint().map(str::to_owned);
    let result = persist(
        prepared,
        move |patch| async move {
            let applied = tokio::task::spawn_blocking(move || {
                let mut env = read_env_vars(&credential_home)
                    .map_err(|_| ())?
                    .as_map()
                    .clone();
                env.extend(patch);
                let persisted = PersistedEnvVars::try_from(env).map_err(|_| ())?;
                settings::save_user_env(&credential_home, persisted).map_err(|_| ())
            })
            .await
            .map_err(|_| ())?;
            applied
        },
        |edit, preferences| async move {
            write_definition(ctx, upstream_id, connection_id, edit).await?;
            tokio::task::spawn_blocking(move || {
                connections
                    .save(provider_id, preferences, endpoint.as_deref())
                    .map_err(|error| tracing::error!(%error, "模型连接设置写入失败"))?;
                connections.load_settings().map_err(|_| ())
            })
            .await
            .map_err(|_| ())?
        },
    )
    .await;
    if let Some(enabled) = standalone_search
        && matches!(result, SaveModelConnection::Saved { .. })
    {
        ctx.jsonrpc_state
            .deepseek_search_rounds
            .set_connection(wire_api, enabled);
    }
    jsonrpc_response(id, result)
}

async fn write_definition(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection_id: u64,
    edit: ConfigEdit,
) -> Result<(), ()> {
    let params = ConfigBatchWriteParams {
        edits: vec![edit],
        file_path: None,
        expected_version: None,
        reload_user_config: true,
    };
    let request = JSONRPCRequest {
        id,
        method: "config/batchWrite".to_owned(),
        params: Some(serde_json::json!(params)),
        trace: None,
    };
    match ctx
        .jsonrpc_state
        .upstream
        .request(connection_id, request)
        .await
    {
        JSONRPCMessage::Response(response) => {
            let result =
                serde_json::from_value::<ConfigWriteResponse>(response.result).map_err(|_| ())?;
            match result.status {
                WriteStatus::Ok => Ok(()),
                WriteStatus::OkOverridden => Err(()),
            }
        }
        _ => Err(()),
    }
}

pub(super) async fn remove(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection_id: u64,
    params: RemoveParams,
) -> JSONRPCMessage {
    if !ctx.jsonrpc_state.initialized(connection_id) {
        return jsonrpc_error(
            id,
            JSONRPCErrorError {
                code: INVALID_REQUEST_ERROR_CODE,
                message: "Not initialized".to_owned(),
                data: None,
            },
        );
    }
    let _guard = ctx.jsonrpc_state.model_connection_save.lock().await;
    let read = JSONRPCRequest {
        id: id.clone(),
        method: "config/read".to_owned(),
        params: Some(serde_json::json!(ConfigReadParams {
            include_layers: false,
            cwd: None
        })),
        trace: None,
    };
    let JSONRPCMessage::Response(config) = ctx
        .jsonrpc_state
        .upstream
        .request(connection_id, read)
        .await
    else {
        return jsonrpc_response(id, RemoveModelConnection::DefinitionFailed);
    };
    let Ok(config) = serde_json::from_value::<ConfigReadResponse>(config.result) else {
        return jsonrpc_response(id, RemoveModelConnection::DefinitionFailed);
    };
    let provider = params.provider_id;
    let home = ctx.codex_home.clone();
    let connections = ctx.jsonrpc_state.model_connections.clone();
    let removing = connections.clone();
    let upstream_id = id.clone();
    let result = remove_persisted(
        provider,
        config.config.model_provider.as_deref(),
        |edit| async move {
            write_definition(ctx, upstream_id, connection_id, edit).await?;
            tokio::task::spawn_blocking(move || removing.remove(provider.id()))
                .await
                .map_err(|_| ())?
                .map_err(|error| tracing::error!(%error, "模型连接设置删除失败"))
        },
        move || async move {
            tokio::task::spawn_blocking(move || {
                let mut env = read_env_vars(&home).map_err(|_| ())?.as_map().clone();
                provider.remove_from_environment(&mut env);
                let persisted = PersistedEnvVars::try_from(env).map_err(|_| ())?;
                settings::save_user_env(&home, persisted).map_err(|_| ())?;
                connections.load_settings().map_err(|_| ())
            })
            .await
            .map_err(|_| ())?
        },
    )
    .await;
    jsonrpc_response(id, result)
}

async fn remove_persisted<E, C>(
    provider: ApiProvider,
    default_provider: Option<&str>,
    write_definition: impl FnOnce(ConfigEdit) -> C,
    remove_environment: impl FnOnce() -> E,
) -> RemoveModelConnection
where
    C: Future<Output = Result<(), ()>>,
    E: Future<Output = Result<BTreeMap<String, String>, ()>>,
{
    if default_provider == Some(provider.id()) {
        return RemoveModelConnection::DefaultProvider;
    }
    // 先确认定义撤下，再移除凭据；配置写入失败不会先破坏连接。
    let edit = ConfigEdit {
        key_path: format!("model_providers.{}", provider.id()),
        value: serde_json::Value::Null,
        merge_strategy: MergeStrategy::Replace,
    };
    if write_definition(edit).await.is_err() {
        return RemoveModelConnection::DefinitionFailed;
    }
    match remove_environment().await {
        Ok(env) => RemoveModelConnection::Removed { env },
        Err(()) => RemoveModelConnection::EnvironmentFailed,
    }
}

async fn persist<E, C>(
    prepared: PreparedModelConnection,
    write_environment: impl FnOnce(BTreeMap<String, String>) -> E,
    write_definition: impl FnOnce(ConfigEdit, ModelConnectionPreferences) -> C,
) -> SaveModelConnection
where
    E: Future<Output = Result<(), ()>>,
    C: Future<Output = Result<BTreeMap<String, String>, ()>>,
{
    let edit = ConfigEdit {
        key_path: format!("model_providers.{}", prepared.provider_id),
        value: serde_json::json!(prepared.definition),
        merge_strategy: MergeStrategy::Replace,
    };
    if write_environment(prepared.env_patch).await.is_err() {
        return SaveModelConnection::EnvironmentFailed;
    }
    match write_definition(edit, prepared.preferences).await {
        Ok(env) => SaveModelConnection::Saved { env },
        Err(()) => SaveModelConnection::DefinitionFailed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::future::ready;

    fn prepared() -> PreparedModelConnection {
        let form = serde_json::from_value(json!({
            "providerId": "openai-api", "apiKey": "test-key",
            "baseUrl":"https://example.test", "modelId":"",
            "wireApi":"responses", "modelInventory":{"manual":[],"excluded":[],"order":[]}
        }))
        .unwrap();
        prepare_model_connection(form).unwrap()
    }

    #[tokio::test]
    async fn environment_failure_does_not_write_config() {
        let result = persist(
            prepared(),
            |_| ready(Err(())),
            |_, _| async {
                panic!("未确认环境写入时不能写供应商定义");
            },
        )
        .await;
        assert!(matches!(result, SaveModelConnection::EnvironmentFailed));
    }

    #[tokio::test]
    async fn config_failure_reports_confirmed_environment_as_partial() {
        let result = persist(
            prepared(),
            |env| {
                assert_eq!(
                    env,
                    BTreeMap::from([("OPENAI_API_API_KEY".into(), "test-key".into())])
                );
                ready(Ok(()))
            },
            |edit, _| {
                assert_eq!(edit.key_path, "model_providers.openai-api");
                assert_eq!(edit.value["env_key"], "OPENAI_API_API_KEY");
                ready(Err(()))
            },
        )
        .await;
        assert!(matches!(result, SaveModelConnection::DefinitionFailed));
    }

    #[tokio::test]
    async fn removing_the_default_connection_does_not_write() {
        let result = remove_persisted(
            ApiProvider::Deepseek,
            Some("deepseek"),
            |_| async { panic!("默认连接不能删除定义") },
            || async { panic!("默认连接不能删除凭据") },
        )
        .await;
        assert!(matches!(result, RemoveModelConnection::DefaultProvider));
    }

    #[tokio::test]
    async fn removal_preserves_credentials_when_definition_write_fails() {
        let result = remove_persisted(
            ApiProvider::Deepseek,
            Some("openai"),
            |edit| {
                assert_eq!(edit.key_path, "model_providers.deepseek");
                assert!(edit.value.is_null());
                ready(Err(()))
            },
            || async { panic!("定义写入失败不能删除凭据") },
        )
        .await;
        assert!(matches!(result, RemoveModelConnection::DefinitionFailed));
    }

    #[tokio::test]
    async fn removal_reports_environment_failure_after_confirmed_definition_write() {
        let result = remove_persisted(
            ApiProvider::Deepseek,
            None,
            |_| ready(Ok(())),
            || ready(Err(())),
        )
        .await;
        assert!(matches!(result, RemoveModelConnection::EnvironmentFailed));
    }
}
