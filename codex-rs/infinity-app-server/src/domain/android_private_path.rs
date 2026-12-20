use std::path::Path;
use std::path::PathBuf;

#[cfg(target_os = "android")]
const ANDROID_CANONICAL_DATA_PREFIX: &str = "/data/user/0/";
#[cfg(target_os = "android")]
const ANDROID_LEGACY_DATA_PREFIX: &str = "/data/data/";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AndroidPrivateDataPathAlias {
    legacy_root: String,
    canonical_root: String,
}

impl AndroidPrivateDataPathAlias {
    #[cfg(target_os = "android")]
    pub(crate) fn from_codex_home(codex_home: &Path) -> Option<Self> {
        let codex_home = codex_home.to_string_lossy();
        let rest = codex_home.strip_prefix(ANDROID_CANONICAL_DATA_PREFIX)?;
        let package_name = rest.split('/').next()?;
        if package_name.is_empty() {
            return None;
        }

        Some(Self {
            legacy_root: format!("{ANDROID_LEGACY_DATA_PREFIX}{package_name}/"),
            canonical_root: format!("{ANDROID_CANONICAL_DATA_PREFIX}{package_name}/"),
        })
    }

    #[cfg(not(target_os = "android"))]
    pub(crate) fn from_codex_home(_codex_home: &Path) -> Option<Self> {
        None
    }

    pub(crate) fn normalize_str(&self, path: &str) -> String {
        if let Some(rest) = path.strip_prefix(self.legacy_root.as_str()) {
            return format!("{}{}", self.canonical_root, rest);
        }
        path.to_string()
    }

    pub(crate) fn normalize_path(&self, path: &Path) -> PathBuf {
        PathBuf::from(self.normalize_str(path.to_string_lossy().as_ref()))
    }
}

pub(crate) fn normalize_for_current_app(path: &Path, codex_home: &Path) -> PathBuf {
    AndroidPrivateDataPathAlias::from_codex_home(codex_home)
        .map(|alias| alias.normalize_path(path))
        .unwrap_or_else(|| path.to_path_buf())
}
