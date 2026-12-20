use codex_protocol::ThreadId;
use infinity_exec_hooks::local::LocalProcessInheritedFile;
use infinity_exec_hooks::local::LocalProcessSpawnProvider;
use std::fs::File;
use std::os::fd::FromRawFd;
use std::sync::Arc;

pub(crate) const WAYLAND_SOCKET: &str = "WAYLAND_SOCKET";

#[uniffi::export(callback_interface)]
pub trait LocalProcessSpawnCallback: Send + Sync {
    /// 返回由 Rust 接管所有权的 fd；没有图形会话时返回 `None`。
    fn acquire_wayland_socket(&self, thread_id: String) -> Option<i32>;
}

pub(crate) struct AndroidLocalProcessSpawnProvider {
    callback: Arc<dyn LocalProcessSpawnCallback>,
}

impl AndroidLocalProcessSpawnProvider {
    pub(crate) fn new(callback: Arc<dyn LocalProcessSpawnCallback>) -> Self {
        Self { callback }
    }
}

impl std::fmt::Debug for AndroidLocalProcessSpawnProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AndroidLocalProcessSpawnProvider")
            .finish_non_exhaustive()
    }
}

impl LocalProcessSpawnProvider for AndroidLocalProcessSpawnProvider {
    fn prepare(&self, thread_id: ThreadId) -> Result<Vec<LocalProcessInheritedFile>, String> {
        let Some(raw_fd) = self.callback.acquire_wayland_socket(thread_id.to_string()) else {
            return Ok(Vec::new());
        };
        if raw_fd < 0 {
            return Err(format!("invalid Wayland client file descriptor: {raw_fd}"));
        }
        // 回调明确把 fd 所有权交给 Rust；生命周期对象会持有它直到子进程启动完成。
        let file = unsafe { File::from_raw_fd(raw_fd) };
        Ok(vec![LocalProcessInheritedFile::new(WAYLAND_SOCKET, file)])
    }
}
