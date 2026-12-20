//! 宿主逐进程资源注入契约，独立于 core 与 exec-server 的启动实现。

pub mod local;
#[cfg(unix)]
pub mod server;
