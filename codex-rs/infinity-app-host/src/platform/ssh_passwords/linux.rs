//! Uses the login session's persistent Secret Service collection directly.

use keyring::{Entry, Error, secret_service::SsCredential};
use uuid::Uuid;

fn entry(id: Uuid) -> Result<Entry, String> {
    // 不使用进程的默认 keyring：上游可能启用带内核缓存的组合实现。
    let credential =
        SsCredential::new_with_target(None, super::SERVICE, &id.to_string()).map_err(failure)?;
    Ok(Entry::new_with_credential(Box::new(credential)))
}

fn failure(_: Error) -> String {
    "无法访问 Linux Secret Service 密钥环，请确认当前桌面会话已启用并解锁密钥环".into()
}

pub(super) fn read(id: Uuid) -> Result<Option<String>, String> {
    match entry(id)?.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(Error::NoEntry) => Ok(None),
        Err(error) => Err(failure(error)),
    }
}

pub(super) fn write(id: Uuid, password: &str) -> Result<(), String> {
    entry(id)?.set_password(password).map_err(failure)
}

pub(super) fn remove(id: Uuid) -> Result<(), String> {
    match entry(id)?.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(error) => Err(failure(error)),
    }
}
