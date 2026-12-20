//! Connects the SSH password port to the native application without routing through WebView.

use crate::transport::error::RpcBridgeError;
use infinity_execution_environments::ssh_password::PasswordStore;
use uuid::Uuid;

#[uniffi::export(callback_interface)]
pub trait NativeSshPasswordStore: Send + Sync {
    fn contains(&self, profile_id: String) -> Result<bool, RpcBridgeError>;
    fn read(&self, profile_id: String) -> Result<Option<String>, RpcBridgeError>;
    fn write(&self, profile_id: String, password: String) -> Result<(), RpcBridgeError>;
    fn remove(&self, profile_id: String) -> Result<(), RpcBridgeError>;
}

pub(super) struct UniFfiSshPasswords(pub Box<dyn NativeSshPasswordStore>);

impl PasswordStore for UniFfiSshPasswords {
    fn contains(&self, id: Uuid) -> Result<bool, String> {
        self.0
            .contains(id.to_string())
            .map_err(|error| error.to_string())
    }

    fn read(&self, id: Uuid) -> Result<Option<String>, String> {
        self.0
            .read(id.to_string())
            .map_err(|error| error.to_string())
    }

    fn write(&self, id: Uuid, password: String) -> Result<(), String> {
        self.0
            .write(id.to_string(), password)
            .map_err(|error| error.to_string())
    }

    fn remove(&self, id: Uuid) -> Result<(), String> {
        self.0
            .remove(id.to_string())
            .map_err(|error| error.to_string())
    }
}
