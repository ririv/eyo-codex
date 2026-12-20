use codex_core::config::Config;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ThreadLifecycleContributor;
use codex_extension_api::ThreadStartInput;
use infinity_exec_hooks::local::LocalProcessSpawnProvider;
use std::sync::Arc;

/// 通过上游已有的线程扩展存储注入宿主能力，不扩大 core 的构造参数。
pub(crate) struct LocalProcessSpawnExtension {
    provider: Arc<dyn LocalProcessSpawnProvider>,
}

impl LocalProcessSpawnExtension {
    pub(crate) fn new(provider: Arc<dyn LocalProcessSpawnProvider>) -> Self {
        Self { provider }
    }
}

impl ThreadLifecycleContributor<Config> for LocalProcessSpawnExtension {
    fn on_thread_start<'a>(
        &'a self,
        input: ThreadStartInput<'a, Config>,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            input.thread_store.insert(Arc::clone(&self.provider));
        })
    }
}

#[cfg(all(test, unix))]
#[path = "local_process_extension_tests.rs"]
mod tests;
