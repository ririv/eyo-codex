//! Selects a persistent system credential store without a file or in-memory fallback.

use infinity_execution_environments::ssh_password::PasswordStore;
use uuid::Uuid;

#[cfg(any(target_os = "ios", target_os = "macos"))]
#[path = "ssh_passwords/apple.rs"]
mod native;
#[cfg(target_os = "linux")]
#[path = "ssh_passwords/linux.rs"]
mod native;
#[cfg(target_os = "windows")]
#[path = "ssh_passwords/windows.rs"]
mod native;

const SERVICE: &str = "com.ririv.infinity.ssh";

pub(crate) struct SystemSshPasswords;

impl PasswordStore for SystemSshPasswords {
    fn contains(&self, id: Uuid) -> Result<bool, String> {
        native::read(id).map(|password| password.is_some())
    }

    fn read(&self, id: Uuid) -> Result<Option<String>, String> {
        native::read(id)
    }

    fn write(&self, id: Uuid, password: String) -> Result<(), String> {
        native::write(id, &password)
    }

    fn remove(&self, id: Uuid) -> Result<(), String> {
        native::remove(id)
    }
}
