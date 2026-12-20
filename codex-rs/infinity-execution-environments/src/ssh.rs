//! Stores SSH profile metadata and host identity pins under the active CODEX_HOME.

use std::collections::HashMap;
use std::fs;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::ssh_password::{PasswordStatus, PasswordStore};

const FILE_NAME: &str = "ssh-environments.json";

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProfileInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub host: String,
    pub port: NonZeroU16,
    pub username: String,
    pub authentication: Authentication,
    pub host_key_verification: Verification,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_desktop_port: Option<NonZeroU16>,
    #[serde(default)]
    pub mac_screen_sharing_auth: MacScreenSharingAuth,
    pub connect_timeout_ms: NonZeroU32,
    pub keepalive_interval_ms: NonZeroU32,
    pub keepalive_max: NonZeroU32,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MacScreenSharingAuth {
    #[default]
    ReuseSshPassword,
    Prompt,
}

impl ProfileInput {
    pub(crate) fn same_password_target(&self, other: &Self) -> bool {
        self.host.eq_ignore_ascii_case(&other.host)
            && self.port == other.port
            && self.username == other.username
            && self.authentication == other.authentication
            && self.host_key_verification == other.host_key_verification
    }
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Authentication {
    Password {},
    PrivateKeyFile { path: String },
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Verification {
    FirstUse {},
    Sha256Fingerprint { fingerprint: String },
    KnownHostsFile { path: String },
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Mode {
    Direct {},
    CodexExecServer { remote_command: String },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    id: Uuid,
    input: ProfileInput,
}

#[derive(Serialize)]
struct ProfileResponse<'a> {
    id: Uuid,
    #[serde(flatten)]
    input: &'a ProfileInput,
}

impl Profile {
    fn response(&self) -> ProfileResponse<'_> {
        ProfileResponse {
            id: self.id,
            input: &self.input,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostIdentity {
    pub host: String,
    pub port: NonZeroU16,
    pub algorithm: String,
    pub sha256_fingerprint: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    ListProfiles {},
    CreateProfile { profile: ProfileInput },
    UpdateProfile { id: Uuid, profile: ProfileInput },
    RemoveProfile { id: Uuid },
    ForgetHostTrust { host: String, port: NonZeroU16 },
    PasswordStatus { id: Option<Uuid> },
    ForgetPassword { id: Uuid },
}

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("SSH 配置文件读写失败：{0}")]
    Io(#[from] std::io::Error),
    #[error("SSH 配置文件无效：{0}")]
    Json(#[from] serde_json::Error),
    #[error("SSH 配置仓库不可用")]
    Lock,
    #[error("SSH 密码安全存储不可用：{0}")]
    PasswordStorage(String),
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Records {
    profiles: Vec<Profile>,
    trusted_hosts: Vec<HostIdentity>,
}

#[derive(Default)]
pub struct Store {
    access: Mutex<StoreAccess>,
    passwords: OnceLock<Arc<dyn PasswordStore>>,
}

#[derive(Default)]
struct StoreAccess {
    pending_passwords: HashMap<Uuid, Weak<()>>,
}

impl Store {
    pub fn attach_password_store(&self, store: Arc<dyn PasswordStore>) {
        // Android Activity 重建时继续使用进程内的应用级存储，不替换正在运行的适配器。
        let _ = self.passwords.set(store);
    }

    fn password_store(&self) -> Result<&dyn PasswordStore, Error> {
        self.passwords
            .get()
            .map(AsRef::as_ref)
            .ok_or(Error::Invalid("此设备不支持保存 SSH 密码"))
    }

    pub(crate) fn password_status(&self, id: Option<Uuid>) -> PasswordStatus {
        let Some(store) = self.passwords.get() else {
            return PasswordStatus::Unsupported;
        };
        let Some(id) = id else {
            return PasswordStatus::NotSaved;
        };
        match store.contains(id) {
            Ok(true) => PasswordStatus::Saved,
            Ok(false) => PasswordStatus::NotSaved,
            Err(message) => PasswordStatus::Unavailable { message },
        }
    }

    fn remove_password(&self, id: Uuid) -> Result<(), Error> {
        if let Some(store) = self.passwords.get() {
            store.remove(id).map_err(Error::PasswordStorage)?;
        }
        Ok(())
    }

    fn check_password_target(
        &self,
        home: &Path,
        id: Uuid,
        expected: &ProfileInput,
    ) -> Result<(), Error> {
        let current = read_records(&home.join(FILE_NAME))?
            .profiles
            .into_iter()
            .find(|profile| profile.id == id)
            .ok_or(Error::Invalid("SSH 连接配置不存在"))?;
        if !matches!(current.input.authentication, Authentication::Password {})
            || !current.input.same_password_target(expected)
        {
            return Err(Error::Invalid("SSH 认证目标已变化，请重新输入密码"));
        }
        Ok(())
    }

    pub(crate) fn read_password(
        &self,
        home: &Path,
        id: Uuid,
        expected: &ProfileInput,
    ) -> Result<String, Error> {
        let _guard = self.access.lock().map_err(|_| Error::Lock)?;
        self.check_password_target(home, id, expected)?;
        self.password_store()?
            .read(id)
            .map_err(Error::PasswordStorage)?
            .ok_or(Error::Invalid("没有已保存的 SSH 密码，请重新输入"))
    }

    pub(crate) fn begin_password_save(
        &self,
        home: &Path,
        id: Uuid,
        expected: &ProfileInput,
    ) -> Result<Arc<()>, Error> {
        let mut access = self.access.lock().map_err(|_| Error::Lock)?;
        self.password_store()?;
        self.check_password_target(home, id, expected)?;
        access
            .pending_passwords
            .retain(|_, pending| pending.strong_count() != 0);
        let token = Arc::new(());
        access.pending_passwords.insert(id, Arc::downgrade(&token));
        Ok(token)
    }

    pub(crate) fn remember_password(
        &self,
        home: &Path,
        id: Uuid,
        expected: &ProfileInput,
        password: String,
        token: Arc<()>,
    ) -> Result<(), Error> {
        let mut access = self.access.lock().map_err(|_| Error::Lock)?;
        if !access
            .pending_passwords
            .get(&id)
            .is_some_and(|pending| pending.ptr_eq(&Arc::downgrade(&token)))
        {
            // 用户忘记密码后，仍在认证的旧请求不能把它重新写回来。
            return Err(Error::Invalid("SSH 密码保存请求已失效，请重新连接"));
        }
        access.pending_passwords.remove(&id);
        self.check_password_target(home, id, expected)?;
        self.password_store()?
            .write(id, password)
            .map_err(Error::PasswordStorage)
    }

    pub(crate) fn read_host_trust(
        &self,
        home: &Path,
        host: &str,
        port: NonZeroU16,
    ) -> Result<Option<HostIdentity>, Error> {
        let _guard = self.access.lock().map_err(|_| Error::Lock)?;
        Ok(read_records(&home.join(FILE_NAME))?
            .trusted_hosts
            .into_iter()
            .find(|identity| identity.matches_host(host, port)))
    }

    pub(crate) fn remember_host_trust(
        &self,
        home: &Path,
        mut identity: HostIdentity,
    ) -> Result<(), Error> {
        let _guard = self.access.lock().map_err(|_| Error::Lock)?;
        let path = home.join(FILE_NAME);
        let mut records = read_records(&path)?;
        trim_required(&mut identity.host, "SSH 主机地址不能为空")?;
        trim_required(&mut identity.algorithm, "SSH 主机密钥算法不能为空")?;
        validate_fingerprint(&mut identity.sha256_fingerprint)?;
        if let Some(existing) = records
            .trusted_hosts
            .iter()
            .find(|item| item.matches_host(&identity.host, identity.port))
        {
            if !existing.has_same_key(&identity) {
                return Err(Error::Invalid(
                    "SSH 主机指纹已变化；须先忘记旧指纹并重新确认",
                ));
            }
            return Ok(());
        }
        records.trusted_hosts.push(identity);
        codex_utils_path::write_atomically(&path, &serde_json::to_string_pretty(&records)?)?;
        Ok(())
    }

    pub fn profile(&self, home: &Path, id: Uuid) -> Result<ProfileInput, Error> {
        let _guard = self.access.lock().map_err(|_| Error::Lock)?;
        read_records(&home.join(FILE_NAME))?
            .profiles
            .into_iter()
            .find(|profile| profile.id == id)
            .map(|profile| profile.input)
            .ok_or(Error::Invalid("SSH 连接配置不存在"))
    }

    pub fn request(&self, home: &Path, request: Request) -> Result<Value, Error> {
        // 整个读改写在宿主内串行；取消某个 RPC 不会提前释放底层写锁。
        let mut access = self.access.lock().map_err(|_| Error::Lock)?;
        let path = home.join(FILE_NAME);
        let mut records = read_records(&path)?;
        let response = match request {
            Request::ListProfiles {} => {
                return Ok(json!(
                    records
                        .profiles
                        .iter()
                        .map(Profile::response)
                        .collect::<Vec<_>>()
                ));
            }
            Request::CreateProfile { mut profile } => {
                profile.normalize()?;
                let profile = Profile {
                    id: Uuid::new_v4(),
                    input: profile,
                };
                let response = json!(profile.response());
                records.profiles.push(profile);
                response
            }
            Request::UpdateProfile { id, mut profile } => {
                profile.normalize()?;
                let stored = records
                    .profiles
                    .iter_mut()
                    .find(|item| item.id == id)
                    .ok_or(Error::Invalid("SSH 连接配置不存在"))?;
                if !stored.input.same_password_target(&profile) {
                    access.pending_passwords.remove(&id);
                    self.remove_password(id)?;
                }
                stored.input = profile;
                json!(stored.response())
            }
            Request::RemoveProfile { id } => {
                let index = records
                    .profiles
                    .iter()
                    .position(|item| item.id == id)
                    .ok_or(Error::Invalid("SSH 连接配置不存在"))?;
                self.remove_password(id)?;
                access.pending_passwords.remove(&id);
                records.profiles.remove(index);
                json!({})
            }
            Request::ForgetHostTrust { mut host, port } => {
                trim_required(&mut host, "SSH 主机地址不能为空")?;
                for profile in &records.profiles {
                    if profile.input.host.eq_ignore_ascii_case(&host) && profile.input.port == port
                    {
                        access.pending_passwords.remove(&profile.id);
                        self.remove_password(profile.id)?;
                    }
                }
                records
                    .trusted_hosts
                    .retain(|item| !item.matches_host(&host, port));
                json!({})
            }
            Request::PasswordStatus { id } => return Ok(json!(self.password_status(id))),
            Request::ForgetPassword { id } => {
                access.pending_passwords.remove(&id);
                self.password_store()?
                    .remove(id)
                    .map_err(Error::PasswordStorage)?;
                return Ok(json!({}));
            }
        };
        codex_utils_path::write_atomically(&path, &serde_json::to_string_pretty(&records)?)?;
        Ok(response)
    }

    pub(crate) fn summaries(&self, home: &Path) -> Result<Vec<ProfileSummary>, Error> {
        let _guard = self.access.lock().map_err(|_| Error::Lock)?;
        let records = read_records(&home.join(FILE_NAME))?;
        Ok(records
            .profiles
            .into_iter()
            .map(|profile| {
                let ProfileInput {
                    display_name,
                    username,
                    host,
                    port,
                    ..
                } = profile.input;
                ProfileSummary {
                    profile_id: profile.id,
                    environment_id: format!("ssh:{}", profile.id),
                    display_name: display_name
                        .unwrap_or_else(|| format!("{username}@{host}:{port}")),
                    host,
                    port,
                    username,
                }
            })
            .collect())
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSummary {
    pub profile_id: Uuid,
    pub environment_id: String,
    pub display_name: String,
    pub host: String,
    pub port: NonZeroU16,
    pub username: String,
}

fn read_records(path: &Path) -> Result<Records, Error> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Records::default()),
        Err(error) => Err(error.into()),
    }
}

impl HostIdentity {
    pub(crate) fn has_same_key(&self, other: &Self) -> bool {
        self.algorithm == other.algorithm && self.sha256_fingerprint == other.sha256_fingerprint
    }

    fn matches_host(&self, host: &str, port: NonZeroU16) -> bool {
        self.port == port && self.host.eq_ignore_ascii_case(host)
    }
}

impl ProfileInput {
    fn normalize(&mut self) -> Result<(), Error> {
        self.display_name = self
            .display_name
            .take()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        trim_required(&mut self.host, "SSH 主机地址不能为空")?;
        trim_required(&mut self.username, "SSH 用户名不能为空")?;
        if let Authentication::PrivateKeyFile { path } = &mut self.authentication {
            trim_required(path, "SSH 私钥路径不能为空")?;
        }
        match &mut self.host_key_verification {
            Verification::FirstUse {} => {}
            Verification::Sha256Fingerprint { fingerprint } => validate_fingerprint(fingerprint)?,
            Verification::KnownHostsFile { path } => {
                trim_required(path, "known_hosts 路径不能为空")?
            }
        }
        if let Mode::CodexExecServer { remote_command } = &mut self.mode {
            trim_required(remote_command, "SSH 远端启动命令不能为空")?;
        }
        Ok(())
    }
}

fn trim_required(value: &mut String, error: &'static str) -> Result<(), Error> {
    *value = value.trim().to_owned();
    if value.is_empty() {
        return Err(Error::Invalid(error));
    }
    Ok(())
}

fn validate_fingerprint(value: &mut String) -> Result<(), Error> {
    trim_required(value, "SSH 主机指纹不能为空")?;
    if !value
        .strip_prefix("SHA256:")
        .is_some_and(|digest| !digest.is_empty())
    {
        return Err(Error::Invalid("SSH 主机指纹必须使用 SHA256 格式"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(username: &str) -> Value {
        json!({
            "displayName": " Test host ",
            "host": " host.test ",
            "port": 22,
            "username": username,
            "authentication": { "type": "password" },
            "hostKeyVerification": { "type": "firstUse" },
            "mode": { "type": "direct" },
            "connectTimeoutMs": 10000,
            "keepaliveIntervalMs": 30000,
            "keepaliveMax": 3,
        })
    }

    fn request(store: &Store, home: &Path, params: Value) -> anyhow::Result<Value> {
        Ok(store.request(home, serde_json::from_value(params)?)?)
    }

    #[test]
    fn profile_crud_survives_reopening_and_is_scoped_to_home() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let other_home = tempfile::tempdir()?;
        let store = Store::default();
        assert_eq!(
            request(&store, home.path(), json!({"type":"listProfiles"}))?,
            json!([])
        );
        assert!(!home.path().join(FILE_NAME).exists());
        let created = request(
            &store,
            home.path(),
            json!({"type":"createProfile","profile":profile(" demo ")}),
        )?;
        assert_eq!(created["username"], "demo");
        assert_eq!(created["host"], "host.test");
        let reopened = Store::default();
        let updated = request(
            &reopened,
            home.path(),
            json!({
                "type":"updateProfile","id":created["id"],"profile":profile("other")
            }),
        )?;
        assert_eq!(updated["id"], created["id"]);
        assert_eq!(updated["username"], "other");
        assert_eq!(
            request(&reopened, home.path(), json!({"type":"listProfiles"}))?,
            json!([updated])
        );
        assert_eq!(
            request(&store, other_home.path(), json!({"type":"listProfiles"}))?,
            json!([])
        );
        request(
            &reopened,
            home.path(),
            json!({"type":"removeProfile","id":created["id"]}),
        )?;
        assert_eq!(
            request(&store, home.path(), json!({"type":"listProfiles"}))?,
            json!([])
        );
        Ok(())
    }

    #[test]
    fn a_new_identity_requires_forgetting_the_old_pin() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::default();
        let remember = |fingerprint: &str| HostIdentity {
            host: "Host.test".into(),
            port: NonZeroU16::new(22).unwrap(),
            algorithm: "ssh-ed25519".into(),
            sha256_fingerprint: fingerprint.into(),
        };
        let read = |store: &Store| {
            store.read_host_trust(home.path(), "host.test", NonZeroU16::new(22).unwrap())
        };
        store.remember_host_trust(home.path(), remember("SHA256:first"))?;
        let reopened = Store::default();
        assert!(matches!(
            reopened.remember_host_trust(home.path(), remember("SHA256:second")),
            Err(Error::Invalid(_)),
        ));
        assert_eq!(read(&reopened)?.unwrap().sha256_fingerprint, "SHA256:first");
        request(
            &reopened,
            home.path(),
            json!({"type":"forgetHostTrust","host":"host.test","port":22}),
        )?;
        assert!(read(&store)?.is_none());
        store.remember_host_trust(home.path(), remember("SHA256:second"))?;
        assert_eq!(read(&store)?.unwrap().sha256_fingerprint, "SHA256:second");
        Ok(())
    }

    #[test]
    fn profile_wire_format_does_not_accept_credentials() {
        let mut input = profile("demo");
        input["authentication"]["password"] = json!("fixture-secret");
        assert!(
            serde_json::from_value::<Request>(json!({"type":"createProfile","profile":input}))
                .is_err()
        );
    }
}
