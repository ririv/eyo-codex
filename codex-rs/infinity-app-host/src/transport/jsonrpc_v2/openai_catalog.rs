use super::JsonRpcState;
use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_models_manager::manager::SharedModelsManager;
use std::sync::Arc;

pub(crate) const PROVIDER_ID: &str = "openai";

fn manager(thread_manager: &ThreadManager, config: &Config) -> Option<SharedModelsManager> {
    if config.model_provider_id == PROVIDER_ID {
        return Some(thread_manager.get_models_manager());
    }
    let provider = config.model_providers.get(PROVIDER_ID)?;
    let mut config = config.clone();
    config.model_provider_id = PROVIDER_ID.to_owned();
    config.model_provider = provider.clone();
    config.model_catalog = None;
    Some(thread_manager.models_manager_for_config(&config))
}

pub(crate) fn observe(thread_manager: &ThreadManager, config: &Config, state: &Arc<JsonRpcState>) {
    let Some(catalog) = manager(thread_manager, config) else {
        return;
    };
    // 默认不是 OpenAI 时，上游为指定供应商构造独立目录。宿主读取、刷新和观察要共用它。
    assert!(state.openai_model_catalog.set(catalog.clone()).is_ok());
    let Some(mut updates) = catalog.model_catalog_updates() else {
        return;
    };
    let state = Arc::downgrade(state);
    let catalog = Arc::downgrade(&catalog);
    tokio::spawn(async move {
        let mut previous = None;
        while updates.changed().await.is_ok() {
            let (Some(state), Some(catalog)) = (state.upgrade(), catalog.upgrade()) else {
                break;
            };
            // 失效事件和不再属于当前凭据的响应都不是新目录。
            let latest = catalog.refreshed_model_catalog();
            if latest.is_some() && latest != previous {
                state.notify_openai_catalog_changed();
            }
            previous = latest;
        }
    });
}
