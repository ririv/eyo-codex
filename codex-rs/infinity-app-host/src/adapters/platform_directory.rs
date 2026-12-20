//! 通过平台已有命令通道读取目录，不依赖 Python 或额外安装包。

use super::platform_command_transport::PlatformCommandCallback;
use super::platform_command_transport::PlatformCommandPollOutcome;
use super::platform_command_transport::PlatformCommandPollRequest;
use super::platform_command_transport::PlatformCommandRequest;
use super::platform_command_transport::PlatformCommandStartOutcome;
use codex_exec_server::ReadDirectoryEntry;
use codex_utils_path_uri::PathUri;
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::time::Duration;

// 路径作为位置参数传入，不拼接 shell；NUL 分隔支持空格、换行和引号。
const LIST_DIRECTORY: &str = r#"cd -- "$1" || exit
[ -r . ] && [ -x . ] || { printf '%s' 'directory is not readable' >&2; exit 1; }
for entry in ./* ./.[!.]* ./..?*; do
  [ -e "$entry" ] || [ -L "$entry" ] || continue
  kind=o
  if [ -d "$entry" ]; then kind=d; elif [ -f "$entry" ]; then kind=f; fi
  printf '%s\000%s\000' "$kind" "${entry#./}"
done
"#;
const MAX_OUTPUT: usize = 4 * 1024 * 1024;

pub(super) struct PlatformDirectoryReader {
    pub callback: Arc<dyn PlatformCommandCallback>,
    pub shell: String,
    pub environment: HashMap<String, String>,
}

impl PlatformDirectoryReader {
    pub async fn read(&self, path: &PathUri) -> io::Result<Vec<ReadDirectoryEntry>> {
        tokio::time::timeout(Duration::from_secs(30), self.read_inner(path))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "平台目录读取超时"))?
    }

    async fn read_inner(&self, path: &PathUri) -> io::Result<Vec<ReadDirectoryEntry>> {
        let path = path.to_abs_path()?.to_string_lossy().into_owned();
        let process_id = uuid::Uuid::new_v4().to_string();
        let request = PlatformCommandRequest {
            process_id: process_id.clone(),
            thread_id: None,
            argv: vec![
                self.shell.clone(),
                "-c".into(),
                LIST_DIRECTORY.into(),
                "directory-reader".into(),
                path,
            ],
            cwd: "/".into(),
            environment: self.environment.clone(),
        };
        let callback = Arc::clone(&self.callback);
        // 阻塞回调完成后才轮询；释放守卫同时覆盖错误、超时和调用方取消。
        let cleanup_callback = Arc::clone(&callback);
        let cleanup_id = process_id.clone();
        let cleanup = tokio::task::spawn_blocking(move || {
            let cleanup = ReleaseCommand(cleanup_callback, cleanup_id);
            match callback.start(request) {
                PlatformCommandStartOutcome::Started => Ok(cleanup),
                PlatformCommandStartOutcome::Failed { message } => Err(io::Error::other(message)),
            }
        })
        .await
        .map_err(io::Error::other)??;
        let result = tokio::time::timeout(Duration::from_secs(30), self.collect(process_id))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "平台目录读取超时"))?;
        drop(cleanup);
        parse_listing(&result?)
    }

    async fn collect(&self, process_id: String) -> io::Result<Vec<u8>> {
        let mut output = Vec::new();
        let mut errors = Vec::new();
        loop {
            let callback = Arc::clone(&self.callback);
            let request = PlatformCommandPollRequest {
                process_id: process_id.clone(),
                stdout_offset: output.len() as u64,
                stderr_offset: errors.len() as u64,
            };
            let outcome = tokio::task::spawn_blocking(move || callback.poll(request))
                .await
                .map_err(io::Error::other)?;
            let (stdout, stderr, exit) = match outcome {
                PlatformCommandPollOutcome::Running { stdout, stderr } => (stdout, stderr, None),
                PlatformCommandPollOutcome::Completed {
                    stdout,
                    stderr,
                    exit_code,
                } => (stdout, stderr, Some(exit_code)),
                PlatformCommandPollOutcome::Failed { message } => {
                    return Err(io::Error::other(message));
                }
            };
            if output.len() + errors.len() + stdout.len() + stderr.len() > MAX_OUTPUT {
                return Err(io::Error::other("目录列表超过 4 MiB 上限"));
            }
            output.extend(stdout);
            errors.extend(stderr);
            if let Some(code) = exit {
                return if code == 0 {
                    Ok(output)
                } else {
                    Err(io::Error::other(format!(
                        "目录读取失败（{code}）：{}",
                        String::from_utf8_lossy(&errors)
                    )))
                };
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

struct ReleaseCommand(Arc<dyn PlatformCommandCallback>, String);
impl Drop for ReleaseCommand {
    fn drop(&mut self) {
        let callback = Arc::clone(&self.0);
        let id = self.1.clone();
        tokio::task::spawn_blocking(move || callback.release(id));
    }
}

fn parse_listing(bytes: &[u8]) -> io::Result<Vec<ReadDirectoryEntry>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.last() != Some(&0) {
        return Err(io::Error::other("目录列表缺少结束符"));
    }
    let fields = bytes[..bytes.len() - 1]
        .split(|byte| *byte == 0)
        .collect::<Vec<_>>();
    if fields.len() % 2 != 0 {
        return Err(io::Error::other("目录列表字段不完整"));
    }
    fields
        .chunks_exact(2)
        .map(|pair| {
            let kind = pair[0];
            if !matches!(kind, b"d" | b"f" | b"o") {
                return Err(io::Error::other("目录列表类型无效"));
            }
            Ok(ReadDirectoryEntry {
                file_name: String::from_utf8(pair[1].to_vec()).map_err(io::Error::other)?,
                is_directory: kind == b"d",
                is_file: kind == b"f",
            })
        })
        .collect()
}

#[cfg(test)]
#[path = "platform_directory_tests.rs"]
mod tests;
