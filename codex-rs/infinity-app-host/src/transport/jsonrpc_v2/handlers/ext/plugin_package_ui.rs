use std::fs;
use std::io::Read;
use std::path::Path;

use base64::Engine;
use codex_app_server_protocol::{JSONRPCMessage, RequestId};
use codex_core_plugins::store::PluginStore;
use codex_plugin::PluginId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::plugin_package::{MARKETPLACE, invalid};
use super::plugin_package_manifest::read_manifest;
use crate::transport::jsonrpc_v2::{JsonRpcContext, jsonrpc_error, jsonrpc_response};

const NAMESPACE: &str = "io.github.ririv.infinity";
const LIMIT: u64 = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct InstalledParams {
    plugin_id: String,
    include_asset: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Extension {
    #[serde(default)]
    ui: Vec<Contribution>,
}

#[derive(Deserialize)]
#[serde(tag = "slot", deny_unknown_fields)]
enum Contribution {
    #[serde(rename = "shell.background")]
    ShellBackground { r#type: ImageKind, asset: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ImageKind {
    Image,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Background {
    mime_type: &'static str,
    base64: String,
}

fn background_path(manifest: &Value) -> anyhow::Result<Option<String>> {
    let Some(extension) = manifest.get("extensions").and_then(|v| v.get(NAMESPACE)) else {
        return Ok(None);
    };
    let extension: Extension = serde_json::from_value(extension.clone())?;
    let ui = extension.ui;
    anyhow::ensure!(ui.len() <= 1, "一个插件只能声明一张应用背景");
    let Some(Contribution::ShellBackground {
        r#type: ImageKind::Image,
        asset,
    }) = ui.first()
    else {
        return Ok(None);
    };
    let relative = asset
        .strip_prefix("./")
        .ok_or_else(|| anyhow::anyhow!("UI 资源必须从扩展目录使用 ./ 相对路径"))?;
    anyhow::ensure!(
        !relative.contains(['\\', ':'])
            && !relative.chars().any(char::is_control)
            && relative
                .split('/')
                .all(|segment| !matches!(segment, "" | "." | "..")),
        "UI 资源路径无效"
    );
    Ok(Some(relative.to_owned()))
}

fn load_background(
    root: &Path,
    manifest: &Value,
) -> anyhow::Result<Option<(&'static str, Vec<u8>)>> {
    let Some(relative) = background_path(manifest)? else {
        return Ok(None);
    };
    let root = root.canonicalize()?;
    let namespace_root = root.join(NAMESPACE).canonicalize()?;
    anyhow::ensure!(
        namespace_root == root.join(NAMESPACE),
        "UI 扩展目录不能重定向"
    );
    let file = namespace_root.join(relative).canonicalize()?;
    anyhow::ensure!(file.starts_with(namespace_root), "UI 资源超出扩展目录");
    anyhow::ensure!(file.is_file(), "UI 资源不是普通文件");
    let mut bytes = Vec::new();
    fs::File::open(file)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 <= LIMIT, "应用背景不能超过 2 MiB");
    let mime = match bytes.as_slice() {
        [137, b'P', b'N', b'G', 13, 10, 26, 10, ..] => "image/png",
        [255, 216, 255, ..] => "image/jpeg",
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => "image/webp",
        _ => anyhow::bail!("应用背景仅支持 PNG、JPEG 或 WebP"),
    };
    Ok(Some((mime, bytes)))
}

pub(super) fn validate(root: &Path, manifest: &Value) -> anyhow::Result<bool> {
    Ok(load_background(root, manifest)?.is_some())
}

pub(super) async fn installed(
    ctx: &JsonRpcContext,
    id: RequestId,
    params: InstalledParams,
) -> JSONRPCMessage {
    let home = ctx.codex_home.clone();
    let result = tokio::task::spawn_blocking(move || {
        let plugin = PluginId::parse(&params.plugin_id)?;
        anyhow::ensure!(
            plugin.marketplace_name == MARKETPLACE,
            "只能读取本机导入的 Agent 插件"
        );
        let store = PluginStore::try_new(home)?;
        let root = store
            .active_plugin_root(&plugin)
            .ok_or_else(|| anyhow::anyhow!("Agent 插件未安装"))?;
        let root = root.as_path().canonicalize()?;
        anyhow::ensure!(
            root.starts_with(store.root().as_path().canonicalize()?),
            "已安装插件超出插件缓存目录"
        );
        let package = read_manifest(&root)?;
        let background = if params.include_asset {
            load_background(&root, &package.raw)?
        } else {
            None
        }
        .map(|(mime_type, bytes)| Background {
            mime_type,
            base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
        Ok::<_, anyhow::Error>((
            package.manifest,
            package.features,
            package.contents,
            background,
        ))
    })
    .await;
    match result {
        Ok(Ok((manifest, features, contents, background))) => jsonrpc_response(
            id,
            json!({ "manifest": manifest, "features": features, "contents": contents, "background": background }),
        ),
        Ok(Err(error)) => jsonrpc_error(id, invalid(error)),
        Err(error) => jsonrpc_error(id, invalid(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_declared_raster_assets_under_the_extension_root() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let namespace = root.path().join(NAMESPACE);
        fs::create_dir(&namespace)?;
        fs::write(namespace.join("cover"), [255, 216, 255, 0])?;
        let manifest = |asset| {
            json!({
                "extensions": { (NAMESPACE): {
                    "ui": [{ "slot": "shell.background", "type": "image", "asset": asset }]
                }}
            })
        };
        assert!(load_background(root.path(), &json!({}))?.is_none());
        assert_eq!(
            load_background(root.path(), &manifest("./cover"))?
                .unwrap()
                .0,
            "image/jpeg"
        );
        assert!(load_background(root.path(), &manifest("./../cover")).is_err());
        fs::write(namespace.join("cover"), "<svg/>")?;
        assert!(load_background(root.path(), &manifest("./cover")).is_err());
        Ok(())
    }
}
