//! Android's authorized system shell as a normal on-device command environment.

use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use codex_core::ThreadManager;
use codex_exec_server::{
    ComposedRemoteEnvironment, ExecBackend, ExecBackendFuture, ExecParams, ExecProcess,
    ExecServerError, ShellInfo, StartedExecProcess,
};
use codex_protocol::ThreadId;
use codex_sandboxing::SandboxType;
use codex_utils_path_uri::PathUri;
use infinity_execution_environments::Catalog;

use super::platform_command_environment::{
    PlatformCommandProcess, command_only_environment, validate_exec_params,
};
use super::platform_command_transport::{
    PlatformCommandCallback, PlatformCommandPollOutcome, PlatformCommandPollRequest,
    PlatformCommandReleaseOutcome, PlatformCommandRequest, PlatformCommandStartOutcome,
    PlatformProcessControl, poll_platform_command,
};
use crate::transport::jsonrpc_v2::local_execution;

pub(crate) const ID: &str = "local:android-shell";

#[derive(Debug, uniffi::Enum)]
pub enum AndroidShellControlOutcome {
    Done,
    Failed { message: String },
}

#[uniffi::export(callback_interface)]
pub trait AndroidShellCallback: Send + Sync {
    fn available(&self) -> bool;
    fn start(&self, request: PlatformCommandRequest) -> PlatformCommandStartOutcome;
    fn poll(&self, request: PlatformCommandPollRequest) -> PlatformCommandPollOutcome;
    fn terminate(&self, process_id: String) -> AndroidShellControlOutcome;
    fn release(&self, process_id: String) -> PlatformCommandReleaseOutcome;
}

pub(crate) fn environment(
    callback: Arc<dyn AndroidShellCallback>,
    manager: &Arc<ThreadManager>,
    catalog: Arc<Catalog>,
) -> Result<ComposedRemoteEnvironment, ExecServerError> {
    let cwd = PathUri::from_host_native_path("/")
        .map_err(|error| ExecServerError::Protocol(error.to_string()))?;
    Ok(command_only_environment(
        cwd,
        ShellInfo {
            name: "sh".into(),
            path: "/system/bin/sh".into(),
        },
        Arc::new(Executor {
            manager: Arc::downgrade(manager),
            catalog,
            dispatch: Arc::new(Dispatch(callback)),
        }),
    ))
}

async fn require_on_device_turn(
    manager: &ThreadManager,
    catalog: &Catalog,
    thread_id: ThreadId,
) -> Result<(), String> {
    let thread = manager
        .get_thread(thread_id)
        .await
        .map_err(|err| err.to_string())?;
    let turn_id = thread
        .current_turn_id()
        .await
        .ok_or_else(|| "Android Shell 需要正在运行的本机轮次".to_owned())?;
    let providers = local_execution::platform_ids(catalog).await?;
    let selections = thread
        .current_turn_environment_selections(&turn_id)
        .await
        .ok_or_else(|| "发起 Android Shell 调用的轮次已经结束".to_owned())?;
    if selections.is_empty()
        || selections.iter().any(|selection| {
            !local_execution::is_same_device(&selection.environment_id, &providers)
        })
    {
        return Err("Android Shell 只能在本机轮次中使用".into());
    }
    Ok(())
}

struct Executor {
    manager: Weak<ThreadManager>,
    catalog: Arc<Catalog>,
    dispatch: Arc<Dispatch>,
}

impl ExecBackend for Executor {
    fn start(&self, params: ExecParams) -> ExecBackendFuture<'_> {
        Box::pin(async move {
            validate_exec_params(&params)?;
            let protocol = ExecServerError::Protocol;
            let thread_id = params
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.thread_id)
                .ok_or_else(|| protocol("Android Shell 需要会话归属".into()))?;
            let manager = self
                .manager
                .upgrade()
                .ok_or_else(|| protocol("执行环境宿主已关闭".into()))?;
            require_on_device_turn(&manager, &self.catalog, thread_id)
                .await
                .map_err(protocol)?;
            // 不向手机系统 Shell 注入 Infinity 应用环境。
            let request = PlatformCommandRequest {
                process_id: params.process_id.to_string(),
                thread_id: Some(thread_id.to_string()),
                argv: params.argv,
                cwd: params.cwd.inferred_native_path_string(),
                environment: HashMap::new(),
            };
            let process = Arc::new(
                PlatformCommandProcess::new(params.process_id).with_control(self.dispatch.clone()),
            );
            let poll_id = process.process_id().to_string();
            let poll_process = process.clone();
            let dispatch = self.dispatch.clone();
            let (ready, started) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let launch = tokio::task::spawn_blocking({
                    let dispatch = dispatch.clone();
                    move || dispatch.0.start(request)
                })
                .await;
                match launch {
                    Ok(PlatformCommandStartOutcome::Started) => {}
                    Ok(PlatformCommandStartOutcome::Failed { message }) => {
                        let _ = ready.send(Err(message));
                        return;
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error.to_string()));
                        return;
                    }
                }
                if ready.send(Ok(())).is_err() {
                    // 命令启动时原调用已取消，不留下无人持有的进程。
                    let _ = tokio::task::spawn_blocking(move || dispatch.0.release(poll_id)).await;
                    return;
                }
                poll_platform_command(dispatch, poll_id, poll_process).await;
            });
            started
                .await
                .map_err(|err| protocol(err.to_string()))?
                .map_err(protocol)?;
            Ok(StartedExecProcess {
                process,
                sandbox_type: Some(SandboxType::None),
            })
        })
    }
}

struct Dispatch(Arc<dyn AndroidShellCallback>);

impl PlatformCommandCallback for Dispatch {
    fn start(&self, request: PlatformCommandRequest) -> PlatformCommandStartOutcome {
        self.0.start(request)
    }

    fn poll(&self, request: PlatformCommandPollRequest) -> PlatformCommandPollOutcome {
        self.0.poll(request)
    }

    fn release(&self, process_id: String) -> PlatformCommandReleaseOutcome {
        self.0.release(process_id)
    }
}

impl PlatformProcessControl for Dispatch {
    fn terminate(&self, process_id: String) -> Result<(), String> {
        match self.0.terminate(process_id) {
            AndroidShellControlOutcome::Done => Ok(()),
            AndroidShellControlOutcome::Failed { message } => Err(message),
        }
    }
}
