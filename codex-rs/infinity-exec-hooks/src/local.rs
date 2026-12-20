use codex_protocol::ThreadId;
use std::collections::HashMap;
use std::fs::File;
use std::sync::Arc;

/// 提供本机子进程专属资源；每次调用必须返回新的附件，不与远端共用。
pub trait LocalProcessSpawnProvider: std::fmt::Debug + Send + Sync {
    fn prepare(&self, thread_id: ThreadId) -> Result<Vec<LocalProcessInheritedFile>, String>;
}

/// 通过指定环境变量向子进程暴露的文件描述符。
#[derive(Debug)]
pub struct LocalProcessInheritedFile {
    environment_variable: String,
    file: File,
}

impl LocalProcessInheritedFile {
    pub fn new(environment_variable: impl Into<String>, file: File) -> Self {
        Self {
            environment_variable: environment_variable.into(),
            file,
        }
    }
}

/// 同一会话的宿主注入上下文，不持有可复用的进程附件。
#[derive(Clone)]
pub struct LocalProcessSpawnContext {
    thread_id: ThreadId,
    provider: Arc<dyn LocalProcessSpawnProvider>,
}

impl LocalProcessSpawnContext {
    pub fn new(thread_id: ThreadId, provider: Arc<dyn LocalProcessSpawnProvider>) -> Self {
        Self {
            thread_id,
            provider,
        }
    }
}

/// 必须存活到 spawn 完成，确保描述符不会在子进程继承前关闭。
pub struct LocalProcessSpawnPreparation {
    pub environment: HashMap<String, String>,
    pub descriptors: Vec<i32>,
    _files: Vec<LocalProcessInheritedFile>,
}

impl LocalProcessSpawnPreparation {
    pub fn prepare(
        context: Option<&LocalProcessSpawnContext>,
        environment: &HashMap<String, String>,
    ) -> Result<Self, String> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let files = match context {
                Some(context) => context.provider.prepare(context.thread_id)?,
                None => Vec::new(),
            };
            let mut environment = environment.clone();
            let descriptors = files
                .iter()
                .map(|entry| {
                    let fd = entry.file.as_raw_fd();
                    environment.insert(entry.environment_variable.clone(), fd.to_string());
                    fd
                })
                .collect();
            Ok(Self {
                environment,
                descriptors,
                _files: files,
            })
        }
        #[cfg(not(unix))]
        {
            if context.is_some() {
                return Err("local process attachments require Unix".to_string());
            }
            Ok(Self {
                environment: environment.clone(),
                descriptors: Vec::new(),
                _files: Vec::new(),
            })
        }
    }
}
