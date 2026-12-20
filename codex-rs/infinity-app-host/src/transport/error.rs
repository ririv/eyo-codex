#[derive(uniffi::Error, Debug, thiserror::Error)]
pub enum RpcBridgeError {
    #[error("Not initialized")]
    NotInitialized,
    #[error("Internal error: {0}")]
    Internal(String),
}

impl From<crate::global_state::GlobalStateError> for RpcBridgeError {
    fn from(err: crate::global_state::GlobalStateError) -> Self {
        match err {
            crate::global_state::GlobalStateError::NotInitialized => Self::NotInitialized,
        }
    }
}

impl From<serde_json::Error> for RpcBridgeError {
    fn from(err: serde_json::Error) -> Self {
        Self::Internal(format!("serialization failed: {err}"))
    }
}
