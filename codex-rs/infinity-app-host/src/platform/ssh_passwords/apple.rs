//! Stores passwords in a local Apple Keychain item.

#[cfg(target_os = "ios")]
use core_foundation::data::CFData;
#[cfg(target_os = "ios")]
use security_framework::{
    access_control::{ProtectionMode, SecAccessControl},
    item::{ItemClass, ItemSearchOptions, ItemUpdateOptions, ItemUpdateValue, update_item},
};
use security_framework::{
    base::Error,
    passwords::{self, PasswordOptions},
};
use uuid::Uuid;

const ITEM_NOT_FOUND: i32 = -25300;

fn options(id: Uuid) -> PasswordOptions {
    let mut options = PasswordOptions::new_generic_password(super::SERVICE, &id.to_string());
    // macOS 的 Rust 桌面宿主可能不随 App Bundle 签名；直接使用用户的登录钥匙串。
    #[cfg(target_os = "ios")]
    options.use_protected_keychain();
    options.set_access_synchronized(Some(false));
    options
}

fn failure(error: Error) -> String {
    format!("无法访问系统钥匙串（OSStatus {}）", error.code())
}

pub(super) fn read(id: Uuid) -> Result<Option<String>, String> {
    match passwords::generic_password(options(id)) {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| "钥匙串中的 SSH 密码格式无效".into()),
        Err(error) if error.code() == ITEM_NOT_FOUND => Ok(None),
        Err(error) => Err(failure(error)),
    }
}

pub(super) fn write(id: Uuid, password: &str) -> Result<(), String> {
    let options = options(id);
    #[cfg(target_os = "ios")]
    let options = {
        // 更新已有项目时只匹配标识；kSecAttrAccessControl 只作为新增项的属性。
        let mut search = ItemSearchOptions::new();
        search
            .class(ItemClass::generic_password())
            .service(super::SERVICE)
            .account(&id.to_string());
        let mut update = ItemUpdateOptions::new();
        update.set_value(ItemUpdateValue::Data(CFData::from_buffer(
            password.as_bytes(),
        )));
        match update_item(&search, &update) {
            Ok(()) => return Ok(()),
            Err(error) if error.code() == ITEM_NOT_FOUND => {}
            Err(error) => return Err(failure(error)),
        }
        let mut options = options;
        let control = SecAccessControl::create_with_protection(
            Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
            0,
        )
        .map_err(failure)?;
        options.set_access_control(control);
        options
    };
    passwords::set_generic_password_options(password.as_bytes(), options).map_err(failure)
}

pub(super) fn remove(id: Uuid) -> Result<(), String> {
    match passwords::delete_generic_password_options(options(id)) {
        Ok(()) => Ok(()),
        Err(error) if error.code() == ITEM_NOT_FOUND => Ok(()),
        Err(error) => Err(failure(error)),
    }
}
