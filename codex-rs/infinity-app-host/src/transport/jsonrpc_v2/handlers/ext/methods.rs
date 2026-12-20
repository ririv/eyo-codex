use crate::app::ui::bridge::settings;
use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::jsonrpc_error;
use crate::transport::jsonrpc_v2::jsonrpc_response;
use crate::transport::jsonrpc_v2::openai_catalog;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::JSONRPCMessage;
use codex_app_server_protocol::RequestId;
use codex_http_client::HttpClientFactory;
use codex_models_manager::manager::ModelsManager;
use codex_models_manager::manager::RefreshStrategy;
use codex_protocol::ThreadId;
use codex_protocol::openai_models::ModelPreset;
use codex_utils_path_uri::LegacyAppPathString;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value as JsonValue;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelCatalogParams {
    pub provider_id: String,
    pub source: ProviderModelCatalogSource,
    #[serde(default)]
    pub include_hidden: bool,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ProviderModelCatalogSource {
    Host,
    HostRefresh,
    HostCurrent,
    Remote {
        #[serde(rename = "baseUrl")]
        base_url: String,
        adapter: infinity_model_provider::catalog::CatalogAdapter,
        authentication: CatalogAuthentication,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CatalogAuthentication {
    None,
    Bearer {
        #[serde(rename = "envKey")]
        env_key: String,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderModelCatalogResponse {
    provider_id: String,
    models: Vec<infinity_model_provider::catalog::CatalogModel>,
}

pub(super) async fn subscribed_thread(
    ctx: &JsonRpcContext,
    connection_id: u64,
    thread_id: &str,
) -> Result<std::sync::Arc<codex_core::CodexThread>, JSONRPCErrorError> {
    if !ctx
        .jsonrpc_state
        .connection_subscribed_to(connection_id, thread_id)
    {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Connection {connection_id} is not subscribed to thread {thread_id}"),
            data: None,
        });
    }
    let parsed_thread_id = ThreadId::from_string(thread_id).map_err(|error| JSONRPCErrorError {
        code: INVALID_PARAMS_ERROR_CODE,
        message: format!("Invalid thread id: {error}"),
        data: None,
    })?;
    ctx.thread_manager
        .get_thread(parsed_thread_id)
        .await
        .map_err(|error| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Thread not found: {parsed_thread_id}: {error}"),
            data: None,
        })
}

pub fn handle_openai_credential_status(
    ctx: &JsonRpcContext,
    request_id: RequestId,
) -> JSONRPCMessage {
    match crate::domain::account_policy::openai_credential_status(
        &ctx.config,
        ctx.auth_manager.clone(),
    ) {
        Ok(status) => jsonrpc_response(request_id, serde_json::json!({ "status": status })),
        Err(_) => jsonrpc_error(
            request_id,
            JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: "无法读取 OpenAI 凭据状态".to_owned(),
                data: None,
            },
        ),
    }
}

pub async fn handle_load_user_env(ctx: &JsonRpcContext, request_id: RequestId) -> JSONRPCMessage {
    match ctx.jsonrpc_state.model_connections.load_settings() {
        Ok(env_vars) => jsonrpc_response(
            request_id,
            serde_json::to_value(env_vars).unwrap_or(JsonValue::Null),
        ),
        Err(err) => jsonrpc_error(
            request_id,
            JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: err.to_string(),
                data: None,
            },
        ),
    }
}

pub async fn handle_provider_model_catalog(
    ctx: &JsonRpcContext,
    request_id: RequestId,
    params: ProviderModelCatalogParams,
) -> JSONRPCMessage {
    if let ProviderModelCatalogSource::Remote {
        base_url,
        adapter,
        authentication,
    } = params.source
    {
        if params.provider_id == openai_catalog::PROVIDER_ID {
            return jsonrpc_error(
                request_id,
                JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: "ChatGPT account catalog must use the host source".into(),
                    data: None,
                },
            );
        }
        if (params.provider_id == "opencode-go")
            != matches!(adapter, infinity_model_provider::catalog::CatalogAdapter::OpencodeGo)
            || (params.provider_id == "opencode-go"
                && !matches!(&authentication, CatalogAuthentication::Bearer { .. }))
        {
            return jsonrpc_error(
                request_id,
                JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: "OpenCode Go catalog requires its own adapter and API key".into(),
                    data: None,
                },
            );
        }
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::ACCEPT,
            http::HeaderValue::from_static("application/json"),
        );
        if let CatalogAuthentication::Bearer { env_key } = authentication {
            let prefix: String = params
                .provider_id
                .chars()
                .map(|value| {
                    if value.is_ascii_alphanumeric() {
                        value.to_ascii_uppercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            if env_key != format!("{prefix}_API_KEY")
                || (env_key == "OPENCODE_GO_API_KEY" && params.provider_id != "opencode-go")
            {
                return jsonrpc_error(
                    request_id,
                    JSONRPCErrorError {
                        code: INVALID_PARAMS_ERROR_CODE,
                        message: "Catalog authentication does not belong to this connection".into(),
                        data: None,
                    },
                );
            }
            let env = match settings::load_user_env(&ctx_to_global(ctx)) {
                Ok(env) => env,
                Err(_) => {
                    return jsonrpc_error(
                        request_id,
                        JSONRPCErrorError {
                            code: INTERNAL_ERROR_CODE,
                            message: "Cannot read model connection authentication".into(),
                            data: None,
                        },
                    );
                }
            };
            let Some(key) = env.get(&env_key).filter(|value| !value.trim().is_empty()) else {
                return jsonrpc_error(
                    request_id,
                    JSONRPCErrorError {
                        code: INVALID_PARAMS_ERROR_CODE,
                        message: "Model catalog requires a saved API key".into(),
                        data: None,
                    },
                );
            };
            let Ok(mut authorization) = http::HeaderValue::from_str(&format!("Bearer {key}"))
            else {
                return jsonrpc_error(
                    request_id,
                    JSONRPCErrorError {
                        code: INVALID_PARAMS_ERROR_CODE,
                        message: "Invalid model connection authentication".into(),
                        data: None,
                    },
                );
            };
            authorization.set_sensitive(true);
            headers.insert(http::header::AUTHORIZATION, authorization);
        }
        return match infinity_model_provider::catalog::fetch_model_catalog(
            &ctx.config.http_client_factory(),
            &base_url,
            headers,
            adapter,
        )
        .await
        {
            Ok(models) => jsonrpc_response(
                request_id,
                ProviderModelCatalogResponse {
                    provider_id: params.provider_id,
                    models,
                },
            ),
            Err(error) => jsonrpc_error(
                request_id,
                JSONRPCErrorError {
                    code: INTERNAL_ERROR_CODE,
                    message: error.to_string(),
                    data: None,
                },
            ),
        };
    }

    if params.provider_id != openai_catalog::PROVIDER_ID {
        return jsonrpc_error(
            request_id,
            JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message: format!(
                    "Model catalog for provider `{}` is not host-managed",
                    params.provider_id
                ),
                data: None,
            },
        );
    }

    let Some(manager) = ctx.jsonrpc_state.openai_model_catalog.get() else {
        return jsonrpc_error(
            request_id,
            JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message: "OpenAI model provider is not configured".to_string(),
                data: None,
            },
        );
    };

    let factory = ctx.config.http_client_factory();
    let presets = match params.source {
        ProviderModelCatalogSource::Host => manager
            .list_models(RefreshStrategy::OnlineIfUncached, factory)
            .await,
        ProviderModelCatalogSource::HostRefresh => {
            let Some(presets) = refresh_chatgpt_catalog(manager.as_ref(), factory).await else {
                return catalog_refresh_failed(request_id);
            };
            presets
        }
        ProviderModelCatalogSource::HostCurrent => {
            let Some(models) = manager.refreshed_model_catalog() else {
                return catalog_refresh_failed(request_id);
            };
            manager.build_available_models(models.to_vec())
        }
        ProviderModelCatalogSource::Remote { .. } => unreachable!("远程目录已单独处理"),
    };
    let models = presets
        .into_iter()
        .filter(|model| params.include_hidden || model.show_in_picker)
        .map(super::models::model_from_preset)
        .collect();

    jsonrpc_response(
        request_id,
        ProviderModelCatalogResponse {
            provider_id: params.provider_id,
            models,
        },
    )
}

async fn refresh_chatgpt_catalog(
    manager: &dyn ModelsManager,
    factory: HttpClientFactory,
) -> Option<Vec<ModelPreset>> {
    let updates = manager.model_catalog_updates()?;
    let _ = manager.list_models(RefreshStrategy::Online, factory).await;
    // list_models 即使联网失败也可能返回旧快照。只使用新发布、仍属于当前认证身份的服务端结果。
    if !updates.has_changed().ok()? {
        return None;
    }
    let models = manager.refreshed_model_catalog()?;
    Some(manager.build_available_models(models.to_vec()))
}

#[cfg(test)]
#[path = "model_catalog_refresh_tests.rs"]
mod model_catalog_refresh_tests;

fn catalog_refresh_failed(request_id: RequestId) -> JSONRPCMessage {
    jsonrpc_error(
        request_id,
        JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: "未能获取最新的 ChatGPT 模型目录".to_owned(),
            data: None,
        },
    )
}

fn ctx_to_global(ctx: &JsonRpcContext) -> crate::ui::bridge::GlobalContext {
    crate::ui::bridge::GlobalContext {
        rt_handle: ctx.rt_handle.clone(),
        config: ctx.config.clone(),
        state_db: ctx.state_db.clone(),
        thread_store: ctx.thread_store.clone(),
        thread_manager: ctx.thread_manager.clone(),
        auth_manager: ctx.auth_manager.clone(),
        codex_home: ctx.codex_home.clone(),
        env_vars: ctx.env_vars.clone(),
        instances: ctx.instances.clone(),
        jsonrpc_state: ctx.jsonrpc_state.clone(),
    }
}

/// Lists a directory inside a chosen execution environment.
///
/// `fs/readDirectory` in the app-server protocol always resolves against the local environment, so
/// it cannot serve a directory picker for an SSH or Termux environment. This method takes the
/// environment id the UI already selected and resolves against that environment's filesystem.
///
/// `path` is a plain string rather than an absolute path type because a remote environment may use
/// a different path convention than the process running this code.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtFsReadDirectoryParams {
    /// Environment to read from. Defaults to the local environment.
    #[serde(default)]
    pub environment_id: Option<String>,
    /// Directory to read. Defaults to the environment's own working directory.
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExtFsReadDirectoryEntry {
    file_name: String,
    is_directory: bool,
    is_file: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExtFsReadDirectoryResponse {
    /// Directory that was actually read, so the caller can render a breadcrumb without guessing
    /// how a defaulted or normalized path was resolved.
    path: String,
    /// Parent directory, or `None` at the filesystem root.
    parent: Option<String>,
    entries: Vec<ExtFsReadDirectoryEntry>,
}

pub(super) fn directory_listing(
    path: &codex_utils_path_uri::PathUri,
    entries: Vec<codex_exec_server::ReadDirectoryEntry>,
) -> ExtFsReadDirectoryResponse {
    ExtFsReadDirectoryResponse {
        path: path.inferred_native_path_string(),
        parent: path
            .parent()
            .map(|parent| parent.inferred_native_path_string()),
        entries: entries
            .into_iter()
            .map(|entry| ExtFsReadDirectoryEntry {
                file_name: entry.file_name,
                is_directory: entry.is_directory,
                is_file: entry.is_file,
            })
            .collect(),
    }
}

pub async fn handle_ext_fs_read_directory(
    ctx: &JsonRpcContext,
    request_id: RequestId,
    params: ExtFsReadDirectoryParams,
) -> JSONRPCMessage {
    let environment_manager = ctx.thread_manager.environment_manager();
    let environment = match params.environment_id.as_deref() {
        Some(environment_id) => environment_manager.get_environment(environment_id),
        None => environment_manager.try_local_environment(),
    };
    let Some(environment) = environment else {
        let message = match params.environment_id.as_deref() {
            Some(environment_id) => format!("unknown environment id `{environment_id}`"),
            None => "local environment is not configured".to_string(),
        };
        return jsonrpc_error(
            request_id,
            JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message,
                data: None,
            },
        );
    };

    // An absent path means "wherever this environment starts", which only the environment knows.
    let path_uri = match params.path.as_deref() {
        Some(path) => match LegacyAppPathString::from_string(path).to_inferred_path_uri() {
            Some(path_uri) => path_uri,
            None => {
                return jsonrpc_error(
                    request_id,
                    JSONRPCErrorError {
                        code: INVALID_PARAMS_ERROR_CODE,
                        message: format!("`{path}` is not an absolute path"),
                        data: None,
                    },
                );
            }
        },
        None => match environment.force_info().await {
            Ok(info) => match info.cwd {
                Some(cwd) => cwd,
                None => {
                    return jsonrpc_error(
                        request_id,
                        JSONRPCErrorError {
                            code: INTERNAL_ERROR_CODE,
                            message: "environment does not report a working directory".to_string(),
                            data: None,
                        },
                    );
                }
            },
            Err(error) => {
                return jsonrpc_error(
                    request_id,
                    JSONRPCErrorError {
                        code: INTERNAL_ERROR_CODE,
                        message: format!(
                            "failed to resolve environment working directory: {error}"
                        ),
                        data: None,
                    },
                );
            }
        },
    };

    match environment
        .get_filesystem()
        .read_directory(&path_uri, /*sandbox*/ None)
        .await
    {
        Ok(entries) => jsonrpc_response(request_id, directory_listing(&path_uri, entries)),
        Err(error) => jsonrpc_error(
            request_id,
            JSONRPCErrorError {
                code: INTERNAL_ERROR_CODE,
                message: format!(
                    "failed to read directory `{}`: {error}",
                    path_uri.inferred_native_path_string()
                ),
                data: None,
            },
        ),
    }
}
