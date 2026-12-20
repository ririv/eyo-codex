#[derive(Debug, thiserror::Error)]
pub enum RpcBridgeError {
    #[error("Internal error: {0}")]
    Internal(String),
}

impl From<serde_json::Error> for RpcBridgeError {
    fn from(error: serde_json::Error) -> Self {
        Self::Internal(format!("serialization failed: {error}"))
    }
}
