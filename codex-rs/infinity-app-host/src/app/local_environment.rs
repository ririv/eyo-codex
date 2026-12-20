//! 构造本机文件和 HTTP 环境，独立接入宿主的进程能力。

use std::sync::{Arc, Weak};

use codex_exec_server::{
    EmbeddedCommandOutput, EmbeddedCommandRunner, EmbeddedExecutionProfile, EnvironmentManager,
    ExecBackend, ExecBackendFuture, ExecParams, ExecProcessFuture, ExecServerError,
};
use codex_http_client::HttpClientFactory;
use codex_utils_path_uri::PathUri;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use super::global_state::LocalProcessExecution;
use crate::adapters::platform_tools::{EmbeddedCommandExecution, EmbeddedCommandObservation};
use crate::transport::jsonrpc_v2::JsonRpcState;

pub(super) fn create(
    execution: LocalProcessExecution,
    http_client_factory: HttpClientFactory,
    platform: Weak<JsonRpcState>,
) -> EnvironmentManager {
    let default_execution = match execution {
        LocalProcessExecution::Enabled => {
            return EnvironmentManager::embedded_local(http_client_factory);
        }
        LocalProcessExecution::Disabled => EmbeddedCommandExecution::App,
        LocalProcessExecution::EmbeddedWorkers => EmbeddedCommandExecution::Worker,
    };
    EnvironmentManager::embedded_local_with_backend(
        http_client_factory,
        Arc::new(NoLocalProcesses {
            platform,
            default_execution,
        }),
    )
}

const APP: EmbeddedExecutionProfile = EmbeddedExecutionProfile {
    name: "app",
    description: "Run in the foreground app process. Serial, with a larger memory budget. Do not pass timeout_ms.",
    supports_timeout: false,
};
const WORKER: EmbeddedExecutionProfile = EmbeddedExecutionProfile {
    name: "worker",
    description: "Run in an isolated Shell Worker. Supports parallel calls and timeout_ms.",
    supports_timeout: true,
};

struct NoLocalProcesses {
    platform: Weak<JsonRpcState>,
    default_execution: EmbeddedCommandExecution,
}

impl ExecBackend for NoLocalProcesses {
    fn supports_process_execution(&self) -> bool {
        false
    }

    fn embedded_command_runner(&self) -> Option<&dyn EmbeddedCommandRunner> {
        let state = self.platform.upgrade()?;
        state.platform_tools.callback()?;
        Some(self)
    }

    fn start(&self, _params: ExecParams) -> ExecBackendFuture<'_> {
        Box::pin(async {
            Err(ExecServerError::Protocol("本机环境不支持启动子进程".into()))
        })
    }
}

impl EmbeddedCommandRunner for NoLocalProcesses {
    fn supports_parallel_tool_calls(&self) -> bool {
        self.default_execution == EmbeddedCommandExecution::Worker
    }

    fn execution_profiles(&self) -> &'static [EmbeddedExecutionProfile] {
        match self.default_execution {
            EmbeddedCommandExecution::App => &[APP],
            EmbeddedCommandExecution::Worker => &[WORKER, APP],
        }
    }

    fn run(
        &self,
        command: String,
        cwd: PathUri,
        execution: Option<String>,
        timeout_ms: Option<u64>,
        cancellation: CancellationToken,
        output: UnboundedSender<(bool, Vec<u8>)>,
    ) -> ExecProcessFuture<'_, EmbeddedCommandOutput> {
        Box::pin(async move {
            let execution = match execution.as_deref() {
                None => self.default_execution,
                Some(name) if name == APP.name => EmbeddedCommandExecution::App,
                Some(name)
                    if name == WORKER.name
                        && self.default_execution == EmbeddedCommandExecution::Worker =>
                {
                    EmbeddedCommandExecution::Worker
                }
                Some(_) => {
                    return Err(ExecServerError::Protocol(
                        "当前本机执行器不支持指定的 execution。".into(),
                    ));
                }
            };
            let callback = self
                .platform
                .upgrade()
                .and_then(|state| state.platform_tools.callback())
                .ok_or_else(|| ExecServerError::Protocol("本机命令执行器未登记".into()))?;
            let cwd = cwd
                .to_abs_path()
                .map_err(|error| ExecServerError::Protocol(error.to_string()))?;
            let cwd = cwd.as_path().to_str().ok_or_else(|| {
                ExecServerError::Protocol("本机工作目录不是有效的 UTF-8 路径".into())
            })?;
            let observation = Arc::new(EmbeddedCommandObservation {
                execution,
                cancellation,
                output,
            });
            let output = callback
                .execute_command(command, cwd.to_string(), timeout_ms, observation)
                .await
                .map_err(|error| ExecServerError::Protocol(error.to_string()))?;
            serde_json::from_str(&output)
                .map_err(|_| ExecServerError::Protocol("本机命令结果格式无效".into()))
        })
    }
}
