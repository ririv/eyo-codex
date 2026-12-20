//! Adapts the UniFFI callback to the shared client-tool registration.

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use super::client_tools::{
    CatalogGroup, ClientToolCallback, ClientToolRequest, ClientToolResult, ClientTools,
};
use crate::transport::error::RpcBridgeError;

/// Executes a tool on the platform that owns its permissions and resources.
#[uniffi::export(callback_interface)]
#[async_trait::async_trait]
pub trait PlatformToolCallback: Send + Sync {
    async fn execute(&self, request_json: String) -> Result<String, RpcBridgeError>;
    async fn execute_command(
        &self,
        command: String,
        cwd: String,
        timeout_ms: Option<u64>,
        observation: Arc<EmbeddedCommandObservation>,
    ) -> Result<String, RpcBridgeError>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum EmbeddedCommandExecution {
    App,
    Worker,
}

/// Carries execution context and streams output to the originating tool call.
#[derive(uniffi::Object)]
pub struct EmbeddedCommandObservation {
    pub(crate) execution: EmbeddedCommandExecution,
    pub(crate) cancellation: CancellationToken,
    pub(crate) output: UnboundedSender<(bool, Vec<u8>)>,
}

#[uniffi::export]
impl EmbeddedCommandObservation {
    pub fn execution(&self) -> EmbeddedCommandExecution {
        self.execution
    }

    pub fn send_output(&self, is_stderr: bool, bytes: Vec<u8>) {
        let _ = self.output.send((is_stderr, bytes));
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled() || self.output.is_closed()
    }
}

/// Holds the single host-lifetime registration created by the platform.
#[derive(Default)]
pub(crate) struct PlatformToolAttachment(Mutex<Option<Arc<dyn PlatformToolCallback>>>);

impl PlatformToolAttachment {
    pub(crate) fn attach(
        &self,
        tools: &ClientTools,
        catalog_json: &str,
        callback: Arc<dyn PlatformToolCallback>,
    ) -> Result<(), RpcBridgeError> {
        let mut attached = self.0.lock().unwrap();
        if attached.is_some() {
            return Err(RpcBridgeError::Internal("平台工具已经登记".into()));
        }
        let catalog = serde_json::from_str::<Vec<CatalogGroup>>(catalog_json)?;
        tools.register(
            catalog,
            |_| true,
            Arc::new(PlatformCallback(Arc::clone(&callback))),
        )?;
        *attached = Some(callback);
        Ok(())
    }

    pub(crate) fn callback(&self) -> Option<Arc<dyn PlatformToolCallback>> {
        self.0.lock().unwrap().clone()
    }
}

struct PlatformCallback(Arc<dyn PlatformToolCallback>);

#[async_trait::async_trait]
impl ClientToolCallback for PlatformCallback {
    async fn execute(&self, request: ClientToolRequest) -> ClientToolResult {
        let request_json = serde_json::to_string(&request).map_err(|error| error.to_string())?;
        let response = self
            .0
            .execute(request_json)
            .await
            .map_err(|error| error.to_string())?;
        serde_json::from_str(&response).map_err(|_| "平台工具结果格式无效".into())
    }
}
