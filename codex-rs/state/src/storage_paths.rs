//! Host-provided encoding for paths that cross a local persistence boundary.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoredPathKind {
    WorkingDirectory,
    Rollout,
}

pub trait StoragePathPolicy: Send + Sync + 'static {
    fn encode(&self, kind: StoredPathKind, path: &Path) -> PathBuf;
    fn decode(&self, kind: StoredPathKind, path: &Path) -> PathBuf;

    /// Matches old representations when comparing a directory in SQLite.
    fn legacy_cwd_globs(&self, _path: &Path) -> Vec<String> {
        Vec::new()
    }
}

type Registration = (PathBuf, Weak<dyn StoragePathPolicy>);
static POLICIES: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

/// The host holds this lease for as long as it serves the specified storage roots.
pub struct StoragePathLease(Arc<dyn StoragePathPolicy>);

impl StoragePathLease {
    pub fn register(
        roots: impl IntoIterator<Item = PathBuf>,
        policy: impl StoragePathPolicy,
    ) -> Self {
        let policy: Arc<dyn StoragePathPolicy> = Arc::new(policy);
        let mut registrations = POLICIES.lock().expect("storage path registry poisoned");
        registrations.extend(
            roots
                .into_iter()
                .map(|root| (root, Arc::downgrade(&policy))),
        );
        Self(policy)
    }
}

impl Drop for StoragePathLease {
    fn drop(&mut self) {
        let this = Arc::downgrade(&self.0);
        POLICIES
            .lock()
            .expect("storage path registry poisoned")
            .retain(|(_, policy)| !policy.ptr_eq(&this));
    }
}

pub fn storage_path_policy(owner_path: &Path) -> Option<Arc<dyn StoragePathPolicy>> {
    POLICIES
        .lock()
        .expect("storage path registry poisoned")
        .iter()
        .rev()
        .find_map(|(root, policy)| {
            owner_path
                .starts_with(root)
                .then(|| policy.upgrade())
                .flatten()
        })
}
