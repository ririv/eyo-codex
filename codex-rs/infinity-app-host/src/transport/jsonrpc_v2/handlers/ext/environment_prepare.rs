//! Resolves an explicit environment and workspace before a client submits a turn.

use std::{sync::Arc, time::Duration};

use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, RequestId};
use codex_exec_server::{Environment, LOCAL_ENVIRONMENT_ID};
use codex_protocol::ThreadId;
use codex_thread_store::ReadThreadParams;
use codex_utils_path_uri::{LegacyAppPathString, PathUri};
use infinity_execution_environments::PlatformProviders;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::environment_check::probe;
use super::methods::{ExtFsReadDirectoryResponse, directory_listing};
use crate::transport::jsonrpc_v2::{
    INVALID_REQUEST_ERROR_CODE, JsonRpcContext, execution_approval, jsonrpc_error, jsonrpc_response,
};

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum Target {
    Local {
        workspace: Workspace,
    },
    LocalStandalone,
    LocalThread {
        thread_id: ThreadId,
    },
    Ssh {
        environment_id: String,
        workspace: Workspace,
    },
    PlatformProvider {
        environment_id: String,
        provider_id: String,
        workspace: Workspace,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(super) enum Workspace {
    Default,
    Path { path: String },
    Browse { path: Option<String> },
}

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Outcome {
    Ready {
        environment_id: String,
        cwd: String,
        runtime_workspace_roots: [String; 1],
    },
    Directory {
        environment_id: String,
        listing: ExtFsReadDirectoryResponse,
    },
    NeedsSshCredentials,
    Unavailable {
        reason: String,
    },
    DirectoryUnavailable {
        path: String,
        reason: String,
    },
}

pub(super) async fn handle(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection_id: u64,
    target: Target,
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
    let result = prepare(ctx, target)
        .await
        .unwrap_or_else(|reason| Outcome::Unavailable { reason });
    jsonrpc_response(id, result)
}

async fn prepare(ctx: &JsonRpcContext, target: Target) -> Result<Outcome, String> {
    let manager = ctx.thread_manager.environment_manager();
    match target {
        Target::Local { workspace } => {
            let environment = manager
                .try_local_environment()
                .ok_or_else(|| "本机执行环境不可用".to_owned())?;
            prepare_local(&environment, &ctx.codex_home, workspace).await
        }
        Target::LocalStandalone => {
            let environment = manager
                .try_local_environment()
                .ok_or_else(|| "本机执行环境不可用".to_owned())?;
            if cfg!(target_os = "android") || !environment.supports_process_execution() {
                let path = crate::domain::workspace::create_standalone_workspace(&ctx.codex_home)
                    .await
                    .map_err(|error| format!("无法创建独立会话工作目录：{error}"))?;
                let cwd =
                    PathUri::from_host_native_path(path).map_err(|error| error.to_string())?;
                Ok(ready_workspace(LOCAL_ENVIRONMENT_ID.to_owned(), cwd))
            } else {
                prepare_local(&environment, &ctx.codex_home, Workspace::Default).await
            }
        }
        Target::LocalThread { thread_id } => {
            manager
                .try_local_environment()
                .ok_or_else(|| "本机执行环境不可用".to_owned())?;
            let cwd = read_local_thread_cwd(ctx, thread_id).await?;
            Ok(ready_workspace(LOCAL_ENVIRONMENT_ID.to_owned(), cwd))
        }
        Target::Ssh {
            environment_id,
            workspace,
        } => {
            let profile_id = environment_id
                .strip_prefix("ssh:")
                .and_then(|id| Uuid::parse_str(id).ok())
                .filter(|id| format!("ssh:{id}") == environment_id)
                .ok_or_else(|| "SSH 执行环境标识无效".to_owned())?;
            if let Some(environment) = manager.get_environment(&environment_id)
                && let Ok(info) = probe(&environment).await
            {
                return finish(&environment, environment_id, workspace, info.cwd).await;
            }
            let store = ctx.jsonrpc_state.execution_catalog.ssh_store();
            let home = ctx.codex_home.clone();
            tokio::task::spawn_blocking(move || store.profile(&home, profile_id))
                .await
                .map_err(|err| err.to_string())?
                .map_err(|err| err.to_string())?;
            Ok(Outcome::NeedsSshCredentials)
        }
        Target::PlatformProvider {
            environment_id,
            provider_id,
            workspace,
        } => {
            let (environment, info_cwd) = {
                // 同一宿主的准备请求串行进入平台连接，避免重复启动 Provider。
                let _guard = ctx.jsonrpc_state.platform_environment_prepare.lock().await;
                let providers = ctx
                    .jsonrpc_state
                    .execution_catalog
                    .platform_providers()
                    .await
                    .map_err(|err| err.to_string())?;
                if !matches!(providers, PlatformProviders::Available { providers }
                    if providers.iter().any(|provider| provider.id == provider_id
                        && provider.environment_id == environment_id))
                {
                    return Err("平台执行环境不可用或标识已变更".to_owned());
                }
                match manager.get_environment(&environment_id) {
                    Some(environment) => match probe(&environment).await {
                        Ok(info) => (environment, info.cwd),
                        Err(_) => reconnect_platform(ctx, provider_id, &environment_id).await?,
                    },
                    None => reconnect_platform(ctx, provider_id, &environment_id).await?,
                }
            };
            finish(&environment, environment_id, workspace, info_cwd).await
        }
    }
}

async fn reconnect_platform(
    ctx: &JsonRpcContext,
    provider_id: String,
    environment_id: &str,
) -> Result<(Arc<Environment>, Option<PathUri>), String> {
    execution_approval::connect_platform(&ctx.jsonrpc_state, provider_id).await?;
    let environment = ctx
        .thread_manager
        .environment_manager()
        .get_environment(environment_id)
        .ok_or_else(|| "平台未注册选定的执行环境".to_owned())?;
    let info = probe(&environment).await?;
    Ok((environment, info.cwd))
}

async fn prepare_local(
    environment: &Environment,
    codex_home: &std::path::Path,
    workspace: Workspace,
) -> Result<Outcome, String> {
    let default_cwd = if matches!(
        workspace,
        Workspace::Default | Workspace::Browse { path: None }
    ) {
        if environment.supports_process_execution() {
            let info = tokio::time::timeout(Duration::from_secs(10), environment.force_info())
                .await
                .map_err(|_| "读取本机工作目录超时".to_owned())?
                .map_err(|err| err.to_string())?;
            info.cwd
        } else {
            let path = crate::domain::workspace::get_or_create_default_workspace(codex_home)
                .map_err(|err| format!("读取应用工作目录失败：{err}"))?;
            Some(PathUri::from_host_native_path(path).map_err(|err| err.to_string())?)
        }
    } else {
        None
    };
    finish(
        environment,
        LOCAL_ENVIRONMENT_ID.to_owned(),
        workspace,
        default_cwd,
    )
    .await
}

async fn read_local_thread_cwd(
    ctx: &JsonRpcContext,
    thread_id: ThreadId,
) -> Result<PathUri, String> {
    if let Ok(thread) = ctx.thread_manager.get_thread(thread_id).await {
        let snapshot = thread.config_snapshot().await;
        return Ok(snapshot
            .environment_selections()
            .iter()
            .find(|selection| selection.environment_id == LOCAL_ENVIRONMENT_ID)
            .map_or_else(
                || PathUri::from_abs_path(snapshot.cwd()),
                |selection| selection.cwd.clone(),
            ));
    }
    let stored = ctx
        .thread_store
        .read_thread(ReadThreadParams {
            thread_id,
            include_archived: true,
            include_history: false,
        })
        .await
        .map_err(|err| err.to_string())?;
    PathUri::from_host_native_path(stored.cwd).map_err(|err| err.to_string())
}

async fn finish(
    environment: &Environment,
    environment_id: String,
    workspace: Workspace,
    default_cwd: Option<PathUri>,
) -> Result<Outcome, String> {
    let use_case = if matches!(workspace, Workspace::Browse { .. }) {
        DirectoryUse::Browse
    } else {
        DirectoryUse::Turn
    };
    let cwd = match workspace {
        Workspace::Default | Workspace::Browse { path: None } => {
            default_cwd.ok_or_else(|| "执行环境未返回工作目录".to_owned())?
        }
        Workspace::Path { path } | Workspace::Browse { path: Some(path) } => {
            let Some(cwd) = LegacyAppPathString::from_string(&path).to_inferred_path_uri() else {
                return Ok(Outcome::DirectoryUnavailable {
                    path,
                    reason: "工作目录必须使用目标环境的绝对路径".to_owned(),
                });
            };
            cwd
        }
    };
    Ok(match use_case {
        // 发送保留选定路径，不枚举目录；路径删除或权限变化由实际访问该路径的工具报告。
        DirectoryUse::Turn => ready_workspace(environment_id, cwd),
        DirectoryUse::Browse => browse_workspace(environment, environment_id, cwd).await,
    })
}

enum DirectoryUse {
    Turn,
    Browse,
}

fn ready_workspace(environment_id: String, cwd: PathUri) -> Outcome {
    let cwd = cwd.inferred_native_path_string();
    Outcome::Ready {
        environment_id,
        runtime_workspace_roots: [cwd.clone()],
        cwd,
    }
}

async fn browse_workspace(
    environment: &Environment,
    environment_id: String,
    path: PathUri,
) -> Outcome {
    let filesystem = environment.get_filesystem();
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        filesystem.read_directory(&path, /*sandbox*/ None),
    )
    .await;
    let cwd = path.inferred_native_path_string();
    let reason = match result {
        Ok(Ok(entries)) => {
            return Outcome::Directory {
                environment_id,
                listing: directory_listing(&path, entries),
            };
        }
        Ok(Err(err)) => err.to_string(),
        Err(_) => "读取工作目录超时".to_owned(),
    };
    Outcome::DirectoryUnavailable { path: cwd, reason }
}
