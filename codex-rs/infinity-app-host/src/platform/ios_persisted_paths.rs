//! Stores iOS-owned paths relative to their App Group root.

use crate::domain::workspace::STANDALONE_WORKSPACES_DIR;
#[cfg(target_os = "ios")]
use anyhow::Context;
#[cfg(target_os = "ios")]
use codex_state::storage_paths::StoragePathLease;
use codex_state::storage_paths::{StoragePathPolicy, StoredPathKind};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

const APP_GROUP_REF: &str = "@app-group";

struct AppGroupPaths {
    root: PathBuf,
    home_name: OsString,
}

#[cfg(target_os = "ios")]
pub(crate) fn register(codex_home: &Path, sqlite_home: &Path) -> anyhow::Result<StoragePathLease> {
    let root = codex_home
        .parent()
        .context("会话目录缺少 App Group 父目录")?
        .canonicalize()?;
    let home_name = codex_home
        .file_name()
        .context("会话主目录缺少目录名")?
        .to_owned();
    let physical_home = root.join(&home_name);
    Ok(StoragePathLease::register(
        [
            codex_home.to_path_buf(),
            sqlite_home.to_path_buf(),
            physical_home,
        ],
        AppGroupPaths { root, home_name },
    ))
}

impl AppGroupPaths {
    fn owns(&self, kind: StoredPathKind, relative: &Path) -> bool {
        // 只转换宿主分配的工作目录和会话文件，不改用户在系统选择器里选的路径。
        if !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return false;
        }
        match kind {
            StoredPathKind::WorkingDirectory => {
                if relative == Path::new("workspace") {
                    return true;
                }
                let Ok(id) = relative.strip_prefix(STANDALONE_WORKSPACES_DIR) else {
                    return false;
                };
                let Some(id) = id.to_str().and_then(|text| Uuid::parse_str(text).ok()) else {
                    return false;
                };
                id.get_version_num() == 4
                    && relative == Path::new(STANDALONE_WORKSPACES_DIR).join(id.to_string())
            }
            StoredPathKind::Rollout => {
                let Ok(history) = relative.strip_prefix(&self.home_name) else {
                    return false;
                };
                let Some(filename) = history.file_name().and_then(OsStr::to_str) else {
                    return false;
                };
                (history.starts_with("sessions") || history.starts_with("archived_sessions"))
                    && filename.starts_with("rollout-")
                    && (filename.ends_with(".jsonl") || filename.ends_with(".jsonl.zst"))
            }
        }
    }
}

impl StoragePathPolicy for AppGroupPaths {
    fn encode(&self, kind: StoredPathKind, path: &Path) -> PathBuf {
        if let Ok(relative) = path.strip_prefix(&self.root)
            && self.owns(kind, relative)
        {
            return Path::new(APP_GROUP_REF).join(relative);
        }
        path.to_path_buf()
    }

    fn decode(&self, kind: StoredPathKind, path: &Path) -> PathBuf {
        if let Ok(relative) = path.strip_prefix(APP_GROUP_REF)
            && self.owns(kind, relative)
        {
            return self.root.join(relative);
        }
        path.to_path_buf()
    }
}

#[cfg(test)]
mod tests;
