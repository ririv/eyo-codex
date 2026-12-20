use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, JSONRPCRequest, RequestId};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::plugin_package_features::PackageFeatures;
use super::plugin_package_manifest::{PackageManifest, read_manifest};
use crate::transport::jsonrpc_v2::{
    INVALID_PARAMS_ERROR_CODE, JsonRpcContext, jsonrpc_error, jsonrpc_response,
};

pub(super) const MARKETPLACE: &str = "infinity-local";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ReviewParams {
    directory: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct InstallParams {
    directory: PathBuf,
    fingerprint: String,
}

struct PackageReview {
    manifest: PackageManifest,
    name: String,
    fingerprint: String,
    mcp: Option<Value>,
    features: PackageFeatures,
}

pub(super) fn invalid(message: impl ToString) -> JSONRPCErrorError {
    JSONRPCErrorError {
        code: INVALID_PARAMS_ERROR_CODE,
        message: message.to_string(),
        data: None,
    }
}

fn read_package(source: &Path, stage: &Path) -> anyhow::Result<PackageReview> {
    anyhow::ensure!(
        source.is_absolute() && source.is_dir(),
        "请选择本机的 Agent 插件目录"
    );
    let source = source.canonicalize()?;
    fs::create_dir_all(stage)?;
    let stage = stage.canonicalize()?;
    anyhow::ensure!(
        !stage.starts_with(&source),
        "不能导入包含临时目录的上级目录"
    );
    let mut state = PackageCopy {
        digest: Sha256::new(),
    };
    state.visit(&source, Path::new(""), &stage)?;
    let package = read_manifest(&stage)?;
    let name = package.manifest.name.clone();
    codex_plugin::validate_plugin_segment(&name, "plugin name")
        .map_err(|error| anyhow::anyhow!("插件名称无效：{error}"))?;
    Ok(PackageReview {
        manifest: package.manifest,
        name,
        fingerprint: format!("{:x}", state.digest.finalize()),
        mcp: package.mcp,
        features: package.features,
    })
}

fn review_package(source: &Path) -> anyhow::Result<PackageReview> {
    let snapshot = tempfile::tempdir()?;
    read_package(source, snapshot.path())
}

struct PackageCopy {
    digest: Sha256,
}

impl PackageCopy {
    fn visit(&mut self, root: &Path, dir: &Path, stage: &Path) -> anyhow::Result<()> {
        let mut entries = fs::read_dir(root.join(dir))?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("插件文件名必须是 UTF-8"))?;
            if name == ".git" {
                continue;
            }
            anyhow::ensure!(
                !name.contains(['\\', ':']) && !name.chars().any(char::is_control),
                "插件路径无效：{name}"
            );
            let relative = dir.join(name);
            let kind = entry.file_type()?;
            if kind.is_dir() {
                self.visit(root, &relative, stage)?;
            } else {
                anyhow::ensure!(
                    kind.is_file(),
                    "插件只能包含普通文件：{}",
                    relative.display()
                );
                let path = entry.path().canonicalize()?;
                anyhow::ensure!(path.starts_with(root), "插件文件超出所选目录");
                self.copy_file(&path, &relative, stage)?;
            }
        }
        Ok(())
    }

    fn copy_file(&mut self, path: &Path, relative: &Path, stage: &Path) -> anyhow::Result<()> {
        let mut file = fs::File::open(path)?;
        let metadata = file.metadata()?;
        anyhow::ensure!(metadata.is_file(), "插件文件必须是普通文件");
        let path_text = relative
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("插件路径必须是 UTF-8"))?;
        self.digest.update((path_text.len() as u64).to_le_bytes());
        self.digest.update(path_text.as_bytes());
        self.digest.update(metadata.len().to_le_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            self.digest
                .update((metadata.permissions().mode() & 0o111).to_le_bytes());
        }
        let target = stage.join(relative);
        fs::create_dir_all(
            target
                .parent()
                .ok_or_else(|| anyhow::anyhow!("插件路径无效"))?,
        )?;
        let mut output = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(target)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            output.set_permissions(fs::Permissions::from_mode(
                0o600 | (metadata.permissions().mode() & 0o111),
            ))?;
        }
        let mut buffer = [0_u8; 32 * 1024];
        let mut bytes = 0_u64;
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            bytes += count as u64;
            anyhow::ensure!(bytes <= metadata.len(), "审查时插件文件发生变化");
            let chunk = &buffer[..count];
            self.digest.update(chunk);
            output.write_all(chunk)?;
        }
        anyhow::ensure!(bytes == metadata.len(), "审查时插件文件发生变化");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_utils_plugins::AGENT_PLUGIN_SCHEMA_URI as MANIFEST_SCHEMA;

    fn fixture() -> anyhow::Result<tempfile::TempDir> {
        let source = tempfile::tempdir()?;
        fs::write(
            source.path().join("plugin.json"),
            json!({
                "$schema": MANIFEST_SCHEMA, "name": "sample", "version": "1.0.0",
            })
            .to_string(),
        )?;
        fs::create_dir(source.path().join("bin"))?;
        fs::write(source.path().join("bin/server"), "#!/bin/sh\n")?;
        fs::write(
            source.path().join("mcp.json"),
            json!({
                "$schema": "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json",
                "mcpServers": { "sample": { "type": "stdio", "command": "./bin/server" } },
            })
            .to_string(),
        )?;
        Ok(source)
    }

    #[test]
    fn stages_the_same_package_cleared_by_review() -> anyhow::Result<()> {
        let source = fixture()?;
        let home = tempfile::tempdir()?;
        let package = review_package(source.path())?;
        let (staging, catalog, name) = stage_package(
            InstallParams {
                directory: source.path().to_owned(),
                fingerprint: package.fingerprint.clone(),
            },
            home.path(),
        )?;
        assert_eq!(name, "sample");
        assert_eq!(
            review_package(&staging.path().join("package"))?.fingerprint,
            package.fingerprint
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(catalog)?)?["plugins"][0]["source"],
            "./package"
        );
        fs::write(source.path().join("bin/server"), "#!/bin/sh\nexit 1\n")?;
        let result = stage_package(
            InstallParams {
                directory: source.path().to_owned(),
                fingerprint: package.fingerprint,
            },
            home.path(),
        );
        assert!(result.is_err_and(|error| error.to_string().contains("插件内容已变化")));
        Ok(())
    }

    #[test]
    fn explicitly_rejects_host_declarations_and_unsupported_transports() -> anyhow::Result<()> {
        let source = fixture()?;
        fs::write(
            source.path().join("mcp.json"),
            json!({
                "$schema": "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json",
                "mcpServers": { "sample": { "type": "sse", "url": "https://example.invalid/mcp" } },
            })
            .to_string(),
        )?;
        assert!(
            review_package(source.path()).is_err_and(|error| error.to_string().contains("SSE"))
        );
        fs::write(source.path().join("plugin.json"), json!({
            "$schema": MANIFEST_SCHEMA, "name": "sample",
            "extensions": { "com.infinity.runtime": { "runtime": "dynamic", "host": "./host.js" } },
        }).to_string())?;
        assert!(
            review_package(source.path())
                .is_err_and(|error| error.to_string().contains("运行时声明"))
        );
        Ok(())
    }

    #[test]
    fn reviews_legacy_claude_manifest_and_mcp_without_running_commands() -> anyhow::Result<()> {
        let source = tempfile::tempdir()?;
        let root = source.path();
        fs::create_dir(root.join(".claude-plugin"))?;
        fs::create_dir_all(root.join("my-skills/example"))?;
        fs::write(
            root.join(".claude-plugin/plugin.json"),
            json!({"name":"legacy-example","skills":"./my-skills"}).to_string(),
        )?;
        fs::write(
            root.join("my-skills/example/SKILL.md"),
            "---\nname: example\ndescription: Example.\n---\n",
        )?;
        fs::write(
            root.join(".mcp.json"),
            json!({"example":{"command":"do-not-execute-this"}}).to_string(),
        )?;
        let package = review_package(root)?;
        assert_eq!(package.manifest.name, "legacy-example");
        assert!(package.features.has_skills);
        assert!(package.features.has_mcp);
        Ok(())
    }

    #[test]
    fn distinguishes_explicit_hooks_from_ignored_root_and_legacy_hooks() -> anyhow::Result<()> {
        let source = fixture()?;
        let root = source.path();
        let hooks = json!({"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"do-not-execute-this"}]}]}});
        fs::create_dir_all(root.join("hooks"))?;
        fs::write(root.join("hooks/hooks.json"), hooks.to_string())?;
        fs::write(root.join("hooks.json"), hooks.to_string())?;
        fs::create_dir(root.join(".claude-plugin"))?;
        fs::write(
            root.join(".claude-plugin/plugin.json"),
            r#"{"name":"legacy"}"#,
        )?;
        assert!(!review_package(root)?.features.has_hooks);

        fs::write(
            root.join("plugin.json"),
            json!({
                "$schema": MANIFEST_SCHEMA, "name": "sample",
                "extensions": { "com.openai": { "hooks": "./hooks.json" } }
            })
            .to_string(),
        )?;
        assert!(review_package(root)?.features.has_hooks);
        assert_eq!(
            serde_json::to_value(read_manifest(root)?.contents)?["hookEvents"],
            json!(["preToolUse"])
        );

        fs::write(root.join("plugin.json"), json!({
            "$schema": "https://agent-plugins.org/schemas/9.0.0/plugin.schema.json", "name": "sample"
        }).to_string())?;
        assert!(review_package(root).is_err_and(|error| error.to_string().contains("版本")));
        Ok(())
    }
}

pub(super) async fn review(id: RequestId, params: ReviewParams) -> JSONRPCMessage {
    match tokio::task::spawn_blocking(move || review_package(&params.directory)).await {
        Ok(Ok(package)) => jsonrpc_response(
            id,
            json!({
                "manifest": package.manifest, "fingerprint": package.fingerprint, "mcp": package.mcp,
                "features": package.features,
            }),
        ),
        Ok(Err(error)) => jsonrpc_error(id, invalid(error)),
        Err(error) => jsonrpc_error(id, invalid(error)),
    }
}

fn stage_package(
    params: InstallParams,
    home: &Path,
) -> anyhow::Result<(tempfile::TempDir, PathBuf, String)> {
    let staging = home.join("infinity-plugin-staging");
    fs::create_dir_all(&staging)?;
    let stage = tempfile::Builder::new()
        .prefix("infinity-plugin-")
        .tempdir_in(staging)?;
    let package_dir = stage.path().join("package");
    let package = read_package(&params.directory, &package_dir)?;
    anyhow::ensure!(
        package.fingerprint == params.fingerprint,
        "插件内容已变化，请重新审查"
    );
    let catalog = stage.path().join(".agents/plugins/marketplace.json");
    fs::create_dir_all(
        catalog
            .parent()
            .ok_or_else(|| io::Error::other("marketplace path"))?,
    )?;
    fs::write(
        &catalog,
        serde_json::to_vec(&json!({
            "name": MARKETPLACE,
            "plugins": [{"name": package.name, "source": "./package"}],
        }))?,
    )?;
    Ok((stage, catalog, package.name))
}

pub(super) async fn install(
    ctx: &JsonRpcContext,
    id: RequestId,
    connection: u64,
    params: InstallParams,
) -> JSONRPCMessage {
    let home = ctx.codex_home.clone();
    let (_stage, catalog, name) =
        match tokio::task::spawn_blocking(move || stage_package(params, &home)).await {
            Ok(Ok(staged)) => staged,
            Ok(Err(error)) => return jsonrpc_error(id, invalid(error)),
            Err(error) => return jsonrpc_error(id, invalid(error)),
        };
    let response = ctx
        .jsonrpc_state
        .upstream
        .request(
            connection,
            JSONRPCRequest {
                id: id.clone(),
                method: "plugin/install".into(),
                params: Some(json!({"marketplacePath": catalog, "pluginName": name})),
                trace: None,
            },
        )
        .await;
    match response {
        JSONRPCMessage::Response(response) => jsonrpc_response(
            id,
            json!({
                "pluginId": format!("{name}@{MARKETPLACE}"), "installation": response.result,
            }),
        ),
        other => other,
    }
}
