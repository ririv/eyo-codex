//! Projects supply one execution environment and its workspace roots for future turns.

use std::sync::Weak;

use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, JSONRPCRequest};
use codex_core::{CodexThread, CodexThreadSettingsOverrides, StateDbHandle};
use codex_exec_server::LOCAL_ENVIRONMENT_ID;
use codex_extension_api::{
    ExtensionFuture, ThreadIdleCause, ThreadLifecycleContributor, ThreadReadyInput,
};
use codex_protocol::ThreadId;
use codex_protocol::protocol::{
    AgentStatus, EnvironmentConfigState, TurnEnvironmentRequest, TurnEnvironmentRequests,
};
use codex_thread_store::{StoredProject, ThreadStore};
use serde_json::{Value, json};

use super::{INVALID_REQUEST_ERROR_CODE, JsonRpcContext, JsonRpcState, jsonrpc_error};
use crate::domain::thread_workspaces::ThreadWorkspaces;

const ENVIRONMENT: &str = "infinity.environmentId";
const DEFAULT_ROOT: &str = "infinity.defaultRoot";

// 仅转换持久化的旧项目标识；新 RPC 与模型工具不接受旧执行器 ID。
fn saved_environment_id(id: String) -> String {
    if id == "android:termux" {
        return "local:termux".to_owned();
    }
    if let Some(runtime) = id.strip_prefix("android:runtime:") {
        return format!("local:runtime:{runtime}");
    }
    id
}

pub(crate) fn error(reason: impl std::fmt::Display) -> JSONRPCErrorError {
    JSONRPCErrorError {
        code: INVALID_REQUEST_ERROR_CODE,
        message: reason.to_string(),
        data: None,
    }
}

pub(crate) fn busy_error() -> JSONRPCErrorError {
    error("正在修改项目目录，请稍后再试")
}

fn stored_workspace(project: StoredProject) -> anyhow::Result<ThreadWorkspaces> {
    fn required(project: &StoredProject, key: &str) -> anyhow::Result<String> {
        project
            .metadata
            .get(key)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("项目未配置执行目录"))
    }
    let env = required(&project, ENVIRONMENT)?;
    let cwd = required(&project, DEFAULT_ROOT)?;
    ThreadWorkspaces::from_paths(
        saved_environment_id(env),
        cwd,
        project.roots.into_iter().map(|item| item.path).collect(),
    )
    .map_err(anyhow::Error::msg)
}

async fn workspace(store: &dyn ThreadStore, project_id: &str) -> anyhow::Result<ThreadWorkspaces> {
    let project = store
        .read_project(project_id.to_owned())
        .await?
        .ok_or_else(|| anyhow::anyhow!("项目已不存在"))?;
    stored_workspace(project)
}

pub(crate) async fn thread_project(
    store: &dyn ThreadStore,
    state_db: Option<&StateDbHandle>,
    thread_id: ThreadId,
) -> anyhow::Result<Option<String>> {
    // 新线程在第一轮写入前只有暂存的项目归属；先读暂存，避免刚落盘时漏掉它。
    if let Some(project_id) = store
        .read_pending_thread_metadata(thread_id)
        .await?
        .and_then(|patch| patch.project_id)
    {
        return Ok(project_id);
    }
    let Some(db) = state_db else { return Ok(None) };
    Ok(db
        .get_thread(thread_id)
        .await?
        .and_then(|thread| thread.project_id))
}

fn assign(
    request: &mut JSONRPCRequest,
    workspace: &ThreadWorkspaces,
) -> Result<(), JSONRPCErrorError> {
    let params = request
        .params
        .as_mut()
        .and_then(Value::as_object_mut)
        .ok_or_else(|| error("执行请求格式无效"))?;
    if let Some(environments) = params.get("environments").filter(|value| !value.is_null()) {
        let [target] = environments.as_array().map(Vec::as_slice).unwrap_or(&[]) else {
            return Err(error("项目会话必须使用项目的执行环境"));
        };
        if target.get("environmentId").and_then(Value::as_str) != Some(&workspace.environment_id) {
            return Err(error("项目的执行环境与当前选择不一致"));
        }
    }
    let cwd = workspace.cwd.inferred_native_path_string();
    if workspace.environment_id == LOCAL_ENVIRONMENT_ID {
        if request.method == "thread/start" {
            params.insert("cwd".into(), json!(cwd));
        }
    } else {
        params.remove("cwd");
    }
    params.insert("environments".into(), json!([{
        "environmentId": workspace.environment_id,
        "cwd": cwd,
        "runtimeWorkspaceRoots": workspace.roots.iter().map(|root| root.inferred_native_path_string()).collect::<Vec<_>>(),
    }]));
    Ok(())
}

pub(crate) async fn prepare_request(
    ctx: &JsonRpcContext,
    request: &mut JSONRPCRequest,
    thread_id: Option<ThreadId>,
) -> Result<(), JSONRPCErrorError> {
    let project_id = if request.method == "thread/start" {
        request
            .params
            .as_ref()
            .and_then(|p| p.get("projectId"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    } else if let Some(id) = thread_id {
        thread_project(ctx.thread_store.as_ref(), ctx.state_db.as_ref(), id)
            .await
            .map_err(error)?
    } else {
        None
    };
    let Some(project_id) = project_id else {
        return Ok(());
    };
    let workspace = workspace(ctx.thread_store.as_ref(), &project_id)
        .await
        .map_err(error)?;
    if matches!(request.method.as_str(), "turn/start" | "thread/start") {
        if ctx
            .thread_manager
            .environment_manager()
            .get_environment(&workspace.environment_id)
            .is_none()
        {
            return Err(error("项目的执行环境尚未连接"));
        }
        assign(request, &workspace)?;
    } else if let Some(id) = thread_id {
        let thread = ctx.thread_manager.get_thread(id).await.map_err(error)?;
        apply(&thread, &workspace).await.map_err(error)?;
    }
    Ok(())
}

/// 串行提交项目目录，并在允许排队消息启动前更新已加载成员的下一轮配置。
pub(crate) async fn update(
    ctx: &JsonRpcContext,
    connection: u64,
    request: JSONRPCRequest,
) -> JSONRPCMessage {
    let id = request.id.clone();
    let result = async {
        let changed = workspace_update(ctx, request.params.as_ref()).await?;
        let mut members = Vec::new();
        if let Some((project_id, _)) = &changed {
            for thread_id in ctx.thread_manager.list_thread_ids().await {
                if thread_project(ctx.thread_store.as_ref(), ctx.state_db.as_ref(), thread_id)
                    .await
                    .map_err(error)?
                    .as_ref()
                    != Some(project_id)
                {
                    continue;
                }
                let edit = ctx
                    .jsonrpc_state
                    .workspace_admission
                    .try_edit(thread_id)
                    .ok_or_else(busy_error)?;
                let thread = ctx
                    .thread_manager
                    .get_thread(thread_id)
                    .await
                    .map_err(error)?;
                members.push((thread_id, thread, edit));
            }
        }
        let reply = ctx
            .jsonrpc_state
            .upstream
            .request(connection, request)
            .await;
        let mut first_failure = None;
        if let (JSONRPCMessage::Response(_), Some((_, workspace))) = (&reply, changed) {
            for (thread_id, thread, _) in &members {
                let restored = async {
                    apply(thread, &workspace).await?;
                    super::local_execution::refresh_thread(
                        &ctx.jsonrpc_state,
                        &ctx.thread_manager.environment_manager(),
                        thread,
                    )
                    .await
                    .map_err(anyhow::Error::msg)
                }
                .await;
                let failure = restored.err().map(|error| {
                    log::error!("应用项目目录失败：{error}");
                    format!("项目已保存，但无法更新会话的执行目录：{error}")
                });
                ctx.jsonrpc_state
                    .workspace_admission
                    .record_restore(*thread_id, failure.clone());
                if let Some(failure) = failure {
                    first_failure.get_or_insert(failure);
                }
            }
        }
        // 目录操作拦住的空闲处理只有在释放写许可后才能重试。
        let ready = members
            .into_iter()
            .filter_map(|(id, thread, _edit)| {
                ctx.jsonrpc_state
                    .workspace_admission
                    .restore_error(id)
                    .is_none()
                    .then_some(thread)
            })
            .collect::<Vec<_>>();
        if !ready.is_empty() {
            tokio::spawn(async move {
                for thread in ready {
                    if !matches!(thread.agent_status().await, AgentStatus::Interrupted) {
                        thread
                            .emit_thread_idle_lifecycle_if_idle(ThreadIdleCause::Completed)
                            .await;
                    }
                }
            });
        }
        if let Some(failure) = first_failure {
            return Err(error(failure));
        }
        Ok(reply)
    }
    .await;
    result.unwrap_or_else(|error| jsonrpc_error(id, error))
}

async fn workspace_update(
    ctx: &JsonRpcContext,
    params: Option<&Value>,
) -> Result<Option<(String, ThreadWorkspaces)>, JSONRPCErrorError> {
    let Some(params) = params else {
        return Ok(None);
    };
    let Some(project_id) = params.get("projectId").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Some(mut project) = ctx
        .thread_store
        .read_project(project_id.to_owned())
        .await
        .map_err(error)?
    else {
        return Ok(None);
    };
    if !project.metadata.contains_key(ENVIRONMENT) {
        return Ok(None);
    }
    let before = stored_workspace(project.clone()).map_err(error)?;
    if let Some(roots) = params.get("roots").filter(|value| !value.is_null()) {
        let paths = roots
            .as_array()
            .ok_or_else(|| error("项目目录列表格式无效"))?;
        project.roots = paths
            .iter()
            .map(|root| -> Result<_, JSONRPCErrorError> {
                let path = root
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| error("项目目录路径无效"))?;
                Ok(codex_thread_store::StoredProjectRoot {
                    path: path.to_owned(),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
    }
    if let Some(metadata) = params.get("metadata").filter(|value| !value.is_null()) {
        project.metadata = serde_json::from_value(metadata.clone()).map_err(error)?;
    }
    let after = stored_workspace(project).map_err(error)?;
    if after.environment_id != before.environment_id {
        return Err(error("不能更改项目的执行环境"));
    }
    Ok((before != after).then(|| (project_id.to_owned(), after)))
}

async fn apply(thread: &CodexThread, workspace: &ThreadWorkspaces) -> anyhow::Result<()> {
    let snapshot = thread.config_snapshot().await;
    if matches!(snapshot.environment_selections(), [selection]
        if selection.environment_id == workspace.environment_id
            && selection.cwd == workspace.cwd && selection.workspace_roots == workspace.roots)
    {
        return Ok(());
    }
    let legacy_cwd = if workspace.environment_id == LOCAL_ENVIRONMENT_ID {
        workspace.cwd.to_abs_path()?
    } else {
        snapshot.cwd().clone()
    };
    let config = snapshot
        .environment_selections()
        .iter()
        .find(|selection| selection.environment_id == workspace.environment_id)
        .map_or(EnvironmentConfigState::FromThread, |selection| {
            selection.config.clone()
        });
    thread
        .restore_thread_settings(CodexThreadSettingsOverrides {
            environments: Some(TurnEnvironmentRequests::new(
                legacy_cwd,
                vec![TurnEnvironmentRequest {
                    environment_id: workspace.environment_id.clone(),
                    cwd: workspace.cwd.clone(),
                    workspace_roots: workspace.roots.clone(),
                    config,
                }],
            )),
            ..Default::default()
        })
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))
}

pub(crate) struct RestoreOnReady(pub(crate) Weak<JsonRpcState>);

impl ThreadLifecycleContributor<codex_core::config::Config> for RestoreOnReady {
    fn on_thread_ready<'a>(
        &'a self,
        input: ThreadReadyInput<'a, codex_core::config::Config>,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            let Ok(id) = ThreadId::from_string(input.thread_store.level_id()) else {
                return;
            };
            let Some(state) = self.0.upgrade() else {
                return;
            };
            let result: anyhow::Result<()> = async {
                let manager = state
                    .execution_thread_manager
                    .get()
                    .and_then(Weak::upgrade)
                    .ok_or_else(|| anyhow::anyhow!("线程管理器未就绪"))?;
                let thread = manager.get_thread(id).await?;
                let db = thread.state_db();
                let store = state
                    .project_store
                    .get()
                    .ok_or_else(|| anyhow::anyhow!("项目存储未就绪"))?;
                if let Some(project_id) = thread_project(store.as_ref(), db.as_ref(), id).await? {
                    let workspace = workspace(store.as_ref(), &project_id).await?;
                    apply(&thread, &workspace).await?;
                }
                super::local_execution::refresh_thread(
                    &state,
                    &manager.environment_manager(),
                    &thread,
                )
                .await
                .map_err(anyhow::Error::msg)
            }
            .await;
            state.workspace_admission.record_restore(
                id,
                result.err().map(|error| {
                    log::error!("恢复项目工作目录失败：{error}");
                    format!("无法恢复项目工作目录：{error}")
                }),
            );
        })
    }
}
