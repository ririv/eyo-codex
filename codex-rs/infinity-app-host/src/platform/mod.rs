#[cfg(target_os = "android")]
pub mod android;

#[cfg(feature = "desktop")]
pub mod desktop;

#[cfg(target_os = "ios")]
mod ios;

#[cfg(any(target_os = "ios", test))]
pub(crate) mod ios_persisted_paths;

#[cfg(any(
    target_os = "ios",
    target_os = "macos",
    target_os = "linux",
    target_os = "windows"
))]
pub(crate) mod ssh_passwords;

#[cfg(target_os = "ios")]
pub(crate) use ios::DEFAULT_LOCAL_PROCESS_EXECUTION;
#[cfg(target_os = "ios")]
pub(crate) use ios::validate_local_process_execution;

#[cfg(not(target_os = "ios"))]
use crate::app::global_state::LocalProcessExecution;

#[cfg(not(target_os = "ios"))]
pub(crate) const DEFAULT_LOCAL_PROCESS_EXECUTION: LocalProcessExecution =
    LocalProcessExecution::Enabled;

#[cfg(not(target_os = "ios"))]
pub(crate) const fn validate_local_process_execution(
    _execution: LocalProcessExecution,
) -> Result<(), &'static str> {
    Ok(())
}
