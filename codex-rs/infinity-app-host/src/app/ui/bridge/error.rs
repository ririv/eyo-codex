use crate::app::global_state::GlobalStateError;
use crate::domain::storage::StorageError;

#[derive(Debug)]
pub enum UiBridgeError {
    UnknownMethod { method: String },
    MissingArg { label: String },
    InvalidArgs { reason: String },
    GlobalState(GlobalStateError),
    Storage(StorageError),
    Internal(String),
}

impl std::fmt::Display for UiBridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownMethod { method } => write!(f, "Unknown method: {method}"),
            Self::MissingArg { label } => write!(f, "Missing {label}"),
            Self::InvalidArgs { reason } => write!(f, "Invalid args: {reason}"),
            Self::GlobalState(err) => write!(f, "{err}"),
            Self::Storage(err) => write!(f, "{err}"),
            Self::Internal(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for UiBridgeError {}

impl From<GlobalStateError> for UiBridgeError {
    fn from(err: GlobalStateError) -> Self {
        Self::GlobalState(err)
    }
}

impl From<StorageError> for UiBridgeError {
    fn from(err: StorageError) -> Self {
        Self::Storage(err)
    }
}

impl From<String> for UiBridgeError {
    fn from(message: String) -> Self {
        Self::Internal(message)
    }
}
