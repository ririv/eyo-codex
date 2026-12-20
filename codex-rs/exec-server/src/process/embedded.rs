//! 不启动系统子进程的前台命令执行接口。

use super::ExecProcessFuture;
use codex_utils_path_uri::PathUri;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

pub trait EmbeddedCommandRunner: Send + Sync {
    /// 由执行器声明不同调用能否同时运行，不能根据是否支持启动系统进程推断。
    fn supports_parallel_tool_calls(&self) -> bool;

    /// Lists the explicit execution profiles exposed by this runner.
    fn execution_profiles(&self) -> &'static [EmbeddedExecutionProfile];

    fn run(
        &self,
        command: String,
        cwd: PathUri,
        execution: Option<String>,
        timeout_ms: Option<u64>,
        cancellation: CancellationToken,
        output: UnboundedSender<(bool, Vec<u8>)>,
    ) -> ExecProcessFuture<'_, EmbeddedCommandOutput>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EmbeddedExecutionProfile {
    pub name: &'static str,
    pub description: &'static str,
    pub supports_timeout: bool,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedCommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
}
