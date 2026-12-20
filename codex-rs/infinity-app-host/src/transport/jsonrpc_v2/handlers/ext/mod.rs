use crate::transport::jsonrpc_v2::INVALID_REQUEST_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::METHOD_NOT_FOUND_ERROR_CODE;
use crate::transport::jsonrpc_v2::jsonrpc_error;
use crate::transport::jsonrpc_v2::jsonrpc_response;
use crate::transport::jsonrpc_v2::model_selection;
use crate::transport::jsonrpc_v2::parse_params;
use crate::transport::jsonrpc_v2::remote_preview;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::JSONRPCMessage;
use codex_app_server_protocol::JSONRPCRequest;

mod environment_check;
mod environment_prepare;
mod execution_approval;
mod execution_catalog;
mod interactions;
mod mcp_registry;
mod methods;
mod model_connections;
mod models;
mod plugin_marketplace;
mod plugin_package;
mod plugin_package_features;
mod plugin_package_manifest;
mod plugin_package_ui;
mod site_icon;
mod ssh;
mod tool_call;
pub(crate) mod turn_environment;

pub async fn dispatch(
    ctx: &JsonRpcContext,
    request: JSONRPCRequest,
    connection_id: u64,
) -> JSONRPCMessage {
    let request_id = request.id.clone();
    match request.method.as_str() {
        "ext/remoteFilePreview/open" | "ext/remoteFilePreview/close"
            if !ctx.jsonrpc_state.initialized(connection_id) =>
        {
            jsonrpc_error(
                request_id,
                JSONRPCErrorError {
                    code: INVALID_REQUEST_ERROR_CODE,
                    message: "连接尚未初始化".to_owned(),
                    data: None,
                },
            )
        }
        "ext/remoteFilePreview/open" => match parse_params(request.params) {
            Ok(params) => remote_preview::open(ctx, request_id, connection_id, params).await,
            Err(error) => jsonrpc_error(request_id, error),
        },
        "ext/remoteFilePreview/close" => match parse_params(request.params) {
            Ok(params) => remote_preview::close(ctx, request_id, connection_id, params),
            Err(error) => jsonrpc_error(request_id, error),
        },
        "ext/appUiTools/register" => {
            use super::super::app_ui_tools::RegisterParams;
            match parse_params::<RegisterParams>(request.params).and_then(|params| {
                ctx.jsonrpc_state
                    .app_ui_tools
                    .register(&ctx.jsonrpc_state, connection_id, params)
            }) {
                Ok(()) => jsonrpc_response(request_id, ()),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/client/attach" => {
            match parse_params::<codex_app_server_protocol::InitializeParams>(request.params) {
                Ok(params) => {
                    ctx.jsonrpc_state
                        .upstream
                        .attach(connection_id, request_id, params)
                        .await
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/interaction/restore" => {
            match parse_params::<interactions::RestoreParams>(request.params) {
                Ok(params) => interactions::restore(ctx, request_id, connection_id, params),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/interaction/check" => match parse_params::<interactions::Params>(request.params) {
            Ok(params) => interactions::handle(ctx, request_id, connection_id, params),
            Err(error) => jsonrpc_error(request_id, error),
        },
        "ext/executionEnvironment/prepare" => {
            match parse_params::<environment_prepare::Target>(request.params) {
                Ok(params) => {
                    environment_prepare::handle(ctx, request_id, connection_id, params).await
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/ssh/storage" => {
            match parse_params::<infinity_execution_environments::ssh::Request>(request.params) {
                Ok(params) => ssh::handle(ctx, request_id, connection_id, params).await,
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/ssh/verifyHost" => {
            match parse_params::<infinity_execution_environments::actions::VerifyHostParams>(
                request.params,
            ) {
                Ok(params) => ssh::verify_host(ctx, request_id, connection_id, params).await,
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/ssh/connectConfigured" => {
            match parse_params::<infinity_execution_environments::actions::ConnectConfiguredSshParams>(
                request.params,
            ) {
                Ok(params) => ssh::connect_configured(ctx, request_id, connection_id, params).await,
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/ssh/connect" => {
            match parse_params::<infinity_execution_environments::actions::ConnectSavedSshParams>(
                request.params,
            ) {
                Ok(params) => ssh::connect(ctx, request_id, connection_id, params).await,
                // 解析错误不输出原始参数，凭据只用于 SSH 认证。
                Err(_) => jsonrpc_error(
                    request_id,
                    JSONRPCErrorError {
                        code: super::super::INVALID_PARAMS_ERROR_CODE,
                        message: "SSH 连接参数无效".to_owned(),
                        data: None,
                    },
                ),
            }
        }
        "ext/executionEnvironment/platformProviders" => {
            execution_catalog::platform_providers(ctx, request_id, connection_id).await
        }
        "ext/executionEnvironment/approval" => {
            match parse_params::<execution_approval::Request>(request.params) {
                Ok(params) => {
                    execution_approval::handle(ctx, request_id, connection_id, params).await
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/executionEnvironment/nativeConnect" => {
            match parse_params::<execution_approval::NativeReply>(request.params) {
                Ok(params) => execution_approval::native(ctx, request_id, connection_id, params),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/loadUserEnv" => methods::handle_load_user_env(ctx, request_id).await,
        "ext/openAiAuth/status" => methods::handle_openai_credential_status(ctx, request_id),
        "ext/modelConnection/save" => {
            match parse_params::<
                infinity_model_provider::connection_settings::ModelConnectionSettings,
            >(request.params)
            {
                Ok(params) => model_connections::save(ctx, request_id, connection_id, params).await,
                // 反序列化错误可能包含输入值，模型连接表单携带密钥，不能回显。
                Err(_) => model_connections::invalid_form(request_id, "模型连接参数无效"),
            }
        }
        "ext/modelCatalog/list" => {
            match parse_params::<methods::ProviderModelCatalogParams>(request.params) {
                Ok(params) => methods::handle_provider_model_catalog(ctx, request_id, params).await,
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/modelConnection/remove" => {
            match parse_params::<model_connections::RemoveParams>(request.params) {
                Ok(params) => {
                    model_connections::remove(ctx, request_id, connection_id, params).await
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/thread/selectModel" => {
            match parse_params::<model_selection::Selection>(request.params) {
                Ok(params) => {
                    model_selection::select(
                        ctx.jsonrpc_state.clone(),
                        request_id,
                        connection_id,
                        params,
                    )
                    .await
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/thread/modelContext" => {
            match parse_params::<model_selection::ContextParams>(request.params) {
                Ok(params) => {
                    model_selection::read(&ctx.jsonrpc_state, request_id, params.thread_id).await
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/pluginPackage/review" | "ext/pluginPackage/install" | "ext/pluginPackage/inspect"
        | "ext/pluginMarketplace/sources" | "ext/pluginMarketplace/page"
        | "ext/pluginMarketplace/syncStatus" | "ext/pluginMarketplace/retrySync"
            if !ctx.jsonrpc_state.initialized(connection_id) =>
        {
            jsonrpc_error(request_id, plugin_package::invalid("连接尚未初始化"))
        }
        "ext/pluginPackage/review" => match parse_params(request.params) {
            Ok(params) => plugin_package::review(request_id, params).await,
            Err(error) => jsonrpc_error(request_id, error),
        },
        "ext/pluginPackage/install" => match parse_params(request.params) {
            Ok(params) => plugin_package::install(ctx, request_id, connection_id, params).await,
            Err(error) => jsonrpc_error(request_id, error),
        },
        "ext/pluginPackage/inspect" => match parse_params(request.params) {
            Ok(params) => plugin_package_ui::installed(ctx, request_id, params).await,
            Err(error) => jsonrpc_error(request_id, error),
        },
        "ext/pluginMarketplace/syncStatus" => {
            jsonrpc_response(request_id, plugin_marketplace::sync_status())
        }
        "ext/pluginMarketplace/retrySync" => match plugin_marketplace::retry_sync(ctx).await {
            Ok(result) => jsonrpc_response(request_id, result),
            Err(error) => jsonrpc_error(request_id, error),
        },
        "ext/pluginMarketplace/sources" => match plugin_marketplace::sources(ctx).await {
            Ok(result) => jsonrpc_response(request_id, result),
            Err(error) => jsonrpc_error(request_id, error),
        },
        "ext/pluginMarketplace/page" => match parse_params(request.params) {
            Ok(params) => match plugin_marketplace::page(ctx, params).await {
                Ok(result) => jsonrpc_response(request_id, result),
                Err(error) => jsonrpc_error(request_id, error),
            },
            Err(error) => jsonrpc_error(request_id, error),
        },
        "ext/fs/readDirectory" => {
            match parse_params::<methods::ExtFsReadDirectoryParams>(request.params) {
                Ok(params) => methods::handle_ext_fs_read_directory(ctx, request_id, params).await,
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/toolCall/readWebSearch" => {
            match parse_params::<tool_call::Params>(request.params) {
                Ok(params) => tool_call::read_web_search(ctx, connection_id, request_id, params).await,
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/webSearch/siteIcon" => {
            if !ctx.jsonrpc_state.initialized(connection_id) {
                return jsonrpc_error(
                    request_id,
                    JSONRPCErrorError {
                        code: INVALID_REQUEST_ERROR_CODE,
                        message: "Not initialized".to_owned(),
                        data: None,
                    },
                );
            }
            match parse_params::<site_icon::Params>(request.params) {
                Ok(params) => jsonrpc_response(request_id, site_icon::load(params).await),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        "ext/mcpRegistry/list" => {
            if !ctx.jsonrpc_state.initialized(connection_id) {
                return jsonrpc_error(
                    request_id,
                    JSONRPCErrorError {
                        code: INVALID_REQUEST_ERROR_CODE,
                        message: "连接尚未初始化".to_owned(),
                        data: None,
                    },
                );
            }
            match parse_params::<mcp_registry::Params>(request.params) {
                Ok(params) => match mcp_registry::list(params).await {
                    Ok(result) => jsonrpc_response(request_id, result),
                    Err(error) => jsonrpc_error(request_id, error),
                },
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        _ => jsonrpc_error(
            request_id,
            JSONRPCErrorError {
                code: METHOD_NOT_FOUND_ERROR_CODE,
                message: format!("Method not supported: {}", request.method),
                data: None,
            },
        ),
    }
}
