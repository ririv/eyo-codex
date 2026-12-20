//! Uses Windows Credential Manager with machine-local user persistence.

use std::{io, ptr, slice};
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::ERROR_NOT_FOUND,
    Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    },
};

fn target(id: Uuid) -> Vec<u16> {
    format!("{}/{id}", super::SERVICE)
        .encode_utf16()
        .chain([0])
        .collect()
}

fn failure(error: io::Error) -> String {
    format!("无法访问 Windows 凭据管理器：{error}")
}

fn not_found(error: &io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_NOT_FOUND as i32)
}

struct NativeCredential(*mut CREDENTIALW);

impl Drop for NativeCredential {
    fn drop(&mut self) {
        // CredReadW 返回的缓冲区必须由 CredFree 释放。
        unsafe { CredFree(self.0.cast()) };
    }
}

pub(super) fn read(id: Uuid) -> Result<Option<String>, String> {
    let target = target(id);
    let mut credential = ptr::null_mut();
    // target 是以 NUL 结尾的 UTF-16，出参由系统分配。
    if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
        let error = io::Error::last_os_error();
        return if not_found(&error) {
            Ok(None)
        } else {
            Err(failure(error))
        };
    }
    let credential = NativeCredential(credential);
    let entry = unsafe { &*credential.0 };
    if entry.CredentialBlob.is_null() || entry.CredentialBlobSize == 0 {
        return Err("Windows 凭据中的 SSH 密码格式无效".into());
    }
    // 凭据缓冲区至少在 NativeCredential 被释放前有效。
    let bytes =
        unsafe { slice::from_raw_parts(entry.CredentialBlob, entry.CredentialBlobSize as usize) };
    std::str::from_utf8(bytes)
        .map(|value| Some(value.to_owned()))
        .map_err(|_| "Windows 凭据中的 SSH 密码格式无效".into())
}

pub(super) fn write(id: Uuid, password: &str) -> Result<(), String> {
    let mut target = target(id);
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: password.len().try_into().map_err(|_| "SSH 密码过长")?,
        CredentialBlob: password.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // CredWriteW 同步读取这些字段，不接管或修改密码内存。
    if unsafe { CredWriteW(&credential, 0) } == 0 {
        return Err(failure(io::Error::last_os_error()));
    }
    Ok(())
}

pub(super) fn remove(id: Uuid) -> Result<(), String> {
    let target = target(id);
    // target 是以 NUL 结尾的 UTF-16，在调用期间有效。
    if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if not_found(&error) {
        Ok(())
    } else {
        Err(failure(error))
    }
}
