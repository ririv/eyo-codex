//! Defines the incremental platform-command transport exposed through UniFFI.

use std::sync::Arc;
use std::time::Duration;

use codex_exec_server::ExecOutputStream;

use super::platform_command_environment::PlatformCommandProcess;

const INITIAL_IDLE_POLL_DELAY: Duration = Duration::from_millis(100);
const MAX_IDLE_POLL_DELAY: Duration = Duration::from_secs(1);
const ACTIVE_POLL_DELAY: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, uniffi::Record)]
pub struct PlatformCommandRequest {
    pub process_id: String,
    pub thread_id: Option<String>,
    pub argv: Vec<String>,
    pub cwd: String,
    pub environment: std::collections::HashMap<String, String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct PlatformCommandPollRequest {
    pub process_id: String,
    pub stdout_offset: u64,
    pub stderr_offset: u64,
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum PlatformCommandStartOutcome {
    Started,
    Failed { message: String },
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum PlatformCommandPollOutcome {
    Running {
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    Completed {
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        exit_code: i32,
    },
    Failed {
        message: String,
    },
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum PlatformCommandReleaseOutcome {
    Released,
    Failed { message: String },
}

#[uniffi::export(callback_interface)]
pub trait PlatformCommandCallback: Send + Sync {
    fn start(&self, request: PlatformCommandRequest) -> PlatformCommandStartOutcome;

    fn poll(&self, request: PlatformCommandPollRequest) -> PlatformCommandPollOutcome;

    fn release(&self, process_id: String) -> PlatformCommandReleaseOutcome;
}

/// Optional termination for transports that own their command processes.
pub(super) trait PlatformProcessControl: Send + Sync {
    fn terminate(&self, process_id: String) -> Result<(), String>;
}

pub(super) async fn drive_platform_command(
    callback: Arc<dyn PlatformCommandCallback>,
    request: PlatformCommandRequest,
    process: Arc<PlatformCommandProcess>,
) {
    let process_id = request.process_id.clone();
    let start_callback = Arc::clone(&callback);
    let start = tokio::task::spawn_blocking(move || start_callback.start(request)).await;
    match start {
        Ok(PlatformCommandStartOutcome::Started) => {}
        Ok(PlatformCommandStartOutcome::Failed { message }) => {
            process.fail(message).await;
            return;
        }
        Err(error) => {
            process
                .fail(format!("平台命令启动回调异常结束：{error}"))
                .await;
            return;
        }
    }

    poll_platform_command(callback, process_id, process).await;
}

pub(super) async fn poll_platform_command(
    callback: Arc<dyn PlatformCommandCallback>,
    process_id: String,
    process: Arc<PlatformCommandProcess>,
) {
    let mut stdout_offset = 0_u64;
    let mut stderr_offset = 0_u64;
    let mut idle_delay = INITIAL_IDLE_POLL_DELAY;
    loop {
        let poll_callback = Arc::clone(&callback);
        let poll_request = PlatformCommandPollRequest {
            process_id: process_id.clone(),
            stdout_offset,
            stderr_offset,
        };
        let polled = tokio::task::spawn_blocking(move || poll_callback.poll(poll_request)).await;
        match polled {
            Ok(PlatformCommandPollOutcome::Running { stdout, stderr }) => {
                let produced_output = !stdout.is_empty() || !stderr.is_empty();
                stdout_offset = stdout_offset.saturating_add(stdout.len() as u64);
                stderr_offset = stderr_offset.saturating_add(stderr.len() as u64);
                process
                    .publish_output(ExecOutputStream::Stdout, stdout)
                    .await;
                process
                    .publish_output(ExecOutputStream::Stderr, stderr)
                    .await;

                let delay = if produced_output {
                    idle_delay = INITIAL_IDLE_POLL_DELAY;
                    ACTIVE_POLL_DELAY
                } else {
                    let delay = idle_delay;
                    idle_delay = idle_delay.saturating_mul(2).min(MAX_IDLE_POLL_DELAY);
                    delay
                };
                tokio::time::sleep(delay).await;
            }
            Ok(PlatformCommandPollOutcome::Completed {
                stdout,
                stderr,
                exit_code,
            }) => {
                process
                    .publish_output(ExecOutputStream::Stdout, stdout)
                    .await;
                process
                    .publish_output(ExecOutputStream::Stderr, stderr)
                    .await;
                process.finish(exit_code, None).await;
                release_platform_command(callback, process_id).await;
                return;
            }
            Ok(PlatformCommandPollOutcome::Failed { message }) => {
                process.fail(message).await;
                release_platform_command(callback, process_id).await;
                return;
            }
            Err(error) => {
                process
                    .fail(format!("平台命令轮询回调异常结束：{error}"))
                    .await;
                release_platform_command(callback, process_id).await;
                return;
            }
        }
    }
}

async fn release_platform_command(callback: Arc<dyn PlatformCommandCallback>, process_id: String) {
    let released = tokio::task::spawn_blocking(move || callback.release(process_id)).await;
    match released {
        Ok(PlatformCommandReleaseOutcome::Released) => {}
        Ok(PlatformCommandReleaseOutcome::Failed { message }) => {
            // 平台回调可能把外部进程输出放进错误文本；日志只记录长度。
            log::warn!("平台命令临时资源清理失败 message_bytes={}", message.len());
        }
        Err(_error) => {
            log::warn!("平台命令清理回调异常结束");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;

    use codex_exec_server::ExecProcess;
    use codex_exec_server::ProcessId;

    use super::*;

    struct ScriptedCallback {
        poll_count: AtomicUsize,
        complete_gate: StdMutex<mpsc::Receiver<()>>,
        release_count: AtomicUsize,
    }

    impl PlatformCommandCallback for ScriptedCallback {
        fn start(&self, _request: PlatformCommandRequest) -> PlatformCommandStartOutcome {
            PlatformCommandStartOutcome::Started
        }

        fn poll(&self, _request: PlatformCommandPollRequest) -> PlatformCommandPollOutcome {
            match self.poll_count.fetch_add(1, Ordering::SeqCst) {
                0 => PlatformCommandPollOutcome::Running {
                    stdout: b"first\n".to_vec(),
                    stderr: Vec::new(),
                },
                1 => {
                    self.complete_gate
                        .lock()
                        .expect("complete gate")
                        .recv()
                        .expect("completion signal");
                    PlatformCommandPollOutcome::Completed {
                        stdout: b"last\n".to_vec(),
                        stderr: b"warning\n".to_vec(),
                        exit_code: 7,
                    }
                }
                _ => PlatformCommandPollOutcome::Failed {
                    message: "unexpected extra poll".to_string(),
                },
            }
        }

        fn release(&self, _process_id: String) -> PlatformCommandReleaseOutcome {
            self.release_count.fetch_add(1, Ordering::SeqCst);
            PlatformCommandReleaseOutcome::Released
        }
    }

    #[tokio::test]
    async fn publishes_incremental_output_before_completion_and_releases_after_final_chunk() {
        let (complete_tx, complete_rx) = mpsc::channel();
        let callback = Arc::new(ScriptedCallback {
            poll_count: AtomicUsize::new(0),
            complete_gate: StdMutex::new(complete_rx),
            release_count: AtomicUsize::new(0),
        });
        let process = Arc::new(PlatformCommandProcess::new(ProcessId::new("test")));
        let driver = tokio::spawn(drive_platform_command(
            callback.clone(),
            PlatformCommandRequest {
                process_id: "test".to_string(),
                thread_id: Some("thread".to_string()),
                argv: vec!["example".to_string()],
                cwd: "/tmp".to_string(),
                environment: HashMap::new(),
            },
            Arc::clone(&process),
        ));

        let first = process
            .read(Some(0), None, Some(1_000))
            .await
            .expect("first read");
        assert_eq!(first.chunks.len(), 1);
        assert_eq!(first.chunks[0].chunk.0.as_slice(), b"first\n");
        assert!(!first.closed);
        assert_eq!(callback.release_count.load(Ordering::SeqCst), 0);

        complete_tx.send(()).expect("release completion gate");
        let final_response = process
            .read(Some(first.chunks[0].seq), None, Some(1_000))
            .await
            .expect("final read");
        assert_eq!(final_response.chunks.len(), 2);
        assert_eq!(final_response.chunks[0].chunk.0.as_slice(), b"last\n");
        assert_eq!(final_response.chunks[1].chunk.0.as_slice(), b"warning\n");
        assert_eq!(final_response.exit_code, Some(7));
        assert!(final_response.closed);

        driver.await.expect("driver task");
        assert_eq!(callback.release_count.load(Ordering::SeqCst), 1);
    }
}
