use super::{
    ConfiguredMarketplacePlugin, MarketplaceError, MarketplaceInterface, MarketplaceListError,
    MarketplacePolicy, PluginsConfigInput, PluginsManager,
};
use crate::marketplace::{
    discover_marketplace_paths_from_roots, home_dir, list_marketplace_manifests,
    load_raw_marketplace_manifest,
};
use codex_utils_absolute_path::AbsolutePathBuf;
use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::path::Path;

#[derive(Debug)]
pub struct LocalMarketplaceSource {
    pub path: AbsolutePathBuf,
    pub name: String,
    pub interface: Option<MarketplaceInterface>,
}

#[derive(Debug, Default)]
pub struct LocalMarketplaceSources {
    pub sources: Vec<LocalMarketplaceSource>,
    pub errors: Vec<MarketplaceListError>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalMarketplaceFilter {
    All,
    Uninstalled,
}

pub struct LocalMarketplacePageRequest<'a> {
    pub path: &'a Path,
    pub after: Option<&'a str>,
    pub limit: NonZeroUsize,
    pub filter: LocalMarketplaceFilter,
}

pub struct LocalMarketplacePage {
    pub plugins: Vec<ConfiguredMarketplacePlugin>,
    pub next_after: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum LocalMarketplacePageError {
    #[error(transparent)]
    Marketplace(#[from] MarketplaceError),
    #[error("marketplace cursor no longer matches an entry")]
    InvalidCursor,
}

impl PluginsManager {
    /// Lists the metadata of local marketplace sources without reading any plugin manifest.
    pub fn local_marketplace_sources(
        &self,
        config: &PluginsConfigInput,
    ) -> LocalMarketplaceSources {
        if !config.plugins_enabled {
            return LocalMarketplaceSources::default();
        }
        let roots = self.marketplace_roots(config, &[], /*include_openai_curated*/ true);
        let policy = MarketplacePolicy::from_requirements(config.config_layer_stack.requirements());
        let (sources, errors) =
            list_marketplace_manifests(&roots, home_dir().as_deref(), |path, manifest| {
                policy
                    .validate_install(
                        &config.config_layer_stack,
                        self.codex_home.as_path(),
                        path,
                        &manifest.name,
                    )
                    .ok()?;
                let (name, interface, _) = manifest.into_entries(path);
                Some(LocalMarketplaceSource {
                    path: path.clone(),
                    name,
                    interface,
                })
            });
        LocalMarketplaceSources { sources, errors }
    }

    /// Reads one discovered local marketplace and resolves only entries on the requested page.
    pub fn local_marketplace_page(
        &self,
        config: &PluginsConfigInput,
        request: LocalMarketplacePageRequest<'_>,
    ) -> Result<LocalMarketplacePage, LocalMarketplacePageError> {
        if !config.plugins_enabled {
            return Err(MarketplaceError::PluginsDisabled.into());
        }
        let roots = self.marketplace_roots(config, &[], /*include_openai_curated*/ true);
        let path = discover_marketplace_paths_from_roots(&roots, home_dir().as_deref())
            .into_iter()
            .find(|path| path.as_path() == request.path)
            .ok_or_else(|| MarketplaceError::MarketplaceNotFound {
                path: request.path.to_path_buf(),
            })?;
        let manifest = load_raw_marketplace_manifest(&path)?;
        MarketplacePolicy::from_requirements(config.config_layer_stack.requirements())
            .validate_install(
                &config.config_layer_stack,
                self.codex_home.as_path(),
                &path,
                &manifest.name,
            )
            .map_err(|message| MarketplaceError::InvalidMarketplaceFile {
                path: path.to_path_buf(),
                message,
            })?;
        let (_, _, entries) = manifest.into_entries(&path);
        let states = self.configured_plugin_states(config);
        let mut seen = HashSet::new();
        let mut entries = entries.filter_map(|entry| {
            let key = entry.id.as_key();
            (seen.insert(key.clone())
                && self.restriction_product_matches(entry.policy.products.as_deref())
                && (request.filter == LocalMarketplaceFilter::All
                    || !states.installed.contains(&key)))
            .then_some((key, entry))
        });
        if let Some(after) = request.after
            && !entries.by_ref().any(|(key, _)| key == after)
        {
            return Err(LocalMarketplacePageError::InvalidCursor);
        }
        // 只检查下一条目录索引是否存在，不读下一页的插件清单。
        let plugins: Vec<_> = entries
            .by_ref()
            .take(request.limit.get())
            .map(|(key, entry)| self.resolve_marketplace_entry(key, entry, &states))
            .collect();
        let next_after = if entries.next().is_some() {
            plugins.last().map(|plugin| plugin.id.clone())
        } else {
            None
        };
        Ok(LocalMarketplacePage {
            plugins,
            next_after,
        })
    }
}
