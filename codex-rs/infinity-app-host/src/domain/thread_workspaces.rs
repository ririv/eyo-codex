//! Validates execution roots and serializes edits against turn admission.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};

use codex_protocol::ThreadId;
use codex_utils_path_uri::{LegacyAppPathString, PathUri};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", try_from = "WorkspaceInput")]
pub(crate) struct ThreadWorkspaces {
    pub(crate) environment_id: String,
    pub(crate) cwd: PathUri,
    pub(crate) roots: Vec<PathUri>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceInput {
    environment_id: String,
    cwd: PathUri,
    roots: Vec<PathUri>,
}

impl TryFrom<WorkspaceInput> for ThreadWorkspaces {
    type Error = &'static str;

    fn try_from(input: WorkspaceInput) -> Result<Self, Self::Error> {
        if input.environment_id.is_empty() || !input.roots.contains(&input.cwd) {
            return Err("默认目录必须在当前环境的目录列表里");
        }
        let mut unique = HashSet::new();
        if !input.roots.iter().all(|root| unique.insert(root)) {
            return Err("工作区目录不可重复");
        }
        Ok(Self {
            environment_id: input.environment_id,
            cwd: input.cwd,
            roots: input.roots,
        })
    }
}

impl ThreadWorkspaces {
    pub(crate) fn from_paths(
        environment_id: String,
        cwd: String,
        roots: Vec<String>,
    ) -> Result<Self, &'static str> {
        fn parse(path: String) -> Result<PathUri, &'static str> {
            LegacyAppPathString::from_string(&path)
                .to_inferred_path_uri()
                .ok_or("工作目录必须使用目标环境的绝对路径")
        }
        WorkspaceInput {
            environment_id,
            cwd: parse(cwd)?,
            roots: roots.into_iter().map(parse).collect::<Result<_, _>>()?,
        }
        .try_into()
    }
}

/// Serializes per-thread settings edits against direct and queued turn submissions.
#[derive(Default)]
pub(crate) struct Admission {
    locks: Mutex<HashMap<ThreadId, Weak<RwLock<()>>>>,
    restore_errors: Mutex<HashMap<ThreadId, String>>,
}

impl Admission {
    fn lock(&self, id: ThreadId) -> Arc<RwLock<()>> {
        let mut locks = self.locks.lock().unwrap();
        locks.retain(|_, active| active.strong_count() != 0);
        if let Some(lock) = locks.get(&id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(RwLock::new(()));
        locks.insert(id, Arc::downgrade(&lock));
        lock
    }

    pub(crate) fn try_submit(&self, id: ThreadId) -> Option<OwnedRwLockReadGuard<()>> {
        self.lock(id).try_read_owned().ok()
    }

    pub(crate) fn try_edit(&self, id: ThreadId) -> Option<OwnedRwLockWriteGuard<()>> {
        self.lock(id).try_write_owned().ok()
    }

    pub(crate) async fn edit(&self, id: ThreadId) -> OwnedRwLockWriteGuard<()> {
        self.lock(id).write_owned().await
    }

    pub(crate) fn record_restore(&self, id: ThreadId, error: Option<String>) {
        let mut errors = self.restore_errors.lock().unwrap();
        match error {
            Some(error) => {
                errors.insert(id, error);
            }
            None => {
                errors.remove(&id);
            }
        }
    }

    pub(crate) fn restore_error(&self, id: ThreadId) -> Option<String> {
        self.restore_errors.lock().unwrap().get(&id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_edit_does_not_admit_messages_for_that_conversation() {
        let first = ThreadId::new();
        let other = ThreadId::new();
        let admission = Admission::default();
        let edit = admission.try_edit(first).unwrap();
        assert!(admission.try_submit(first).is_none());
        assert!(admission.try_submit(other).is_some());
        drop(edit);
        let submit = admission.try_submit(first).unwrap();
        assert!(admission.try_edit(first).is_none());
        drop(submit);
        assert!(admission.try_edit(first).is_some());
    }
}
