//! 使用无副作用的短命令检查实际执行通道，而不是把缓存元数据当成存活证明。

use codex_exec_server::Environment;
use codex_exec_server::EnvironmentInfo;
use codex_exec_server::ExecParams;
use codex_exec_server::ExecProcess;
use codex_exec_server::ProcessId;
use codex_exec_server::ProcessSignal;
use std::sync::Arc;
use std::time::Duration;

pub(super) async fn probe(environment: &Environment) -> Result<EnvironmentInfo, String> {
    tokio::time::timeout(Duration::from_secs(10), check(environment))
        .await
        .map_err(|_| "执行环境检查超时".to_owned())?
}

async fn check(environment: &Environment) -> Result<EnvironmentInfo, String> {
    let info = environment
        .force_info()
        .await
        .map_err(|error| error.to_string())?;
    let cwd = info
        .cwd
        .clone()
        .ok_or_else(|| "执行环境没有工作目录".to_string())?;
    let mut argv = vec![info.shell.path.clone()];
    argv.extend(
        probe_arguments(&info.shell.name)
            .into_iter()
            .map(str::to_owned),
    );
    let started = environment
        .get_exec_backend()
        .start(ExecParams {
            metadata: None,
            process_id: ProcessId::new(uuid::Uuid::new_v4().to_string()),
            argv,
            cwd,
            shell_snapshot: None,
            env_policy: None,
            env: Default::default(),
            tty: false,
            pipe_stdin: false,
            arg0: None,
            sandbox: None,
            enforce_managed_network: false,
            managed_network: None,
            network_proxy: None,
        })
        .await
        .map_err(|error| error.to_string())?;
    let process = started.process;
    let _cleanup = ProbeCleanup(Arc::clone(&process));
    let mut after = None;
    loop {
        let response = process
            .read(after, Some(4096), Some(1000))
            .await
            .map_err(|error| error.to_string())?;
        after = response.chunks.last().map(|chunk| chunk.seq).or(after);
        if response.exited || response.closed {
            return if response.exit_code == Some(0) {
                Ok(info)
            } else {
                Err(format!("执行通道检查失败：{:?}", response.exit_code))
            };
        }
    }
}

fn probe_arguments(shell: &str) -> Vec<&'static str> {
    match shell.to_ascii_lowercase().as_str() {
        "cmd" | "cmd.exe" => vec!["/d", "/c", "exit 0"],
        "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" => {
            vec!["-NoProfile", "-NonInteractive", "-Command", "exit 0"]
        }
        _ => vec!["-c", "exit 0"],
    }
}

struct ProbeCleanup(Arc<dyn ExecProcess>);
impl Drop for ProbeCleanup {
    fn drop(&mut self) {
        let process = Arc::clone(&self.0);
        tokio::spawn(async move {
            let _ = process.signal(ProcessSignal::Interrupt).await;
        });
    }
}

#[cfg(test)]
#[path = "environment_check_tests.rs"]
mod tests;
