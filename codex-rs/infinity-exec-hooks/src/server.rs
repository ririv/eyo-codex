use codex_exec_server_protocol::ExecMetadata;
use std::collections::HashMap;
use std::os::fd::OwnedFd;

/// 宿主为一次 exec-server 进程启动准备的环境变量和描述符。
#[derive(Debug, Default)]
pub struct ProcessSpawnPreparation {
    pub environment: HashMap<String, String>,
    pub inherited_files: Vec<OwnedFd>,
}

/// 在 exec-server 启动本机进程前调用的宿主接入点。
pub trait ProcessSpawnProvider: std::fmt::Debug + Send + Sync {
    fn prepare(&self, metadata: Option<&ExecMetadata>) -> Result<ProcessSpawnPreparation, String>;
}
