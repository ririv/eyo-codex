use super::*;
use std::collections::HashMap;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

const PIN: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

struct HostDouble {
    decision: Mutex<Option<Decision>>,
    calls: Mutex<Vec<&'static str>>,
    presented: Mutex<Option<Prompt>>,
    username: Mutex<Option<String>>,
    after_authentication: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    reject_authentication: AtomicBool,
    private_key: PrivateKeyAvailability,
}

impl HostDouble {
    fn new(decision: Decision) -> Self {
        Self {
            decision: Mutex::new(Some(decision)),
            calls: Mutex::default(),
            presented: Mutex::default(),
            username: Mutex::default(),
            after_authentication: Mutex::default(),
            reject_authentication: AtomicBool::new(false),
            private_key: PrivateKeyAvailability::Ready,
        }
    }

    fn record(&self, call: &'static str) {
        self.calls.lock().unwrap().push(call);
    }
}

fn remote() -> OpenedEnvironment {
    OpenedEnvironment {
        cwd: PathUri::parse("file:///remote/home").unwrap(),
        shell_name: "sh".into(),
        shell_path: "/bin/sh".into(),
        platform_os: Some("linux".into()),
        executor_version: "test".into(),
    }
}

impl Host for HostDouble {
    fn require_live<'a>(&'a self, _scope: &'a Scope) -> Operation<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn private_key_availability(&self, _path: String) -> Operation<'_, PrivateKeyAvailability> {
        Box::pin(async {
            self.record("checkKey");
            Ok(self.private_key)
        })
    }

    fn confirm<'a>(&'a self, _scope: &'a Scope, prompt: Prompt) -> Operation<'a, Decision> {
        Box::pin(async move {
            self.record("confirm");
            *self.presented.lock().unwrap() = Some(prompt);
            Ok(self.decision.lock().unwrap().take().unwrap())
        })
    }

    fn inspect(
        &self,
        host: String,
        port: NonZeroU16,
        _timeout_ms: u32,
    ) -> Operation<'_, ssh::HostIdentity> {
        Box::pin(async move {
            self.record("inspect");
            Ok(ssh::HostIdentity {
                host,
                port,
                algorithm: "ssh-ed25519".into(),
                sha256_fingerprint: PIN.into(),
            })
        })
    }

    fn open_ssh(
        &self,
        _id: String,
        profile: ssh::ProfileInput,
        verification: VerifiedHostKey,
        _credentials: Credentials,
        before_register: Operation<'static, ()>,
    ) -> Operation<'_, OpenedEnvironment> {
        Box::pin(async move {
            self.record("ssh");
            if self.reject_authentication.load(Ordering::Relaxed) {
                return Err("模拟 SSH 认证失败".into());
            }
            assert!(
                matches!(verification, VerifiedHostKey::Sha256Fingerprint { fingerprint } if fingerprint == PIN)
            );
            let after_authentication = self.after_authentication.lock().unwrap().take();
            if let Some(after_authentication) = after_authentication {
                after_authentication();
            }
            before_register.await?;
            *self.username.lock().unwrap() = Some(profile.username);
            Ok(remote())
        })
    }

    fn open_registered(&self, id: String) -> Operation<'_, OpenedEnvironment> {
        Box::pin(async move {
            self.record(match id.as_str() {
                "local" => "local",
                "local:termux" => "termux",
                id if id.starts_with("ssh:") => "remote",
                _ => panic!("未知执行目标：{id}"),
            });
            Ok(remote())
        })
    }

    fn bind<'a>(
        &'a self,
        scope: &'a Scope,
        _id: String,
        cwd: PathUri,
        _provider: Option<Provider>,
    ) -> Operation<'a, PathUri> {
        Box::pin(async move {
            self.record("bind");
            assert_eq!(scope.turn_id, "issuing-turn");
            assert_eq!(cwd, remote().cwd);
            Ok(cwd)
        })
    }

    fn connection_changed(&self, _scope: &Scope, _provider: Provider) {
        self.record("connected");
    }
}

#[derive(Default)]
struct PasswordDouble(Mutex<HashMap<Uuid, String>>);

impl crate::ssh_password::PasswordStore for PasswordDouble {
    fn contains(&self, id: Uuid) -> Result<bool, String> {
        Ok(self.0.lock().unwrap().contains_key(&id))
    }

    fn read(&self, id: Uuid) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().get(&id).cloned())
    }

    fn write(&self, id: Uuid, password: String) -> Result<(), String> {
        self.0.lock().unwrap().insert(id, password);
        Ok(())
    }

    fn remove(&self, id: Uuid) -> Result<(), String> {
        self.0.lock().unwrap().remove(&id);
        Ok(())
    }
}

#[tokio::test]
async fn password_is_written_only_after_authentication_and_can_reconnect() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Arc::new(Catalog::new(crate::DiscoveryMode::Unsupported));
    let passwords = Arc::new(PasswordDouble::default());
    let store = catalog.ssh_store();
    store.attach_password_store(passwords.clone());
    let host = Arc::new(HostDouble::new(Decision::Decline));
    let service = Service::new(dir.path().into(), catalog, host.clone());
    let mut request = manual_ssh_request(&service).await?;
    let id = request.profile_id;
    let profile = request.profile.clone();
    let remembered = || AuthenticationInput::Password {
        password: "fixture-password".into(),
        remember: true,
    };
    request.authentication = remembered();
    host.reject_authentication.store(true, Ordering::Relaxed);
    assert!(service.connect_saved_ssh(request).await.is_err());
    assert!(!passwords.0.lock().unwrap().contains_key(&id));

    let connect = |authentication| ConnectSavedSshParams {
        profile_id: id,
        profile: profile.clone(),
        verification: ApprovedHost::ConfirmFirstUse {
            observed: first_use_identity(PIN),
        },
        authentication,
    };
    host.reject_authentication.store(false, Ordering::Relaxed);
    let home = dir.path().to_owned();
    *host.after_authentication.lock().unwrap() = Some(Box::new(move || {
        store
            .request(&home, ssh::Request::ForgetPassword { id })
            .unwrap();
    }));
    assert!(
        service
            .connect_saved_ssh(connect(remembered()))
            .await
            .is_err()
    );
    assert!(!passwords.0.lock().unwrap().contains_key(&id));

    service
        .connect_saved_ssh(connect(remembered()))
        .await
        .map_err(anyhow::Error::msg)?;
    assert_eq!(
        service
            .store(ssh::Request::PasswordStatus { id: Some(id) })
            .await
            .map_err(anyhow::Error::msg)?,
        json!({"type":"saved"}),
    );
    let profiles = service
        .store(ssh::Request::ListProfiles {})
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(!profiles.to_string().contains("fixture-password"));
    service
        .connect_saved_ssh(connect(AuthenticationInput::SavedPassword))
        .await
        .map_err(anyhow::Error::msg)?;

    let mut edited = profile.clone();
    edited.username = "another-user".into();
    service
        .store(ssh::Request::UpdateProfile {
            id,
            profile: edited,
        })
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(!passwords.0.lock().unwrap().contains_key(&id));
    assert!(
        service
            .connect_saved_ssh(connect(AuthenticationInput::SavedPassword))
            .await
            .is_err()
    );
    Ok(())
}

fn scope() -> Scope {
    Scope {
        thread_id: ThreadId::new(),
        turn_id: "issuing-turn".to_owned(),
    }
}

fn connection(bind: bool) -> Action {
    Action::Connect {
        target: Target::New {
            display_name: Some("Demo".into()),
            host: "demo.test".into(),
            port: 22,
            username: None,
            authentication: ssh::Authentication::Password {},
            mode: NewMode::Direct,
        },
        bind_current_thread: bind,
    }
}

fn accept() -> Decision {
    Decision::Connect {
        username: " user-selected ".into(),
        authentication: AuthenticationInput::Password {
            password: "test-secret".into(),
            remember: false,
        },
    }
}

#[tokio::test]
async fn on_device_executor_requires_registration_but_not_confirmation() -> anyhow::Result<()> {
    struct Phone;
    impl crate::PlatformDiscovery for Phone {
        fn discover(&self) -> Result<Vec<ProviderCandidate>, String> {
            Ok(vec![ProviderCandidate {
                id: "local:termux".to_owned(),
                environment_id: "local:termux".to_owned(),
                display_name: "Termux".to_owned(),
            }])
        }
    }
    let dir = tempfile::tempdir()?;
    let catalog = Arc::new(Catalog::new(crate::DiscoveryMode::Native));
    catalog.attach_platform(Arc::new(Phone))?;
    let host = Arc::new(HostDouble::new(Decision::Decline));
    let service = Service::new(dir.path().into(), catalog, host.clone());
    let unknown = service
        .execute(
            scope(),
            Action::Bind {
                environment_id: "local:unknown".into(),
            },
        )
        .await
        .unwrap_err();
    assert!(unknown.contains("不存在"), "{unknown}");
    assert!(host.calls.lock().unwrap().is_empty());
    let result = service
        .execute(
            scope(),
            Action::Bind {
                environment_id: "local:termux".into(),
            },
        )
        .await
        .map_err(anyhow::Error::msg)?;
    assert_eq!(result["environmentId"], "local:termux");
    assert_eq!(*host.calls.lock().unwrap(), ["termux", "bind"]);
    Ok(())
}

#[tokio::test]
async fn connects_with_user_supplied_name_and_binds_the_issuing_turn() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Arc::new(Catalog::new(crate::DiscoveryMode::Unsupported));
    let host = Arc::new(HostDouble::new(accept()));
    let service = Service::new(dir.path().into(), catalog.clone(), host.clone());
    let result = service
        .execute(scope(), connection(true))
        .await
        .map_err(anyhow::Error::msg)?;
    assert_eq!(result["effectiveOn"], "nextStep");
    assert_eq!(result["cwd"], "/remote/home");
    assert_eq!(
        *host.calls.lock().unwrap(),
        ["inspect", "confirm", "ssh", "bind"]
    );
    assert_eq!(
        host.username.lock().unwrap().as_deref(),
        Some("user-selected")
    );
    let saved = std::fs::read_to_string(dir.path().join("ssh-environments.json"))?;
    assert!(saved.contains(PIN));
    assert!(!saved.contains("test-secret"));
    assert!(!result.to_string().contains("test-secret"));
    let prompt = serde_json::to_value(host.presented.lock().unwrap().as_ref().unwrap())?;
    assert_eq!(prompt["profile"]["username"], Value::Null);
    Ok(())
}

#[tokio::test]
async fn can_connect_without_binding_and_decline_without_side_effects() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Arc::new(Catalog::new(crate::DiscoveryMode::Unsupported));
    let rejected = Arc::new(HostDouble::new(Decision::Decline));
    let service = Service::new(dir.path().into(), catalog.clone(), rejected.clone());
    assert!(service.execute(scope(), connection(false)).await.is_err());
    assert_eq!(*rejected.calls.lock().unwrap(), ["inspect", "confirm"]);
    assert!(catalog.ssh_store().summaries(dir.path())?.is_empty());

    let allowed = Arc::new(HostDouble::new(accept()));
    let service = Service::new(dir.path().into(), catalog, allowed.clone());
    let result = service
        .execute(scope(), connection(false))
        .await
        .map_err(anyhow::Error::msg)?;
    assert_eq!(result["boundToCurrentThread"], false);
    assert_eq!(
        *allowed.calls.lock().unwrap(),
        ["inspect", "confirm", "ssh", "connected"]
    );
    Ok(())
}

#[tokio::test]
async fn standalone_host_verification_reuses_trust_without_connecting() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Arc::new(Catalog::new(crate::DiscoveryMode::Unsupported));
    let host = Arc::new(HostDouble::new(Decision::Decline));
    let service = Service::new(dir.path().into(), catalog.clone(), host.clone());
    let params = |host_key_verification| VerifyHostParams {
        host: "demo.test".into(),
        port: NonZeroU16::new(22).unwrap(),
        host_key_verification,
        connect_timeout_ms: NonZeroU32::new(10_000).unwrap(),
    };
    let first = service
        .verify_host(params(ssh::Verification::FirstUse {}))
        .await
        .map_err(anyhow::Error::msg)?;
    let HostVerification::ConfirmFirstUse { observed } = first else {
        panic!("首次连接需要确认")
    };
    assert!(
        catalog
            .ssh_store()
            .read_host_trust(dir.path(), "demo.test", observed.port)?
            .is_none()
    );
    catalog
        .ssh_store()
        .remember_host_trust(dir.path(), observed)?;
    let next = service
        .verify_host(params(ssh::Verification::FirstUse {}))
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(matches!(
        next,
        HostVerification::Ready {
            verification: VerifiedHostKey::Sha256Fingerprint { fingerprint },
        } if fingerprint == PIN
    ));
    let pinned = service
        .verify_host(params(ssh::Verification::KnownHostsFile {
            path: "/known_hosts".into(),
        }))
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(matches!(
        pinned,
        HostVerification::Ready {
            verification: VerifiedHostKey::KnownHostsFile { path },
        } if path == "/known_hosts"
    ));
    assert_eq!(*host.calls.lock().unwrap(), ["inspect", "inspect"]);
    Ok(())
}

#[tokio::test]
async fn changed_host_key_cannot_be_approved_by_an_incorrect_client() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Arc::new(Catalog::new(crate::DiscoveryMode::Unsupported));
    catalog.ssh_store().remember_host_trust(
        dir.path(),
        ssh::HostIdentity {
            host: "demo.test".into(),
            port: NonZeroU16::new(22).unwrap(),
            algorithm: "ssh-ed25519".into(),
            sha256_fingerprint: "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB".into(),
        },
    )?;
    let host = Arc::new(HostDouble::new(accept()));
    let service = Service::new(dir.path().into(), catalog, host.clone());
    let error = service
        .execute(scope(), connection(true))
        .await
        .unwrap_err();
    assert!(error.contains("指纹已变化"));
    assert_eq!(*host.calls.lock().unwrap(), ["inspect", "confirm"]);
    assert!(matches!(
        host.presented.lock().unwrap().as_ref().unwrap(),
        Prompt::Connect {
            verification: HostVerification::HostKeyChanged { .. },
            ..
        }
    ));
    Ok(())
}

fn first_use_identity(fingerprint: &str) -> ssh::HostIdentity {
    ssh::HostIdentity {
        host: "demo.test".into(),
        port: NonZeroU16::new(22).unwrap(),
        algorithm: "ssh-ed25519".into(),
        sha256_fingerprint: fingerprint.into(),
    }
}

async fn manual_ssh_request(service: &Service) -> anyhow::Result<ConnectSavedSshParams> {
    let profile = ssh::ProfileInput {
        remote_desktop_port: None,
        mac_screen_sharing_auth: ssh::MacScreenSharingAuth::default(),
        display_name: Some("Demo".into()),
        host: "demo.test".into(),
        port: NonZeroU16::new(22).unwrap(),
        username: "user".into(),
        authentication: ssh::Authentication::Password {},
        host_key_verification: ssh::Verification::FirstUse {},
        mode: ssh::Mode::Direct {},
        connect_timeout_ms: NonZeroU32::new(CONNECT_TIMEOUT_MS).unwrap(),
        keepalive_interval_ms: NonZeroU32::new(KEEPALIVE_INTERVAL_MS).unwrap(),
        keepalive_max: NonZeroU32::new(KEEPALIVE_MAX).unwrap(),
    };
    let record = service
        .store(ssh::Request::CreateProfile {
            profile: profile.clone(),
        })
        .await
        .map_err(anyhow::Error::msg)?;
    Ok(ConnectSavedSshParams {
        profile_id: serde_json::from_value(record["id"].clone())?,
        profile,
        verification: ApprovedHost::ConfirmFirstUse {
            observed: first_use_identity(PIN),
        },
        authentication: AuthenticationInput::Password {
            password: "test-secret".into(),
            remember: false,
        },
    })
}

#[tokio::test]
async fn agent_and_client_connect_to_a_trusted_host_with_saved_password_without_prompting()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Arc::new(Catalog::new(crate::DiscoveryMode::Unsupported));
    catalog
        .ssh_store()
        .attach_password_store(Arc::new(PasswordDouble::default()));
    let host = Arc::new(HostDouble::new(Decision::Decline));
    let service = Service::new(dir.path().into(), catalog, host.clone());
    let mut request = manual_ssh_request(&service).await?;
    let id = request.profile_id;
    request.authentication = AuthenticationInput::Password {
        password: "fixture-password".into(),
        remember: true,
    };
    service
        .connect_saved_ssh(request)
        .await
        .map_err(anyhow::Error::msg)?;
    host.calls.lock().unwrap().clear();
    let connect = || Action::Connect {
        target: Target::Saved {
            profile_id: id.to_string(),
        },
        bind_current_thread: true,
    };
    assert_eq!(
        service
            .execute(scope(), connect())
            .await
            .map_err(anyhow::Error::msg)?["boundToCurrentThread"],
        true
    );
    assert!(matches!(
        service
            .connect_configured_ssh(ConnectConfiguredSshParams { profile_id: id })
            .await
            .map_err(anyhow::Error::msg)?,
        ConfiguredSshConnection::Connected { .. }
    ));
    assert_eq!(
        *host.calls.lock().unwrap(),
        ["inspect", "ssh", "bind", "inspect", "ssh"]
    );

    host.calls.lock().unwrap().clear();
    host.reject_authentication.store(true, Ordering::Relaxed);
    assert!(service.execute(scope(), connect()).await.is_err());
    assert_eq!(*host.calls.lock().unwrap(), ["inspect", "ssh"]);
    Ok(())
}

#[tokio::test]
async fn encrypted_key_reports_missing_input_without_opening_ssh() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Arc::new(Catalog::new(crate::DiscoveryMode::Unsupported));
    let host = Arc::new(HostDouble {
        private_key: PrivateKeyAvailability::PassphraseRequired,
        ..HostDouble::new(Decision::Decline)
    });
    let service = Service::new(dir.path().into(), catalog, host.clone());
    let request = manual_ssh_request(&service).await?;
    let id = request.profile_id;
    let mut profile = request.profile;
    profile.host_key_verification = ssh::Verification::Sha256Fingerprint {
        fingerprint: PIN.into(),
    };
    profile.authentication = ssh::Authentication::PrivateKeyFile {
        path: "/test/key".into(),
    };
    service
        .store(ssh::Request::UpdateProfile { id, profile })
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(matches!(
        service
            .connect_configured_ssh(ConnectConfiguredSshParams { profile_id: id })
            .await
            .map_err(anyhow::Error::msg)?,
        ConfiguredSshConnection::InputRequired {
            verification: HostVerification::Ready { .. },
            ..
        }
    ));
    assert_eq!(*host.calls.lock().unwrap(), ["checkKey"]);
    Ok(())
}

#[tokio::test]
async fn manual_first_use_persists_trust_before_reporting_a_provider() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Arc::new(Catalog::new(crate::DiscoveryMode::Unsupported));
    let host = Arc::new(HostDouble::new(Decision::Decline));
    let service = Service::new(dir.path().into(), catalog.clone(), host.clone());
    let request = manual_ssh_request(&service).await?;
    let environment_id = format!("ssh:{}", request.profile_id);
    let provider = service
        .connect_saved_ssh(request)
        .await
        .map_err(anyhow::Error::msg)?;
    assert_eq!(provider.candidate.environment_id, environment_id);
    assert_eq!(*host.calls.lock().unwrap(), ["ssh"]);
    let observed = first_use_identity(PIN);
    let trusted = catalog
        .ssh_store()
        .read_host_trust(dir.path(), &observed.host, observed.port)?
        .unwrap();
    assert!(trusted.has_same_key(&observed));
    Ok(())
}

#[tokio::test]
async fn a_trust_write_conflict_does_not_publish_the_prepared_connection() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Arc::new(Catalog::new(crate::DiscoveryMode::Unsupported));
    let host = Arc::new(HostDouble::new(Decision::Decline));
    let service = Service::new(dir.path().into(), catalog.clone(), host.clone());
    let store = catalog.ssh_store();
    let home = dir.path().to_path_buf();
    let changed_pin = "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
    *host.after_authentication.lock().unwrap() = Some(Box::new(move || {
        store
            .remember_host_trust(&home, first_use_identity(changed_pin))
            .unwrap();
    }));
    let request = manual_ssh_request(&service).await?;
    let Err(error) = service.connect_saved_ssh(request).await else {
        panic!("冲突的信任不能注册环境")
    };
    assert!(error.contains("指纹已变化"));
    assert_eq!(*host.calls.lock().unwrap(), ["ssh"]);
    assert!(
        host.username.lock().unwrap().is_none(),
        "不发布已准备的传输"
    );
    Ok(())
}

#[tokio::test]
async fn manual_connection_rejects_a_changed_saved_profile_before_authenticating()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Arc::new(Catalog::new(crate::DiscoveryMode::Unsupported));
    let host = Arc::new(HostDouble::new(Decision::Decline));
    let service = Service::new(dir.path().into(), catalog, host.clone());
    let request = manual_ssh_request(&service).await?;
    let mut changed = request.profile.clone();
    changed.host = "new.test".into();
    service
        .store(ssh::Request::UpdateProfile {
            id: request.profile_id,
            profile: changed,
        })
        .await
        .map_err(anyhow::Error::msg)?;
    let Err(error) = service.connect_saved_ssh(request).await else {
        panic!("不得将旧凭据用于编辑后的连接")
    };
    assert!(error.contains("配置已变化"));
    assert!(host.calls.lock().unwrap().is_empty());
    Ok(())
}

#[tokio::test]
async fn switching_between_registered_ssh_and_local_does_not_prompt() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let catalog = Arc::new(Catalog::new(crate::DiscoveryMode::Unsupported));
    let host = Arc::new(HostDouble::new(Decision::Decline));
    let service = Service::new(dir.path().into(), catalog, host.clone());
    let profile = manual_ssh_request(&service).await?;
    let remote_id = format!("ssh:{}", profile.profile_id);
    let thread_id = ThreadId::new();
    for id in [remote_id.as_str(), "local", remote_id.as_str()] {
        let output = service
            .execute(
                Scope {
                    thread_id,
                    ..scope()
                },
                Action::Bind {
                    environment_id: id.to_owned(),
                },
            )
            .await
            .map_err(anyhow::Error::msg)?;
        assert_eq!(output["environmentId"], id);
    }
    assert_eq!(
        *host.calls.lock().unwrap(),
        ["remote", "bind", "local", "bind", "remote", "bind"]
    );
    Ok(())
}
