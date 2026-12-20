use crate::adapters::exec_server_stream_bridge::ExecServerStreamBridge;
use crate::instance::InstanceRegistry;
use crate::platform::DEFAULT_LOCAL_PROCESS_EXECUTION;
use crate::platform::validate_local_process_execution;
use crate::transport::jsonrpc_v2::JsonRpcState;
use anyhow::Context;
use codex_code_mode_protocol::CodeModeSessionProvider;
use codex_core::StateDbHandle;
use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_login::AuthManager;
use codex_state::storage_paths::StoragePathLease;
use codex_thread_store::ThreadStore;

use lazy_static::lazy_static;
use log::info;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use tokio::runtime::Runtime;

// 与 app-server 的 Tokio worker 栈保持一致。config/read 等上游配置路径在
// debug 构建下会经过较深的 serde/toml 转换，默认 worker 栈不够。
const RUNTIME_WORKER_STACK_SIZE: usize = 16 * 1024 * 1024;

#[cfg(target_os = "android")]
fn prepare_platform_env_vars(codex_home: &std::path::Path, env_vars: &mut HashMap<String, String>) {
    crate::platform::android::prepare_android_ca_bundle(codex_home, env_vars);
}

#[cfg(not(target_os = "android"))]
fn prepare_platform_env_vars(
    _codex_home: &std::path::Path,
    _env_vars: &mut HashMap<String, String>,
) {
}

// 全局核心状态只表示已经初始化完成的运行时容器。
pub struct GlobalCoreState {
    pub rt: Runtime,
    pub config: Arc<Config>,
    pub state_db: Option<StateDbHandle>,
    pub thread_store: Arc<dyn ThreadStore>,
    pub thread_manager: Arc<ThreadManager>,
    pub code_mode_session_provider: Option<Arc<dyn CodeModeSessionProvider>>,
    pub local_process_spawn_provider:
        Option<Arc<dyn infinity_exec_hooks::local::LocalProcessSpawnProvider>>,
    pub local_process_execution: LocalProcessExecution,
    #[allow(dead_code)]
    pub auth_manager: Arc<AuthManager>,
    pub codex_home: PathBuf,
    pub env_vars: Arc<Mutex<HashMap<String, String>>>,
    pub inherited_env: HashMap<String, String>,
    pub runtime_env: Arc<Mutex<crate::app::runtime_env::RuntimeEnvPlan>>,
    pub user_env: Arc<Mutex<HashMap<String, String>>>,
    pub instances: Arc<InstanceRegistry>,
    pub jsonrpc_state: Arc<JsonRpcState>,
    pub(crate) http_server: Option<crate::transport::http_server::HttpServerHandle>,
    pub(crate) exec_server_stream_bridges: HashMap<String, ExecServerStreamBridge>,
}

#[cfg(target_os = "android")]
pub struct GlobalAndroidState;

#[cfg(feature = "desktop")]
pub struct GlobalDesktopState {
    pub ui_ws_server: Option<crate::platform::desktop::ui_ws_server::UiWsServerHandle>,
}

#[cfg(feature = "desktop")]
lazy_static! {
    pub static ref GLOBAL_DESKTOP_STATE: Mutex<Option<GlobalDesktopState>> = Mutex::new(None);
}

lazy_static! {
    static ref GLOBAL_INIT_STATE: Mutex<GlobalInitState> =
        Mutex::new(GlobalInitState::Uninitialized);
    pub static ref GLOBAL_STATE: Mutex<Option<GlobalCoreState>> = Mutex::new(None);
}

static NEXT_INIT_TOKEN: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
enum GlobalInitState {
    Uninitialized,
    Initializing { path: PathBuf, token: u64 },
    Ready(PathBuf),
}

struct GlobalInitGuard {
    path: PathBuf,
    token: u64,
    committed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GlobalStateError {
    NotInitialized,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum LocalProcessExecution {
    Disabled,
    Enabled,
    /// 内嵌命令和本机脚本使用独立的扩展进程，仍不允许启动系统子进程。
    EmbeddedWorkers,
}

impl LocalProcessExecution {
    pub(crate) fn supports_parallel_embedded_calls(self) -> bool {
        matches!(self, Self::EmbeddedWorkers)
    }
}

impl std::fmt::Display for GlobalStateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInitialized => write!(f, "Not initialized"),
        }
    }
}

impl std::error::Error for GlobalStateError {}

pub async fn init_global_state_async(codex_home_path: PathBuf) -> anyhow::Result<()> {
    init_global_state_with_code_mode_provider(
        codex_home_path,
        None,
        None,
        None,
        DEFAULT_LOCAL_PROCESS_EXECUTION,
    )
    .await
}

pub(crate) type StoragePathRegistration =
    Box<dyn FnOnce(&Path, &Path) -> anyhow::Result<StoragePathLease> + Send>;

pub(crate) async fn init_global_state_with_code_mode_provider(
    codex_home_path: PathBuf,
    storage_path_registration: Option<StoragePathRegistration>,
    code_mode_session_provider: Option<Arc<dyn CodeModeSessionProvider>>,
    local_process_spawn_provider: Option<
        Arc<dyn infinity_exec_hooks::local::LocalProcessSpawnProvider>,
    >,
    local_process_execution: LocalProcessExecution,
) -> anyhow::Result<()> {
    validate_local_process_execution(local_process_execution).map_err(anyhow::Error::msg)?;
    crate::logging::init_logging();
    let Some(init_guard) = begin_global_init(codex_home_path.clone())? else {
        return Ok(());
    };
    info!("Codex Core initializing at {codex_home_path:?}");

    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("infinity-app-host-init".to_string())
        .spawn(move || {
            let mut init_guard = init_guard;
            let result = build_global_state_on_owned_runtime(
                codex_home_path,
                storage_path_registration,
                code_mode_session_provider,
                local_process_spawn_provider,
                local_process_execution,
            )
            .map(|state| {
                commit_global_init(&mut init_guard, state);
                info!("Codex Core Initialized successfully");
            });
            // 先释放失败的尝试，再通知调用方；下一次重试不会撞到上一轮的初始化锁。
            drop(init_guard);
            let _ = tx.send(result);
        })
        .context("Failed to spawn Codex Core initialization thread")?;

    rx.await
        .context("Codex Core initialization thread exited before reporting completion")?
}

fn build_global_state_on_owned_runtime(
    codex_home_path: PathBuf,
    storage_path_registration: Option<StoragePathRegistration>,
    code_mode_session_provider: Option<Arc<dyn CodeModeSessionProvider>>,
    local_process_spawn_provider: Option<
        Arc<dyn infinity_exec_hooks::local::LocalProcessSpawnProvider>,
    >,
    local_process_execution: LocalProcessExecution,
) -> anyhow::Result<GlobalCoreState> {
    let rt = build_runtime().context("Failed to create Tokio runtime")?;
    let parts = rt.block_on(build_global_state_parts(
        codex_home_path,
        storage_path_registration,
        code_mode_session_provider,
        local_process_spawn_provider,
        local_process_execution,
    ))?;

    Ok(GlobalCoreState {
        rt,
        config: parts.config,
        state_db: parts.state_db,
        thread_store: parts.thread_store,
        thread_manager: parts.thread_manager,
        code_mode_session_provider: parts.code_mode_session_provider,
        local_process_spawn_provider: parts.local_process_spawn_provider,
        local_process_execution,
        auth_manager: parts.auth_manager,
        codex_home: parts.codex_home,
        env_vars: Arc::new(Mutex::new(parts.env_vars)),
        inherited_env: parts.inherited_env,
        runtime_env: Arc::new(Mutex::new(
            crate::app::runtime_env::RuntimeEnvPlan::default(),
        )),
        user_env: Arc::new(Mutex::new(parts.user_env)),
        instances: parts.instances,
        jsonrpc_state: parts.jsonrpc_state,
        http_server: None,
        exec_server_stream_bridges: HashMap::new(),
    })
}

struct GlobalCoreStateParts {
    config: Arc<Config>,
    state_db: Option<StateDbHandle>,
    thread_store: Arc<dyn ThreadStore>,
    thread_manager: Arc<ThreadManager>,
    code_mode_session_provider: Option<Arc<dyn CodeModeSessionProvider>>,
    local_process_spawn_provider:
        Option<Arc<dyn infinity_exec_hooks::local::LocalProcessSpawnProvider>>,
    auth_manager: Arc<AuthManager>,
    codex_home: PathBuf,
    env_vars: HashMap<String, String>,
    inherited_env: HashMap<String, String>,
    user_env: HashMap<String, String>,
    instances: Arc<InstanceRegistry>,
    jsonrpc_state: Arc<JsonRpcState>,
}

async fn build_global_state_parts(
    codex_home_path: PathBuf,
    storage_path_registration: Option<StoragePathRegistration>,
    code_mode_session_provider: Option<Arc<dyn CodeModeSessionProvider>>,
    local_process_spawn_provider: Option<
        Arc<dyn infinity_exec_hooks::local::LocalProcessSpawnProvider>,
    >,
    local_process_execution: LocalProcessExecution,
) -> anyhow::Result<GlobalCoreStateParts> {
    let mut inherited_env = std::env::vars().collect::<HashMap<_, _>>();
    let user_env_vars = crate::storage::read_env_vars(&codex_home_path)
        .context("Failed to read persisted environment")?;
    let mut merged_env_vars = user_env_vars.clone().into_hash_map();
    prepare_platform_env_vars(&codex_home_path, &mut merged_env_vars);

    for (key, value) in &merged_env_vars {
        if !user_env_vars.as_map().contains_key(key) {
            inherited_env.insert(key.clone(), value.clone());
        }
    }

    for (key, value) in &merged_env_vars {
        unsafe {
            std::env::set_var(key, value);
        }
    }

    // 上游运行时持有唯一的 ThreadManager；宿主只拿回扩展服务引用。
    unsafe {
        std::env::set_var("CODEX_HOME", &codex_home_path);
    }
    crate::domain::workspace::get_or_create_default_workspace(&codex_home_path)
        .context("Failed to prepare default workspace")?;
    let config = build_config(codex_home_path.clone()).await?;
    let storage_paths = storage_path_registration
        .map(|register| register(&codex_home_path, config.sqlite_config().home()))
        .transpose()
        .context("无法配置会话存储路径")?;
    let direct_namespaces = toml::Value::try_from(&config.code_mode.direct_only_tool_namespaces)
        .context("Failed to encode Code Mode tool namespaces")?;
    let instances = Arc::new(InstanceRegistry::new());
    let (transport_tx, transport_rx) =
        tokio::sync::mpsc::channel(codex_app_server_transport::CHANNEL_CAPACITY);
    let model_connections = crate::storage::ModelConnections::open(&codex_home_path)
        .context("无法读取模型连接设置")?;
    let jsonrpc_state = Arc::new(JsonRpcState::new(
        crate::transport::jsonrpc_v2::upstream::UpstreamTransport::new(transport_tx.clone()),
        model_connections,
    ));
    if let Some(provider) = config.model_providers.get("deepseek") {
        jsonrpc_state.deepseek_search_rounds.set_connection(
            provider.wire_api.into(),
            jsonrpc_state
                .model_connections
                .standalone_web_search("deepseek")
                .unwrap_or(true),
        );
    }
    jsonrpc_state.upstream.bind(&jsonrpc_state);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let hooks = Arc::new(super::upstream_hooks::HostHooks {
        _storage_paths: storage_paths,
        startup: Mutex::new(super::upstream_hooks::HostStartup::AwaitingServices(
            ready_tx,
        )),
        state: jsonrpc_state.clone(),
        agent_tools: infinity_agent_tools::AgentTools::new(
            codex_home_path.clone(),
            jsonrpc_state.execution_catalog.clone(),
            cfg!(target_os = "android").then(|| {
                Arc::new(infinity_execution_environments::actions::Service::new(
                    codex_home_path.clone(),
                    jsonrpc_state.execution_catalog.clone(),
                    Arc::new(super::execution_actions::ExecutionHost::new(&jsonrpc_state)),
                ))
            }),
            Arc::new(super::conversation_relay::ConversationRelayHost::new(
                &jsonrpc_state,
            )),
        ),
        local_execution: local_process_execution,
        code_mode: code_mode_session_provider.clone(),
        spawn: local_process_spawn_provider.clone(),
    });
    let mut raw_overrides = crate::domain::config_policy::cli_overrides();
    raw_overrides.extend([
        format!("features.code_mode.direct_only_tool_namespaces={direct_namespaces}"),
        format!(
            "features.code_mode.enabled={}",
            config.features.enabled(codex_features::Feature::CodeMode)
        ),
    ]);
    let mut server = tokio::spawn(codex_app_server::run_main_with_host_transport(
        Default::default(),
        codex_utils_cli::CliConfigOverrides { raw_overrides },
        Default::default(),
        true,
        false,
        codex_app_server_transport::AppServerTransport::Off,
        codex_protocol::protocol::SessionSource::Cli,
        Default::default(),
        codex_app_server::AppServerRuntimeOptions {
            install_shutdown_signal_handler: false,
            // 不启动官方目录同步或第三方市场自动升级。
            plugin_startup_tasks: codex_app_server::PluginStartupTasks::Skip,
            remote_control_startup_mode:
                codex_app_server_transport::RemoteControlStartupMode::DisabledEphemeral,
            ..Default::default()
        },
        hooks,
        Some((transport_tx, transport_rx)),
    ));
    let services = tokio::select! {
        ready = ready_rx => match ready {
            Ok(services) => services,
            Err(_) => return Err(app_server_startup_error(server.await)),
        },
        result = &mut server => return Err(app_server_startup_error(result)),
    };
    crate::transport::jsonrpc_v2::openai_catalog::observe(
        &services.manager,
        &services.config,
        &jsonrpc_state,
    );
    // Tokio 运行时负责服务任务生命周期，不能在每次配置变更时替换它。
    tokio::spawn(async move {
        match server.await {
            Ok(Ok(_)) => log::info!("上游 app-server 已退出"),
            result => log::error!("上游 app-server 异常退出：{result:?}"),
        }
    });
    Ok(GlobalCoreStateParts {
        config: services.config,
        state_db: services.state_db,
        thread_store: services.store,
        thread_manager: services.manager,
        code_mode_session_provider,
        local_process_spawn_provider,
        auth_manager: services.auth,
        codex_home: codex_home_path,
        env_vars: merged_env_vars,
        inherited_env,
        user_env: user_env_vars.into_hash_map(),
        instances,
        jsonrpc_state,
    })
}

fn app_server_startup_error<T>(
    result: Result<std::io::Result<T>, tokio::task::JoinError>,
) -> anyhow::Error {
    match result {
        Ok(Err(error)) => anyhow::Error::new(error).context("app-server failed to start"),
        Err(error) => anyhow::Error::new(error).context("app-server startup task terminated"),
        Ok(Ok(_)) => anyhow::anyhow!("app-server exited before providing startup services"),
    }
}

#[cfg(test)]
#[test]
fn startup_failure_preserves_app_server_cause() {
    let original = std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "timed out waiting for cloud config bundle",
    );
    let error = app_server_startup_error::<()>(Ok(Err(original)));
    assert!(error.to_string().contains("app-server failed to start"));
    assert_eq!(
        error
            .downcast_ref::<std::io::Error>()
            .expect("应保留 app-server 原始错误")
            .kind(),
        std::io::ErrorKind::TimedOut
    );
    assert!(format!("{error:#}").contains("timed out waiting for cloud config bundle"));
}

pub(crate) async fn build_config(codex_home_path: PathBuf) -> anyhow::Result<Arc<Config>> {
    let mut config = codex_core::config::ConfigBuilder::default()
        .codex_home(codex_home_path)
        .cli_overrides(
            codex_utils_cli::CliConfigOverrides {
                raw_overrides: crate::domain::config_policy::cli_overrides(),
            }
            .parse_overrides()
            .map_err(anyhow::Error::msg)?,
        )
        .build()
        .await
        .context("Failed to load startup configuration")?;
    crate::domain::tool_exposure::apply(&mut config);
    Ok(Arc::new(config))
}

fn build_runtime() -> std::io::Result<Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(RUNTIME_WORKER_STACK_SIZE)
        .enable_all()
        .build()
}

#[cfg(test)]
#[path = "upstream_runtime_tests.rs"]
mod upstream_runtime_tests;

fn begin_global_init(codex_home_path: PathBuf) -> anyhow::Result<Option<GlobalInitGuard>> {
    let mut init_state = GLOBAL_INIT_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match *init_state {
        GlobalInitState::Uninitialized => {
            let token = NEXT_INIT_TOKEN.fetch_add(1, Ordering::Relaxed);
            *init_state = GlobalInitState::Initializing {
                path: codex_home_path.clone(),
                token,
            };
            Ok(Some(GlobalInitGuard {
                path: codex_home_path,
                token,
                committed: false,
            }))
        }
        GlobalInitState::Initializing {
            path: ref active_path,
            ..
        } => {
            anyhow::bail!("Global state initialization is already in progress for {active_path:?}");
        }
        GlobalInitState::Ready(ref active_path) if active_path == &codex_home_path => Ok(None),
        GlobalInitState::Ready(ref active_path) => {
            anyhow::bail!(
                "Global state is already initialized for {active_path:?}, got {codex_home_path:?}"
            );
        }
    }
}

fn commit_global_init(init_guard: &mut GlobalInitGuard, state: GlobalCoreState) {
    let mut init_state = GLOBAL_INIT_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match *init_state {
        GlobalInitState::Initializing {
            path: ref active_path,
            token,
        } if active_path == &init_guard.path && token == init_guard.token => {
            *GLOBAL_STATE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(state);
            *init_state = GlobalInitState::Ready(init_guard.path.clone());
            init_guard.committed = true;
        }
        ref other => {
            panic!(
                "Global state initialization token mismatch: expected {:?}/{} got {other:?}",
                init_guard.path, init_guard.token
            );
        }
    }
}

fn rollback_global_init(path: &PathBuf, token: u64) {
    let mut init_state = GLOBAL_INIT_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let GlobalInitState::Initializing {
        path: active_path,
        token: active_token,
    } = &*init_state
        && active_path == path
        && *active_token == token
    {
        *init_state = GlobalInitState::Uninitialized;
    }
}

impl Drop for GlobalInitGuard {
    fn drop(&mut self) {
        if !self.committed {
            rollback_global_init(&self.path, self.token);
        }
    }
}

pub fn with_global_state<T>(f: impl FnOnce(&GlobalCoreState) -> T) -> Result<T, GlobalStateError> {
    let guard = GLOBAL_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let state = guard.as_ref().ok_or(GlobalStateError::NotInitialized)?;
    Ok(f(state))
}

pub fn with_global_state_mut<T>(
    f: impl FnOnce(&mut GlobalCoreState) -> T,
) -> Result<T, GlobalStateError> {
    let mut guard = GLOBAL_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let state = guard.as_mut().ok_or(GlobalStateError::NotInitialized)?;
    Ok(f(state))
}
