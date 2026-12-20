//! Remote shell and path discovery performed once during connection.

use anyhow::Context;
use codex_exec_server::EnvironmentCapabilities;
use codex_exec_server::EnvironmentInfo;
use codex_exec_server::ProcessFileSystemIsolation;
use russh::ChannelMsg;
use std::collections::HashMap;
use std::path::Path;

use super::path::path_uri;
use crate::adapters::ssh_execution_provider::AuthenticatedSshSession;

pub(super) struct ProbedSshEnvironment {
    pub(super) info: EnvironmentInfo,
    pub(super) variables: HashMap<String, String>,
}

pub(super) async fn probe_environment(
    session: &AuthenticatedSshSession,
) -> anyhow::Result<ProbedSshEnvironment> {
    let output = execute_capture(
        session,
        "printf '%s\\0%s\\0%s\\0%s\\0%s\\0' \"${SHELL:-/bin/sh}\" \"$PWD\" \"$HOME\" \"$(uname -s)\" \"${TMPDIR:-/tmp}\"",
    )
    .await?;
    let fields = output.split(|byte| *byte == 0).collect::<Vec<_>>();
    if fields.len() < 6 {
        anyhow::bail!("远端环境探测返回了无效结果");
    }
    let field = |index: usize| -> anyhow::Result<String> {
        String::from_utf8(fields[index].to_vec()).context("远端环境探测结果不是 UTF-8")
    };
    let shell_path = field(0)?;
    let cwd = field(1)?;
    let home = field(2)?;
    let platform_os = match field(3)?.as_str() {
        "Darwin" => "macos",
        "Linux" => "linux",
        platform => anyhow::bail!("直接 SSH 模式暂不支持远端平台 {platform}"),
    };
    let temp = field(4)?;
    let temp_uri = path_uri(&temp)?;
    let mut variables = parse_environment(execute_capture(session, "/usr/bin/env -0").await?)?;
    // macOS 的非交互 SSH 会话不保证 env 输出包含 TMPDIR 等变量。
    // 这里使用同一远端 shell 显式探测到的值补齐远端身份环境，避免后续被宿主覆盖。
    variables.insert("HOME".to_string(), home.clone());
    variables.insert("TMPDIR".to_string(), temp.clone());
    variables.insert("SHELL".to_string(), shell_path.clone());
    let mut capabilities = EnvironmentCapabilities::default();
    capabilities.process_filesystem_isolation = ProcessFileSystemIsolation::ExternalBoundary;
    Ok(ProbedSshEnvironment {
        info: EnvironmentInfo {
            prepend_path_dirs: Vec::new(),
            shell: codex_exec_server::ShellInfo {
                name: Path::new(&shell_path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("sh")
                    .to_string(),
                path: shell_path,
            },
            executor_version: "0.1.0".to_string(),
            provider_id: Some("infinity-ssh-direct-v1".to_string()),
            cwd: Some(path_uri(&cwd)?),
            user_home_dir: Some(path_uri(&home)?),
            platform_os: Some(platform_os.to_string()),
            temporary_directories: Some(vec![temp_uri.clone()]),
            temp_dir: Some(temp_uri),
            capabilities,
        },
        variables,
    })
}

fn parse_environment(output: Vec<u8>) -> anyhow::Result<HashMap<String, String>> {
    output
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let separator = entry
                .iter()
                .position(|byte| *byte == b'=')
                .context("远端环境变量缺少等号")?;
            let name = String::from_utf8(entry[..separator].to_vec())
                .context("远端环境变量名不是 UTF-8")?;
            let value = String::from_utf8(entry[separator + 1..].to_vec())
                .context("远端环境变量值不是 UTF-8")?;
            Ok((name, value))
        })
        .collect()
}

async fn execute_capture(
    session: &AuthenticatedSshSession,
    command: &str,
) -> anyhow::Result<Vec<u8>> {
    let mut channel = session
        .open_channel()
        .await
        .context("无法打开环境探测通道")?;
    channel
        .exec(true, command)
        .await
        .context("无法启动环境探测命令")?;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_status = None;
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
            ChannelMsg::ExtendedData { data, .. } => stderr.extend_from_slice(&data),
            ChannelMsg::ExitStatus {
                exit_status: status,
            } => exit_status = Some(status),
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    match exit_status {
        Some(0) => Ok(stdout),
        Some(status) => anyhow::bail!(
            "环境探测命令退出码为 {status}：{}",
            String::from_utf8_lossy(&stderr)
        ),
        None => anyhow::bail!("环境探测通道关闭时没有退出状态"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_null_delimited_environment_without_losing_equals() {
        let variables = parse_environment(b"PATH=/bin\0VALUE=a=b\0".to_vec()).expect("environment");
        assert_eq!(variables.get("PATH").map(String::as_str), Some("/bin"));
        assert_eq!(variables.get("VALUE").map(String::as_str), Some("a=b"));
    }
}
