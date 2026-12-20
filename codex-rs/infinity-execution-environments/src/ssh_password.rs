//! Platform-owned secure storage for saved SSH passwords.

use serde::Serialize;
use uuid::Uuid;

/// The native adapter stores secrets locally and never exposes them to the web client.
pub trait PasswordStore: Send + Sync {
    fn contains(&self, id: Uuid) -> Result<bool, String>;
    fn read(&self, id: Uuid) -> Result<Option<String>, String>;
    fn write(&self, id: Uuid, password: String) -> Result<(), String>;
    fn remove(&self, id: Uuid) -> Result<(), String>;
}

#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PasswordStatus {
    Unsupported,
    Unavailable { message: String },
    NotSaved,
    Saved,
}
