use std::path::{Path, PathBuf};

use codex_app_server_protocol::HookEventName;
use codex_config::HooksFile;
use codex_core_plugins::manifest::{
    PluginManifestHooks, PluginManifestMcpServers, load_plugin_manifest,
};
use codex_utils_plugins::{
    AGENT_PLUGIN_MANIFEST_RELATIVE_PATH, AgentPluginSchemaStatus, agent_plugin_schema_status,
    find_plugin_manifest_path,
};
use serde::Serialize;
use serde_json::Value;

use super::plugin_package_features::{
    PackageContents, PackageFeatures, read_contents, read_package_json,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PackageManifest {
    pub(super) name: String,
    display_name: String,
    version: Option<String>,
    description: Option<String>,
    author: Option<PackageAuthor>,
    license: Option<String>,
}

#[derive(Serialize)]
struct PackageAuthor {
    name: String,
}

pub(super) struct PackageManifestReview {
    pub(super) manifest: PackageManifest,
    pub(super) raw: Value,
    pub(super) mcp: Option<Value>,
    pub(super) features: PackageFeatures,
    pub(super) contents: PackageContents,
}

pub(super) fn read_manifest(root: &Path) -> anyhow::Result<PackageManifestReview> {
    let root_manifest = root.join(AGENT_PLUGIN_MANIFEST_RELATIVE_PATH);
    if let Ok(meta) = root_manifest.symlink_metadata() {
        anyhow::ensure!(meta.len() <= 1024 * 1024, "插件清单超过 1 MiB");
    }
    let path = find_plugin_manifest_path(root)
        .ok_or_else(|| anyhow::anyhow!("未找到 Codex 支持的插件清单"))?;
    let raw = read_package_json(&path)?.ok_or_else(|| anyhow::anyhow!("插件清单不存在"))?;
    let standard = path == root_manifest;
    if standard {
        anyhow::ensure!(
            agent_plugin_schema_status(&raw.to_string()) == AgentPluginSchemaStatus::Supported,
            "Codex 不支持此 Agent Plugins 清单版本"
        );
    }
    anyhow::ensure!(
        raw.pointer("/extensions/com.infinity.runtime").is_none(),
        "插件不接受 Eyo JS 运行时声明；Agent 工具使用 MCP"
    );
    let resolved =
        load_plugin_manifest(root).ok_or_else(|| anyhow::anyhow!("Codex 无法解析插件清单"))?;
    let has_background = super::plugin_package_ui::validate(root, &raw)?;
    let mcp = match &resolved.paths.mcp_servers {
        Some(PluginManifestMcpServers::Object(document)) => Some(serde_json::from_str(document)?),
        Some(PluginManifestMcpServers::Path(path)) => read_component_json(root, path.as_path())?,
        None if !standard => read_component_json(root, &root.join(".mcp.json"))?,
        None => None,
    };
    let mcp_servers = mcp
        .as_ref()
        .map(|document| {
            let document = document.to_string();
            let outcome = if standard {
                codex_mcp::parse_agent_plugin_mcp_config(
                    root,
                    &root.join(".plugin-data"),
                    &document,
                )?
            } else {
                codex_mcp::parse_plugin_mcp_config(root, &document)?
            };
            anyhow::ensure!(
                outcome.errors.is_empty(),
                "MCP 配置无效：{}",
                outcome
                    .errors
                    .iter()
                    .map(|error| format!("{}: {}", error.name, error.message))
                    .collect::<Vec<_>>()
                    .join("；")
            );
            let mut names: Vec<_> = outcome.servers.into_keys().collect();
            names.sort_unstable();
            Ok::<_, anyhow::Error>(names)
        })
        .transpose()?
        .unwrap_or_default();

    let display_name = resolved.display_name().to_owned();
    let hook_events = read_hook_events(root, resolved.paths.hooks, standard)?;
    let skill_roots: Vec<PathBuf> = if resolved.paths.skills.is_empty() {
        vec![root.join("skills")]
    } else {
        resolved
            .paths
            .skills
            .iter()
            .map(|path| path.as_path().to_owned())
            .collect()
    };
    for path in &skill_roots {
        ensure_component_path(root, path)?;
    }
    let contents = read_contents(&skill_roots, mcp_servers, hook_events, has_background)?;
    let features = contents.features();
    let manifest = PackageManifest {
        display_name,
        name: resolved.name,
        version: resolved.version,
        description: resolved.description,
        author: raw
            .pointer("/author/name")
            .and_then(Value::as_str)
            .or_else(|| resolved.interface.as_ref()?.developer_name.as_deref())
            .map(|name| PackageAuthor {
                name: name.to_owned(),
            }),
        license: raw
            .get("license")
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    Ok(PackageManifestReview {
        manifest,
        raw,
        mcp,
        features,
        contents,
    })
}

fn ensure_component_path(root: &Path, path: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(path.starts_with(root), "插件组件路径超出插件目录");
    // Installed plugins may use different on-disk provenance from our reviewed snapshot.
    let relative = path.strip_prefix(root)?;
    let mut current = root.to_owned();
    for component in relative.components() {
        anyhow::ensure!(
            matches!(component, std::path::Component::Normal(_)),
            "插件组件路径无效"
        );
        current.push(component);
        match current.symlink_metadata() {
            Ok(meta) => anyhow::ensure!(!meta.is_symlink(), "插件组件路径不能包含符号链接"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn read_component_json(root: &Path, path: &Path) -> anyhow::Result<Option<Value>> {
    ensure_component_path(root, path)?;
    read_package_json(path)
}

fn read_hook_events(
    root: &Path,
    hooks: Option<PluginManifestHooks>,
    standard: bool,
) -> anyhow::Result<Vec<HookEventName>> {
    fn read_file(root: &Path, path: &Path) -> anyhow::Result<Option<HooksFile>> {
        Ok(read_component_json(root, path)?
            .map(serde_json::from_value)
            .transpose()?)
    }

    let files = match hooks {
        Some(PluginManifestHooks::Inline(files)) => files,
        Some(PluginManifestHooks::Paths(paths)) => {
            let mut files = Vec::new();
            for path in paths {
                files.extend(read_file(root, path.as_path())?);
            }
            files
        }
        None if !standard => read_file(root, &root.join("hooks/hooks.json"))?
            .into_iter()
            .collect(),
        None => Vec::new(),
    };
    let mut events = Vec::new();
    for file in files {
        for (event, groups) in file.hooks.into_matcher_groups() {
            let event = event.into();
            if groups.iter().any(|group| !group.hooks.is_empty()) && !events.contains(&event) {
                events.push(event);
            }
        }
    }
    Ok(events)
}
