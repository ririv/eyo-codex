use serde::Deserialize;
use serde::Serialize;

/// Filesystem isolation contract for processes started by an execution environment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProcessFileSystemIsolation {
    /// The executor accepts and enforces the sandbox context attached to each process.
    #[default]
    PerCommand,
    /// An external boundary, such as an Android app UID or remote account, owns isolation.
    ExternalBoundary,
}

impl ProcessFileSystemIsolation {
    // Serde 要求 `skip_serializing_if` 回调接收引用。
    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub(crate) fn is_per_command(&self) -> bool {
        *self == Self::PerCommand
    }
}
