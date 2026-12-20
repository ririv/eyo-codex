use std::num::NonZeroUsize;
use std::path::PathBuf;

use codex_app_server_protocol::JSONRPCErrorError;
use codex_config::types::MarketplaceSourceType;
use codex_core::config::{Config, ConfigBuilder};
use codex_core_plugins::startup_sync::{CuratedSyncStatus, curated_sync_status};
use codex_core_plugins::{
    LocalMarketplaceFilter, LocalMarketplacePageError, LocalMarketplacePageRequest,
};
use serde::{Deserialize, Serialize};

use crate::transport::jsonrpc_v2::{INTERNAL_ERROR_CODE, JsonRpcContext};

use super::plugin_package;

const MAX_PAGE_SIZE: usize = 100;

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub(super) enum SyncStatus {
    Idle,
    Checking,
    Downloading,
    Updating,
    Ready,
    Failed,
}

pub(super) fn sync_status() -> SyncStatus {
    match curated_sync_status() {
        CuratedSyncStatus::Idle => SyncStatus::Idle,
        CuratedSyncStatus::Checking => SyncStatus::Checking,
        CuratedSyncStatus::Downloading => SyncStatus::Downloading,
        CuratedSyncStatus::Updating => SyncStatus::Updating,
        CuratedSyncStatus::Ready => SyncStatus::Ready,
        CuratedSyncStatus::Failed => SyncStatus::Failed,
    }
}

pub(super) async fn retry_sync(ctx: &JsonRpcContext) -> Result<SyncStatus, JSONRPCErrorError> {
    if curated_sync_status() == CuratedSyncStatus::Failed {
        let config = catalog_config(ctx).await?;
        ctx.thread_manager
            .plugins_manager()
            .maybe_start_curated_repo_sync_for_config(&config.plugins_config_input(), None);
    }
    Ok(sync_status())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Sources {
    curated_sync: SyncStatus,
    sources: Vec<Source>,
    marketplace_load_errors: Vec<LoadError>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    id: PathBuf,
    name: String,
    display_name: Option<String>,
    curated: bool,
    managed: Option<MarketplaceSourceType>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LoadError {
    marketplace_path: PathBuf,
    message: String,
}

#[derive(Clone, Copy, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Filter {
    All,
    Uninstalled,
}

impl From<Filter> for LocalMarketplaceFilter {
    fn from(filter: Filter) -> Self {
        match filter {
            Filter::All => Self::All,
            Filter::Uninstalled => Self::Uninstalled,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Cursor {
    marketplace_id: PathBuf,
    filter: Filter,
    after: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PageParams {
    marketplace_id: PathBuf,
    filter: Filter,
    limit: NonZeroUsize,
    cursor: Option<Cursor>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page {
    items: Vec<PluginCard>,
    next_cursor: Option<Cursor>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PluginCard {
    id: String,
    name: String,
    display_name: Option<String>,
    short_description: Option<String>,
    installed: bool,
}

fn internal(message: impl ToString) -> JSONRPCErrorError {
    JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message: message.to_string(),
        data: None,
    }
}

async fn catalog_config(ctx: &JsonRpcContext) -> Result<Config, JSONRPCErrorError> {
    let overrides = codex_utils_cli::CliConfigOverrides {
        raw_overrides: crate::domain::config_policy::cli_overrides(),
    }
    .parse_overrides()
    .map_err(internal)?;
    // 市场添加、刷新与移除会改写配置；不使用启动时的配置快照或当前项目配置。
    let builder = ConfigBuilder::default()
        .codex_home(ctx.codex_home.clone())
        .fallback_cwd(Some(ctx.codex_home.clone()))
        .without_project_context()
        .cli_overrides(overrides);
    let local = builder.clone().build().await.map_err(internal)?;
    if local
        .config_layer_stack
        .requirements_toml()
        .config_server
        .is_none()
    {
        return Ok(local);
    }
    let bundle = crate::domain::account_policy::cloud_config_bundle_loader(
        codex_app_server::host_hooks::CloudConfigAccount::Active(ctx.auth_manager.clone()),
        &local,
        codex_cloud_config::configured_discovery_url(&local.config_layer_stack).map(str::to_owned),
        local.http_client_factory(),
        /*previous*/ None,
    )
    .await;
    let config = builder
        .cloud_config_bundle(bundle)
        .build()
        .await
        .map_err(internal)?;
    config
        .config_layer_stack
        .ensure_config_server_applied()
        .map_err(internal)?;
    Ok(config)
}

pub(super) async fn sources(ctx: &JsonRpcContext) -> Result<Sources, JSONRPCErrorError> {
    let config = catalog_config(ctx).await?;
    let manager = ctx.thread_manager.plugins_manager();
    tokio::task::spawn_blocking(move || {
        let configured = config.config_layer_stack.effective_config();
        // 先读状态，避免旧列表配上刚完成的状态，导致前端错过最后一次刷新。
        let curated_sync = sync_status();
        let catalog = manager.local_marketplace_sources(&config.plugins_config_input());
        let mut sources = catalog
            .sources
            .into_iter()
            .filter(|source| source.name != plugin_package::MARKETPLACE)
            .map(|source| {
                let curated = codex_core_plugins::is_openai_curated_marketplace_name(&source.name);
                let managed = configured
                    .get("marketplaces")
                    .and_then(|marketplaces| marketplaces.get(&source.name))
                    .and_then(|marketplace| marketplace.get("source_type"))
                    .and_then(toml::Value::as_str)
                    .and_then(|kind| match kind {
                        "git" => Some(MarketplaceSourceType::Git),
                        "local" => Some(MarketplaceSourceType::Local),
                        _ => None,
                    });
                Source {
                    id: source.path.to_path_buf(),
                    name: source.name,
                    display_name: source
                        .interface
                        .and_then(|interface| interface.display_name),
                    curated,
                    managed,
                }
            })
            .collect::<Vec<_>>();
        sources.sort_by_key(|source| !source.curated);
        Sources {
            curated_sync,
            sources,
            marketplace_load_errors: catalog
                .errors
                .into_iter()
                .map(|error| LoadError {
                    marketplace_path: error.path.to_path_buf(),
                    message: error.message,
                })
                .collect(),
        }
    })
    .await
    .map_err(internal)
}

pub(super) async fn page(
    ctx: &JsonRpcContext,
    params: PageParams,
) -> Result<Page, JSONRPCErrorError> {
    if params.limit.get() > MAX_PAGE_SIZE {
        return Err(plugin_package::invalid("每页最多读取 100 个插件"));
    }
    if let Some(cursor) = &params.cursor
        && (cursor.marketplace_id != params.marketplace_id || cursor.filter != params.filter)
    {
        return Err(plugin_package::invalid("游标不属于当前市场或筛选条件"));
    }
    let config = catalog_config(ctx).await?;
    let manager = ctx.thread_manager.plugins_manager();
    tokio::task::spawn_blocking(move || {
        let page = manager
            .local_marketplace_page(
                &config.plugins_config_input(),
                LocalMarketplacePageRequest {
                    path: &params.marketplace_id,
                    filter: params.filter.into(),
                    limit: params.limit,
                    after: params.cursor.as_ref().map(|cursor| cursor.after.as_str()),
                },
            )
            .map_err(|error| match error {
                LocalMarketplacePageError::InvalidCursor => {
                    plugin_package::invalid("插件目录已变化，请刷新后重试")
                }
                LocalMarketplacePageError::Marketplace(error) => internal(error),
            })?;
        Ok(Page {
            items: page
                .plugins
                .into_iter()
                .map(|plugin| {
                    let (display_name, short_description) = plugin
                        .interface
                        .map(|interface| (interface.display_name, interface.short_description))
                        .unwrap_or_default();
                    PluginCard {
                        id: plugin.id,
                        name: plugin.name,
                        display_name,
                        short_description,
                        installed: plugin.installed,
                    }
                })
                .collect(),
            next_cursor: page.next_after.map(|after| Cursor {
                marketplace_id: params.marketplace_id,
                filter: params.filter,
                after,
            }),
        })
    })
    .await
    .map_err(internal)?
}
