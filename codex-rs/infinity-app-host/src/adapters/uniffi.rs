use crate::adapters::android_shell::AndroidShellCallback;
use crate::adapters::exec_server_stream_bridge::ExecServerStreamBridge;
use crate::adapters::exec_server_stream_bridge::close_owned_file_descriptor;
#[cfg(feature = "native-code-mode")]
use crate::adapters::local_process_spawn::AndroidLocalProcessSpawnProvider;
#[cfg(feature = "native-code-mode")]
use crate::adapters::local_process_spawn::LocalProcessSpawnCallback;
use crate::adapters::platform_command_environment::PlatformCommandEnvironmentConfiguration;
use crate::adapters::platform_command_environment::connect_platform_command_environment;
use crate::adapters::platform_command_transport::PlatformCommandCallback;
use crate::adapters::platform_execution_discovery::{
    NativeExecutionDiscoveryCallback, UniFfiExecutionDiscovery,
};
use crate::adapters::platform_ssh_passwords::{NativeSshPasswordStore, UniFfiSshPasswords};
use crate::adapters::platform_tools::PlatformToolCallback;
use crate::adapters::runtime_provider_ssh::SshRuntimeProviderHandle;
use crate::adapters::ssh_execution_provider::AuthenticatedSshSession;
use crate::adapters::ssh_execution_provider::ConnectedSshExecutionProvider;
use crate::adapters::ssh_execution_provider::SshExecutionProviderConfiguration;
use crate::adapters::ssh_execution_provider::SshHostKeyInfo;
use crate::adapters::ssh_execution_provider::WaylandForwardHandle;
use crate::adapters::ssh_execution_provider::WaylandForwardOutcome;
use crate::adapters::ssh_execution_provider::WaylandForwardTermination;
use crate::adapters::ssh_execution_provider::connect_ssh_execution_provider;
use crate::adapters::ssh_execution_provider::inspect_ssh_host_key;
pub use crate::app::global_state::LocalProcessExecution;
use crate::app::global_state::init_global_state_async;
#[cfg(any(feature = "native-code-mode", feature = "webview-code-mode"))]
use crate::app::global_state::init_global_state_with_code_mode_provider;
use crate::app::global_state::with_global_state;
use crate::app::global_state::with_global_state_mut;
use crate::transport::error::RpcBridgeError;
use crate::transport::http_server::HttpServerError;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::JsonRpcEventListener;
use crate::transport::jsonrpc_v2::UNIFFI_CONNECTION_ID;
#[cfg(feature = "webview-code-mode")]
use infinity_code_mode::webview::WebViewCodeModeSessionProvider;
#[cfg(feature = "webview-code-mode")]
use infinity_code_mode::webview::WebViewCodeModeTransport;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use std::sync::{LazyLock, Weak};

static SSH_EXECUTION_SESSIONS: LazyLock<Mutex<HashMap<String, Weak<AuthenticatedSshSession>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const SSH_WAYLAND_STARTUP_GRACE: Duration = Duration::from_secs(3);

struct ActiveWaylandForward {
    _session: Arc<AuthenticatedSshSession>,
    abort: tokio::task::AbortHandle,
    state: Arc<Mutex<WaylandForwardState>>,
}

enum WaylandForwardState {
    Running,
    Ended(Arc<WaylandForwardOutcome>),
    MonitorFailed(String),
}

#[derive(Debug, uniffi::Enum)]
pub enum SshWaylandForwardStatus {
    Running,
    Completed {
        observed_bytes: u64,
        omitted_bytes: u64,
    },
    ExitedWithError {
        exit_status: u32,
        diagnostic: String,
    },
    Signaled {
        signal: String,
        diagnostic: String,
    },
    Disconnected {
        diagnostic: String,
    },
    MonitorFailed {
        diagnostic: String,
    },
}

#[derive(uniffi::Object)]
pub struct CodexEngine {
    #[cfg(feature = "webview-code-mode")]
    webview_code_mode_provider: Option<Arc<WebViewCodeModeSessionProvider>>,
    wayland_forward_sessions: Arc<Mutex<HashMap<String, ActiveWaylandForward>>>,
    runtime_provider_sessions: Arc<Mutex<HashMap<String, Arc<SshRuntimeProviderHandle>>>>,
}

#[uniffi::export(callback_interface)]
pub trait JsonRpcEventCallback: Send + Sync {
    fn on_event(&self, event_json: String);
}

#[cfg(feature = "webview-code-mode")]
#[uniffi::export(callback_interface)]
pub trait WebViewCodeModeCallback: Send + Sync {
    fn dispatch(&self, message_json: String);
}

#[cfg(feature = "webview-code-mode")]
struct UniFFIWebViewCodeModeTransport(Arc<dyn WebViewCodeModeCallback>);

#[cfg(feature = "webview-code-mode")]
impl WebViewCodeModeTransport for UniFFIWebViewCodeModeTransport {
    fn dispatch(&self, message_json: String) {
        self.0.dispatch(message_json);
    }
}

/// iOS 宿主从同一 crate 取得受信任资源，不复制 Android assets。
#[cfg(feature = "webview-code-mode")]
#[derive(uniffi::Record)]
pub struct WebViewCodeModeResources {
    pub index_html: String,
    pub host_js: String,
    pub worker_js: String,
}

#[cfg(feature = "webview-code-mode")]
#[uniffi::export]
pub fn webview_code_mode_resources() -> WebViewCodeModeResources {
    WebViewCodeModeResources {
        index_html: infinity_code_mode::webview::RUNTIME_HTML.to_string(),
        host_js: infinity_code_mode::webview::HOST_JS.to_string(),
        worker_js: infinity_code_mode::webview::WORKER_JS.to_string(),
    }
}

#[derive(Debug, uniffi::Enum)]
pub enum ExecutionProviderTransport {
    WebSocket {
        url: String,
    },
    OwnedFileDescriptor {
        raw_file_descriptor: i32,
    },
    Ssh {
        configuration: SshExecutionProviderConfiguration,
    },
}

#[derive(Debug, uniffi::Record)]
pub struct ExecutionProviderInfo {
    pub shell_name: String,
    pub shell_path: String,
    pub cwd: Option<String>,
    pub platform_os: Option<String>,
    pub executor_version: String,
}

#[derive(Debug, uniffi::Record)]
pub struct RuntimeProviderConnectionInfo {
    pub description_json: String,
    pub remote_executable: String,
}

pub struct UniFFIJsonRpcEventAdapter {
    pub callback: Arc<dyn JsonRpcEventCallback>,
}

impl JsonRpcEventListener for UniFFIJsonRpcEventAdapter {
    fn on_event(&self, event_json: String) {
        self.callback.on_event(event_json);
    }
}

#[uniffi::export]
impl CodexEngine {
    /// Attaches the device-owned tool catalog before the platform admits client calls.
    pub fn attach_platform_tools(
        &self,
        catalog_json: String,
        callback: Box<dyn PlatformToolCallback>,
    ) -> Result<(), RpcBridgeError> {
        let state = with_global_state(|state| state.jsonrpc_state.clone())?;
        state
            .platform_tools
            .attach(&state.client_tools, &catalog_json, Arc::from(callback))
    }

    /// Registers the application's authorized system shell transport.
    pub fn attach_android_shell(
        &self,
        callback: Box<dyn AndroidShellCallback>,
    ) -> Result<(), RpcBridgeError> {
        let (runtime, manager, catalog) = with_global_state(|state| {
            (
                state.rt.handle().clone(),
                state.thread_manager.clone(),
                state.jsonrpc_state.execution_catalog.clone(),
            )
        })
        .map_err(RpcBridgeError::from)?;
        let _runtime = runtime.enter();
        let shell = super::android_shell::environment(Arc::from(callback), &manager, catalog)
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
        manager
            .environment_manager()
            .upsert_composed_remote_environment(super::android_shell::ID.to_owned(), shell)
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))
    }

    #[uniffi::constructor]
    pub async fn create(data_dir: String) -> Arc<Self> {
        let path = PathBuf::from(data_dir);
        init_global_state_async(path)
            .await
            .unwrap_or_else(|error| panic!("{error:#}"));
        Arc::new(Self {
            #[cfg(feature = "webview-code-mode")]
            webview_code_mode_provider: None,
            wayland_forward_sessions: Arc::new(Mutex::new(HashMap::new())),
            runtime_provider_sessions: Arc::new(Mutex::new(HashMap::new())),
        })
    }
}

#[cfg(feature = "native-code-mode")]
#[uniffi::export]
impl CodexEngine {
    #[uniffi::constructor]
    pub async fn create_with_native_code_mode(
        data_dir: String,
        local_process_spawn_callback: Box<dyn LocalProcessSpawnCallback>,
        local_process_execution: LocalProcessExecution,
    ) -> Result<Arc<Self>, RpcBridgeError> {
        let provider = infinity_code_mode::native::NativeCodeModeSessionProvider::new()
            .map_err(RpcBridgeError::Internal)?;
        init_global_state_with_code_mode_provider(
            PathBuf::from(data_dir),
            None,
            Some(Arc::new(provider)),
            Some(Arc::new(AndroidLocalProcessSpawnProvider::new(Arc::from(
                local_process_spawn_callback,
            )))),
            local_process_execution,
        )
        .await
        .map_err(|error| RpcBridgeError::Internal(format!("{error:#}")))?;
        Ok(Arc::new(Self {
            #[cfg(feature = "webview-code-mode")]
            webview_code_mode_provider: None,
            wayland_forward_sessions: Arc::new(Mutex::new(HashMap::new())),
            runtime_provider_sessions: Arc::new(Mutex::new(HashMap::new())),
        }))
    }
}

#[cfg(feature = "webview-code-mode")]
#[uniffi::export]
impl CodexEngine {
    #[uniffi::constructor]
    pub async fn create_with_webview_code_mode(
        data_dir: String,
        callback: Box<dyn WebViewCodeModeCallback>,
        local_process_execution: LocalProcessExecution,
    ) -> Arc<Self> {
        let provider = Arc::new(WebViewCodeModeSessionProvider::new(Arc::new(
            UniFFIWebViewCodeModeTransport(Arc::from(callback)),
        )));
        let provider_for_core: Arc<dyn codex_code_mode_protocol::CodeModeSessionProvider> =
            provider.clone();
        let storage_path_registration: Option<crate::app::global_state::StoragePathRegistration>;
        #[cfg(target_os = "ios")]
        {
            storage_path_registration = Some(Box::new(crate::platform::ios_persisted_paths::register));
        }
        #[cfg(not(target_os = "ios"))]
        {
            storage_path_registration = None;
        }
        init_global_state_with_code_mode_provider(
            PathBuf::from(data_dir),
            storage_path_registration,
            Some(provider_for_core),
            None,
            local_process_execution,
        )
        .await
        .unwrap_or_else(|error| panic!("{error:#}"));
        let runtime_handle = with_global_state(|state| state.rt.handle().clone())
            .unwrap_or_else(|error| panic!("failed to obtain Code Mode runtime handle: {error}"));
        provider.attach_runtime(runtime_handle);
        Arc::new(Self {
            webview_code_mode_provider: Some(provider),
            wayland_forward_sessions: Arc::new(Mutex::new(HashMap::new())),
            runtime_provider_sessions: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn accept_webview_code_mode_message(
        &self,
        message_json: String,
    ) -> Result<(), RpcBridgeError> {
        let provider = self.webview_code_mode_provider.as_ref().ok_or_else(|| {
            RpcBridgeError::Internal("WebView Code Mode callback was not configured".to_string())
        })?;
        provider
            .accept_message(&message_json)
            .map_err(RpcBridgeError::Internal)
    }
}

#[uniffi::export]
impl CodexEngine {
    pub fn configure(&self, json: String) -> Result<(), RpcBridgeError> {
        with_global_state_mut(|state| crate::runtime_env::set_user_env_json(&json, state))
            .map_err(RpcBridgeError::from)?
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))
    }

    pub fn set_user_env_json(&self, json: String) -> Result<(), RpcBridgeError> {
        with_global_state_mut(|state| crate::runtime_env::set_user_env_json(&json, state))
            .map_err(RpcBridgeError::from)?
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))
    }

    /// Injects process-lifetime environment values from a native platform host.
    ///
    /// This API is intentionally separate from user preferences: it does not
    /// write the user environment file and is not connected to the current app UI. A future
    /// desktop or mobile host can use it for transient values such as a proxy.
    pub fn set_runtime_env_json(&self, json: String) -> Result<(), RpcBridgeError> {
        with_global_state_mut(|state| crate::runtime_env::set_runtime_env_json(&json, state))
            .map_err(RpcBridgeError::from)?
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))
    }

    /// Attaches the native read-only discovery callback independently of the WebView.
    pub fn attach_execution_discovery(
        &self,
        callback: Box<dyn NativeExecutionDiscoveryCallback>,
    ) -> Result<(), RpcBridgeError> {
        let catalog = with_global_state(|state| state.jsonrpc_state.execution_catalog.clone())
            .map_err(RpcBridgeError::from)?;
        catalog
            .attach_platform(Arc::new(UniFfiExecutionDiscovery(callback)))
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))
    }

    /// Attaches an optional native credential store; app clients cannot read its passwords.
    pub fn attach_ssh_password_store(
        &self,
        callback: Box<dyn NativeSshPasswordStore>,
    ) -> Result<(), RpcBridgeError> {
        let store = with_global_state(|state| state.jsonrpc_state.execution_catalog.ssh_store())
            .map_err(RpcBridgeError::from)?;
        store.attach_password_store(Arc::new(UniFfiSshPasswords(callback)));
        Ok(())
    }

    /// Registers a platform execution provider as a named exec-server environment.
    ///
    /// WebSocket transports are consumed directly by `EnvironmentManager`. Stream-backed
    /// transports carry standard newline-delimited exec-server JSON-RPC. An owned descriptor's
    /// ownership transfers to Rust even when registration fails, so the caller must not reuse it.
    pub async fn attach_execution_provider(
        &self,
        environment_id: String,
        transport: ExecutionProviderTransport,
    ) -> Result<(), RpcBridgeError> {
        Self::register_execution_provider(environment_id, transport).await
    }
}

impl CodexEngine {
    pub(crate) async fn register_execution_provider(
        environment_id: String,
        transport: ExecutionProviderTransport,
    ) -> Result<(), RpcBridgeError> {
        Self::register_execution_provider_after(
            environment_id,
            transport,
            None,
            std::future::ready(Ok(())),
        )
        .await
    }

    pub(crate) async fn register_execution_provider_after(
        environment_id: String,
        transport: ExecutionProviderTransport,
        reuse_ssh_password_for_port: Option<u16>,
        before_register: impl std::future::Future<Output = Result<(), RpcBridgeError>> + Send,
    ) -> Result<(), RpcBridgeError> {
        if let Err(error) = with_global_state(|_| ()) {
            close_execution_provider_transport(transport);
            return Err(RpcBridgeError::from(error));
        }
        let runtime_handle =
            with_global_state(|state| state.rt.handle().clone()).map_err(RpcBridgeError::from)?;
        let mut ssh_session = None;
        let prepared_transport = match transport {
            ExecutionProviderTransport::WebSocket { url } => {
                PreparedExecutionProviderTransport::WebSocket { url }
            }
            ExecutionProviderTransport::OwnedFileDescriptor {
                raw_file_descriptor,
            } => {
                let _runtime_guard = runtime_handle.enter();
                let bridge = ExecServerStreamBridge::start_owned_file_descriptor(
                    &runtime_handle,
                    raw_file_descriptor,
                )
                .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
                PreparedExecutionProviderTransport::Stream { bridge }
            }
            ExecutionProviderTransport::Ssh { configuration } => {
                let login = reuse_ssh_password_for_port.and_then(|port| {
                    super::ssh_execution_provider::MacScreenSharingLogin::from_configuration(
                        port,
                        &configuration,
                    )
                });
                let provider = runtime_handle
                    .spawn(connect_ssh_execution_provider(configuration))
                    .await
                    .map_err(|error| {
                        RpcBridgeError::Internal(format!("SSH provider task failed: {error}"))
                    })?
                    .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
                match provider {
                    ConnectedSshExecutionProvider::Direct(components, session, sftp) => {
                        if let Some(login) = login {
                            let _ = session.mac_screen_sharing.set(login);
                        }
                        ssh_session = Some(Arc::downgrade(&session));
                        PreparedExecutionProviderTransport::ComposedRemote { components, sftp }
                    }
                    ConnectedSshExecutionProvider::CodexExecServer(stream, session) => {
                        if let Some(login) = login {
                            let _ = session.mac_screen_sharing.set(login);
                        }
                        ssh_session = Some(Arc::downgrade(&session));
                        let _runtime_guard = runtime_handle.enter();
                        let bridge = ExecServerStreamBridge::start_stream(&runtime_handle, stream)
                            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?
                            .with_ssh_session(session);
                        PreparedExecutionProviderTransport::Stream { bridge }
                    }
                    ConnectedSshExecutionProvider::WaylandForward(_) => {
                        return Err(RpcBridgeError::Internal(
                            "Wayland SSH forwarding must use start_ssh_wayland_forward".to_string(),
                        ));
                    }
                    ConnectedSshExecutionProvider::RuntimeProvider(_) => {
                        return Err(RpcBridgeError::Internal(
                            "Runtime Provider must use start_ssh_runtime_provider".to_string(),
                        ));
                    }
                }
            }
        };

        // 传输由本次调用独占；前置操作失败就丢弃，现有注册完全不动。
        before_register.await?;
        with_global_state_mut(|state| {
            let _runtime_guard = runtime_handle.enter();
            match prepared_transport {
                PreparedExecutionProviderTransport::WebSocket { url } => {
                    state
                        .thread_manager
                        .environment_manager()
                        .upsert_environment(environment_id.clone(), url, None)
                        .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
                    state.exec_server_stream_bridges.remove(&environment_id);
                }
                PreparedExecutionProviderTransport::Stream { bridge } => {
                    state
                        .thread_manager
                        .environment_manager()
                        .upsert_environment(
                            environment_id.clone(),
                            bridge.websocket_url().to_string(),
                            None,
                        )
                        .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
                    state
                        .exec_server_stream_bridges
                        .insert(environment_id.clone(), bridge);
                }
                PreparedExecutionProviderTransport::ComposedRemote { components, sftp } => {
                    let filesystem = Arc::clone(&components.filesystem);
                    state
                        .thread_manager
                        .environment_manager()
                        .upsert_composed_remote_environment(environment_id.clone(), components)
                        .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
                    state
                        .jsonrpc_state
                        .remote_previews
                        .register_sftp(&filesystem, &sftp);
                    state.exec_server_stream_bridges.remove(&environment_id);
                }
            }
            let mut sessions = SSH_EXECUTION_SESSIONS
                .lock()
                .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
            sessions.retain(|_, session| session.strong_count() != 0);
            if let Some(session) = ssh_session {
                sessions.insert(environment_id, session);
            } else {
                sessions.remove(&environment_id);
            }
            Ok(())
        })
        .map_err(RpcBridgeError::from)?
    }
}

#[uniffi::export]
impl CodexEngine {
    #[cfg(unix)]
    pub async fn start_ssh_tcp_forward(
        &self,
        environment_id: String,
        host: String,
        port: u16,
        socket_path: String,
    ) -> Result<Arc<super::ssh_tcp_forward::SshTcpForward>, RpcBridgeError> {
        let (runtime, session, profile) = with_global_state(|state| {
            let environment = state
                .thread_manager
                .environment_manager()
                .get_environment(&environment_id);
            let session = environment.and_then(|_| {
                SSH_EXECUTION_SESSIONS
                    .lock()
                    .ok()?
                    .get(&environment_id)?
                    .upgrade()
            });
            let profile = environment_id
                .strip_prefix("ssh:")
                .and_then(|id| uuid::Uuid::parse_str(id).ok())
                .map(|id| super::ssh_tcp_forward::MacScreenSharingProfile {
                    home: state.codex_home.clone(),
                    store: state.jsonrpc_state.execution_catalog.ssh_store(),
                    id,
                });
            (state.rt.handle().clone(), session, profile)
        })
        .map_err(RpcBridgeError::from)?;
        let session =
            session.ok_or_else(|| RpcBridgeError::Internal("没有可复用的 SSH 执行连接".into()))?;
        runtime
            .spawn(super::ssh_tcp_forward::SshTcpForward::start(
                session,
                host,
                port,
                PathBuf::from(socket_path),
                profile,
            ))
            .await
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?
    }

    /// Opens a verified SSH Wayland stream and keeps the SSH session owned by this engine.
    /// The remote command is responsible for starting the GUI client; the local socket is
    /// consumed by the render-pipeline Wayland display session.
    pub async fn start_ssh_wayland_forward(
        &self,
        session_id: String,
        configuration: SshExecutionProviderConfiguration,
    ) -> Result<(), RpcBridgeError> {
        log::debug!("SSH Wayland: entered start_ssh_wayland_forward session={session_id}");
        let runtime_handle =
            with_global_state(|state| state.rt.handle().clone()).map_err(RpcBridgeError::from)?;
        let connect_timeout_ms = configuration.connect_timeout_ms;
        log::debug!(
            "SSH Wayland: starting provider task session={session_id} timeout_ms={connect_timeout_ms}"
        );
        // UniFFI 可能从非 Tokio 线程轮询该方法。计时器必须在 Infinity 的运行时内创建，
        // 否则 provider 任务启动前就会因缺少 reactor 而失败。
        let provider = runtime_handle
            .spawn(async move {
                tokio::time::timeout(
                    std::time::Duration::from_millis(connect_timeout_ms),
                    connect_ssh_execution_provider(configuration),
                )
                .await
            })
            .await
            .map_err(|error| {
                RpcBridgeError::Internal(format!("SSH provider task failed: {error}"))
            })?
            .map_err(|_| {
                RpcBridgeError::Internal(format!(
                    "SSH Wayland provider timed out after {connect_timeout_ms} ms"
                ))
            })?
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
        let handle = match provider {
            ConnectedSshExecutionProvider::WaylandForward(handle) => handle,
            ConnectedSshExecutionProvider::Direct(..)
            | ConnectedSshExecutionProvider::CodexExecServer(..)
            | ConnectedSshExecutionProvider::RuntimeProvider(_) => {
                return Err(RpcBridgeError::Internal(
                    "SSH configuration did not select Wayland forwarding".to_string(),
                ));
            }
        };
        let handle = runtime_handle
            .spawn(async move {
                let mut handle = handle;
                match tokio::time::timeout(SSH_WAYLAND_STARTUP_GRACE, &mut handle.keepalive).await {
                    Ok(Ok(outcome)) => Err(RpcBridgeError::Internal(format!(
                        "远端 Wayland 程序在启动阶段结束，{}",
                        outcome.diagnostic_summary()
                    ))),
                    Ok(Err(error)) => Err(RpcBridgeError::Internal(format!(
                        "远端 Wayland 监视任务在启动阶段异常结束：{error}"
                    ))),
                    Err(_) => Ok(handle),
                }
            })
            .await
            .map_err(|error| {
                RpcBridgeError::Internal(format!("SSH Wayland 启动检查失败：{error}"))
            })??;
        log::info!("SSH Wayland: provider connected session={session_id}");
        let WaylandForwardHandle {
            _session,
            keepalive,
        } = handle;
        let abort = keepalive.abort_handle();
        let state = Arc::new(Mutex::new(WaylandForwardState::Running));
        let monitored_state = Arc::clone(&state);
        let monitored_session_id = session_id.clone();
        runtime_handle.spawn(async move {
            match keepalive.await {
                Ok(outcome) => {
                    let observed_bytes = outcome.observed_bytes();
                    let omitted_bytes = outcome.omitted_bytes();
                    let termination = &outcome.termination;
                    if outcome.is_failure() {
                        log::warn!(
                            "SSH Wayland: remote command failed session={monitored_session_id} termination={termination:?} output_bytes={observed_bytes} omitted_bytes={omitted_bytes}"
                        );
                    } else {
                        log::info!(
                            "SSH Wayland: remote command completed session={monitored_session_id} output_bytes={observed_bytes} omitted_bytes={omitted_bytes}"
                        );
                    }
                    let mut state = monitored_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *state = WaylandForwardState::Ended(Arc::new(outcome));
                }
                Err(error) if error.is_cancelled() => {}
                Err(error) => {
                    log::error!("SSH Wayland: monitor failed session={monitored_session_id}");
                    let mut state = monitored_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *state = WaylandForwardState::MonitorFailed(error.to_string());
                }
            }
        });
        let mut sessions = self
            .wayland_forward_sessions
            .lock()
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
        if let Some(previous) = sessions.insert(
            session_id,
            ActiveWaylandForward {
                _session,
                abort,
                state,
            },
        ) {
            previous.abort.abort();
        }
        Ok(())
    }

    pub fn ssh_wayland_forward_status(
        &self,
        session_id: String,
    ) -> Result<SshWaylandForwardStatus, RpcBridgeError> {
        let sessions = self
            .wayland_forward_sessions
            .lock()
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
        let session = sessions.get(&session_id).ok_or_else(|| {
            RpcBridgeError::Internal(format!("SSH Wayland 会话不存在：{session_id}"))
        })?;
        let state = session
            .state
            .lock()
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
        Ok(match &*state {
            WaylandForwardState::Running => SshWaylandForwardStatus::Running,
            WaylandForwardState::MonitorFailed(diagnostic) => {
                SshWaylandForwardStatus::MonitorFailed {
                    diagnostic: diagnostic.clone(),
                }
            }
            WaylandForwardState::Ended(outcome) => match &outcome.termination {
                WaylandForwardTermination::ExitStatus(0) => SshWaylandForwardStatus::Completed {
                    observed_bytes: outcome.observed_bytes() as u64,
                    omitted_bytes: outcome.omitted_bytes() as u64,
                },
                WaylandForwardTermination::ExitStatus(exit_status) => {
                    SshWaylandForwardStatus::ExitedWithError {
                        exit_status: *exit_status,
                        diagnostic: outcome.diagnostic_summary(),
                    }
                }
                WaylandForwardTermination::ExitSignal(signal) => {
                    SshWaylandForwardStatus::Signaled {
                        signal: format!("{signal:?}"),
                        diagnostic: outcome.diagnostic_summary(),
                    }
                }
                WaylandForwardTermination::Disconnected => SshWaylandForwardStatus::Disconnected {
                    diagnostic: outcome.diagnostic_summary(),
                },
            },
        })
    }

    /// 部署并启动独立 Runtime Provider 控制会话。
    pub async fn start_ssh_runtime_provider(
        &self,
        provider_id: String,
        configuration: SshExecutionProviderConfiguration,
    ) -> Result<RuntimeProviderConnectionInfo, RpcBridgeError> {
        if provider_id.trim().is_empty() {
            return Err(RpcBridgeError::Internal(
                "Runtime Provider id 不能为空".to_string(),
            ));
        }
        let runtime_handle =
            with_global_state(|state| state.rt.handle().clone()).map_err(RpcBridgeError::from)?;
        let provider = runtime_handle
            .spawn(connect_ssh_execution_provider(configuration))
            .await
            .map_err(|error| {
                RpcBridgeError::Internal(format!("Runtime Provider task failed: {error}"))
            })?
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
        let ConnectedSshExecutionProvider::RuntimeProvider(provider) = provider else {
            return Err(RpcBridgeError::Internal(
                "SSH configuration did not select Runtime Provider mode".to_string(),
            ));
        };
        let info = RuntimeProviderConnectionInfo {
            description_json: provider.description_json.clone(),
            remote_executable: provider.remote_executable.clone(),
        };
        self.runtime_provider_sessions
            .lock()
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?
            .insert(provider_id, provider);
        Ok(info)
    }

    pub fn stop_ssh_runtime_provider(&self, provider_id: String) -> Result<(), RpcBridgeError> {
        self.runtime_provider_sessions
            .lock()
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?
            .remove(&provider_id);
        Ok(())
    }

    pub async fn runtime_provider_command_exec(
        &self,
        provider_id: String,
        program: String,
        arguments: Vec<String>,
        working_directory: Option<String>,
        environment: HashMap<String, String>,
    ) -> Result<String, RpcBridgeError> {
        let provider = runtime_provider_session(self, &provider_id)?;
        provider
            .call(
                "command.exec",
                &serde_json::json!({
                    "program": program,
                    "args": arguments,
                    "cwd": working_directory,
                    "env": environment,
                    "display": { "kind": "none" },
                }),
            )
            .await
            .map(|value| value.to_string())
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))
    }

    pub async fn runtime_provider_display_open(
        &self,
        provider_id: String,
        owner_id: String,
    ) -> Result<String, RpcBridgeError> {
        let provider = runtime_provider_session(self, &provider_id)?;
        let result = provider
            .call("display.open", &serde_json::json!({ "ownerId": owner_id }))
            .await
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
        let remote_socket = result
            .get("remoteSocket")
            .and_then(serde_json::Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| {
                RpcBridgeError::Internal("display.open 响应缺少 remoteSocket".to_string())
            })?;
        provider
            .forward_display_socket(remote_socket)
            .await
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
        result
            .get("sessionId")
            .and_then(serde_json::Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| RpcBridgeError::Internal("display.open 响应缺少 sessionId".to_string()))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn runtime_provider_display_launch(
        &self,
        provider_id: String,
        display_session_id: String,
        program: String,
        arguments: Vec<String>,
        working_directory: Option<String>,
        environment: HashMap<String, String>,
    ) -> Result<String, RpcBridgeError> {
        let provider = runtime_provider_session(self, &provider_id)?;
        provider
            .call(
                "display.launch",
                &serde_json::json!({
                    "sessionId": display_session_id,
                    "program": program,
                    "args": arguments,
                    "cwd": working_directory,
                    "env": environment,
                }),
            )
            .await
            .map(|value| value.to_string())
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))
    }

    pub async fn runtime_provider_display_close(
        &self,
        provider_id: String,
        display_session_id: String,
    ) -> Result<(), RpcBridgeError> {
        let provider = runtime_provider_session(self, &provider_id)?;
        provider
            .call(
                "display.close",
                &serde_json::json!({ "sessionId": display_session_id }),
            )
            .await
            .map(|_| ())
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))
    }

    pub fn stop_ssh_wayland_forward(&self, session_id: String) -> Result<(), RpcBridgeError> {
        let mut sessions = self
            .wayland_forward_sessions
            .lock()
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
        if let Some(previous) = sessions.remove(&session_id) {
            previous.abort.abort();
        }
        Ok(())
    }

    /// Registers a platform-owned incrementally observed command executor as a named environment.
    ///
    /// The callback only owns command dispatch. Codex process state, environment policy,
    /// capability declaration, and unsupported-operation semantics remain in Rust.
    pub async fn attach_platform_command_execution_provider(
        &self,
        environment_id: String,
        configuration: PlatformCommandEnvironmentConfiguration,
        callback: Box<dyn PlatformCommandCallback>,
    ) -> Result<(), RpcBridgeError> {
        let (runtime_handle, host_runtime_keys) = with_global_state(|state| {
            let runtime_env = state
                .runtime_env
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (state.rt.handle().clone(), runtime_env.affected_keys())
        })
        .map_err(RpcBridgeError::from)?;
        let components = connect_platform_command_environment(
            configuration,
            Arc::from(callback),
            host_runtime_keys,
        )
        .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
        with_global_state_mut(|state| {
            let _runtime_guard = runtime_handle.enter();
            state
                .thread_manager
                .environment_manager()
                .upsert_composed_remote_environment(environment_id.clone(), components)
                .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;
            state.exec_server_stream_bridges.remove(&environment_id);
            SSH_EXECUTION_SESSIONS
                .lock()
                .map_err(|error| RpcBridgeError::Internal(error.to_string()))?
                .remove(&environment_id);
            Ok(())
        })
        .map_err(RpcBridgeError::from)?
    }

    /// Connects to a registered execution provider and returns its reported environment metadata.
    pub async fn execution_provider_info(
        &self,
        environment_id: String,
    ) -> Result<ExecutionProviderInfo, RpcBridgeError> {
        let (environment, runtime_handle) = with_global_state(|state| {
            (
                state
                    .thread_manager
                    .environment_manager()
                    .get_environment(&environment_id),
                state.rt.handle().clone(),
            )
        })
        .map_err(RpcBridgeError::from)?;
        let environment = environment.ok_or_else(|| {
            RpcBridgeError::Internal(format!("unknown execution provider `{environment_id}`"))
        })?;
        let info = runtime_handle
            .spawn(async move { environment.force_info().await })
            .await
            .map_err(|error| {
                RpcBridgeError::Internal(format!("execution provider info task failed: {error}"))
            })?
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))?;

        Ok(ExecutionProviderInfo {
            shell_name: info.shell.name,
            shell_path: info.shell.path,
            cwd: info.cwd.map(|path| path.to_string()),
            platform_os: info.platform_os,
            executor_version: info.executor_version,
        })
    }

    /// Reads the SSH host key before any user credential is sent.
    pub async fn inspect_ssh_host_key(
        &self,
        host: String,
        port: u16,
        connect_timeout_ms: u64,
    ) -> Result<SshHostKeyInfo, RpcBridgeError> {
        let runtime_handle =
            with_global_state(|state| state.rt.handle().clone()).map_err(RpcBridgeError::from)?;
        runtime_handle
            .spawn(inspect_ssh_host_key(host, port, connect_timeout_ms))
            .await
            .map_err(|error| {
                RpcBridgeError::Internal(format!("SSH host key inspection task failed: {error}"))
            })?
            .map_err(|error| RpcBridgeError::Internal(error.to_string()))
    }

    pub fn start_http_server(&self, bind_addr: String) -> Result<(), RpcBridgeError> {
        let result = with_global_state_mut(|state| {
            crate::transport::http_server::start_http_server(state, bind_addr)
        })
        .map_err(RpcBridgeError::from)?;
        result.map_err(map_http_server_error)?;
        Ok(())
    }

    pub fn stop_http_server(&self) -> Result<(), RpcBridgeError> {
        let result = with_global_state_mut(crate::transport::http_server::stop_http_server)
            .map_err(RpcBridgeError::from)?;
        result.map_err(map_http_server_error)?;
        Ok(())
    }

    pub async fn call_jsonrpc(&self, payload: String) -> Result<String, RpcBridgeError> {
        let (ctx, rt_handle) =
            with_global_state(|state| (JsonRpcContext::new(state), state.rt.handle().clone()))
                .map_err(RpcBridgeError::from)?;

        match rt_handle
            .spawn(async move {
                crate::transport::jsonrpc_v2::handle_jsonrpc_to_payload(&ctx, payload.as_str())
                    .await
            })
            .await
        {
            Ok(result) => result.map(std::option::Option::unwrap_or_default),
            Err(e) => Err(RpcBridgeError::Internal(format!("Tokio join error: {e}"))),
        }
    }

    pub fn subscribe_jsonrpc(
        &self,
        callback: Box<dyn JsonRpcEventCallback>,
    ) -> Result<u64, RpcBridgeError> {
        let listener_id = with_global_state(|state| {
            let adapter = Arc::new(UniFFIJsonRpcEventAdapter {
                callback: Arc::from(callback),
            });
            state
                .jsonrpc_state
                .hub()
                .set_listener_for_connection(UNIFFI_CONNECTION_ID, adapter);
            UNIFFI_CONNECTION_ID
        })
        .map_err(RpcBridgeError::from)?;
        Ok(listener_id)
    }
}

fn runtime_provider_session(
    engine: &CodexEngine,
    provider_id: &str,
) -> Result<Arc<SshRuntimeProviderHandle>, RpcBridgeError> {
    engine
        .runtime_provider_sessions
        .lock()
        .map_err(|error| RpcBridgeError::Internal(error.to_string()))?
        .get(provider_id)
        .cloned()
        .ok_or_else(|| {
            RpcBridgeError::Internal(format!("Runtime Provider 会话不存在：{provider_id}"))
        })
}

fn close_execution_provider_transport(transport: ExecutionProviderTransport) {
    match transport {
        ExecutionProviderTransport::OwnedFileDescriptor {
            raw_file_descriptor,
        } => close_owned_file_descriptor(raw_file_descriptor),
        ExecutionProviderTransport::WebSocket { .. } | ExecutionProviderTransport::Ssh { .. } => {}
    }
}

enum PreparedExecutionProviderTransport {
    WebSocket {
        url: String,
    },
    Stream {
        bridge: ExecServerStreamBridge,
    },
    ComposedRemote {
        components: codex_exec_server::ComposedRemoteEnvironment,
        sftp: Arc<russh_sftp::client::SftpSession>,
    },
}

fn map_http_server_error(err: HttpServerError) -> RpcBridgeError {
    RpcBridgeError::Internal(err.to_string())
}
