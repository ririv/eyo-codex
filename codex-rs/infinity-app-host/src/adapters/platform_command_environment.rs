//! Composed execution environment backed by a platform-owned command API.

use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use codex_exec_server::ByteChunk;
use codex_exec_server::ComposedRemoteEnvironment;
use codex_exec_server::CopyOptions;
use codex_exec_server::CreateDirectoryOptions;
use codex_exec_server::EnvironmentCapabilities;
use codex_exec_server::EnvironmentInfo;
use codex_exec_server::ExecBackend;
use codex_exec_server::ExecBackendFuture;
use codex_exec_server::ExecOutputStream;
use codex_exec_server::ExecParams;
use codex_exec_server::ExecProcess;
use codex_exec_server::ExecProcessEvent;
use codex_exec_server::ExecProcessEventLog;
use codex_exec_server::ExecProcessEventReceiver;
use codex_exec_server::ExecProcessFuture;
use codex_exec_server::ExecServerError;
use codex_exec_server::ExecutorFileSystem;
use codex_exec_server::ExecutorFileSystemFuture;
use codex_exec_server::FileMetadata;
use codex_exec_server::FileSystemReadStream;
use codex_exec_server::FileSystemSandboxContext;
use codex_exec_server::GetMetadataOptions;
use codex_exec_server::HttpClient;
use codex_exec_server::HttpRequestParams;
use codex_exec_server::HttpRequestResponse;
use codex_exec_server::HttpResponseBodyStream;
use codex_exec_server::ProcessFileSystemIsolation;
use codex_exec_server::ProcessId;
use codex_exec_server::ProcessOutputChunk;
use codex_exec_server::ProcessSignal;
use codex_exec_server::ReadDirectoryEntry;
use codex_exec_server::ReadFileOptions;
use codex_exec_server::ReadResponse;
use codex_exec_server::RemoveOptions;
use codex_exec_server::ShellInfo;
use codex_exec_server::StartedExecProcess;
use codex_exec_server::WalkOptions;
use codex_exec_server::WalkOutcome;
use codex_exec_server::WriteFileOptions;
use codex_exec_server::WriteResponse;
use codex_exec_server::WriteStatus;
use codex_sandboxing::SandboxType;
use codex_utils_path_uri::PathUri;
use futures_util::future::BoxFuture;
use tokio::sync::Mutex;
use tokio::sync::Notify;
use tokio::sync::watch;

use super::external_environment::resolve_external_environment;
use super::platform_command_transport::PlatformCommandCallback;
use super::platform_command_transport::PlatformCommandRequest;
use super::platform_command_transport::PlatformProcessControl;
use super::platform_command_transport::drive_platform_command;

const EVENT_CAPACITY: usize = 256;
const EVENT_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, uniffi::Record)]
pub struct PlatformCommandEnvironmentConfiguration {
    pub shell_name: String,
    pub shell_path: String,
    pub cwd: String,
    pub user_home_dir: String,
    pub temp_dir: String,
    pub platform_os: String,
    pub executor_version: String,
    pub inherited_environment: HashMap<String, String>,
    pub required_environment: HashMap<String, String>,
}

pub(super) fn connect_platform_command_environment(
    configuration: PlatformCommandEnvironmentConfiguration,
    callback: Arc<dyn PlatformCommandCallback>,
    host_runtime_keys: HashSet<String>,
) -> Result<ComposedRemoteEnvironment, ExecServerError> {
    let cwd = path_uri(&configuration.cwd)?;
    let user_home_dir = path_uri(&configuration.user_home_dir)?;
    let temp_dir = path_uri(&configuration.temp_dir)?;
    let directory = super::platform_directory::PlatformDirectoryReader {
        callback: Arc::clone(&callback),
        shell: configuration.shell_path.clone(),
        environment: resolve_environment(
            &configuration.inherited_environment,
            &configuration.required_environment,
            None,
            &HashMap::new(),
            &host_runtime_keys,
        ),
    };
    let mut capabilities = EnvironmentCapabilities::default();
    capabilities.process_filesystem_isolation = ProcessFileSystemIsolation::ExternalBoundary;
    let info = EnvironmentInfo {
        prepend_path_dirs: Vec::new(),
        shell: ShellInfo {
            name: configuration.shell_name,
            path: configuration.shell_path,
        },
        executor_version: configuration.executor_version,
        provider_id: None,
        cwd: Some(cwd),
        user_home_dir: Some(user_home_dir),
        platform_os: Some(configuration.platform_os),
        temporary_directories: Some(vec![temp_dir.clone()]),
        temp_dir: Some(temp_dir),
        capabilities,
    };

    Ok(ComposedRemoteEnvironment {
        info,
        exec_backend: Arc::new(PlatformCommandExecBackend {
            callback,
            inherited_environment: Arc::new(configuration.inherited_environment),
            required_environment: Arc::new(configuration.required_environment),
            host_runtime_keys: Arc::new(host_runtime_keys),
        }),
        filesystem: Arc::new(PlatformCommandFileSystem {
            directory: Some(directory),
        }),
        http_client: Arc::new(UnsupportedPlatformCommandHttpClient),
    })
}

pub(super) fn command_only_environment(
    cwd: PathUri,
    shell: ShellInfo,
    exec_backend: Arc<dyn ExecBackend>,
) -> ComposedRemoteEnvironment {
    let mut capabilities = EnvironmentCapabilities::default();
    capabilities.process_filesystem_isolation = ProcessFileSystemIsolation::ExternalBoundary;
    ComposedRemoteEnvironment {
        info: EnvironmentInfo {
            prepend_path_dirs: Vec::new(),
            shell,
            executor_version: env!("CARGO_PKG_VERSION").to_owned(),
            provider_id: None,
            cwd: Some(cwd),
            user_home_dir: None,
            platform_os: Some("android".into()),
            temporary_directories: None,
            temp_dir: None,
            capabilities,
        },
        exec_backend,
        filesystem: Arc::new(PlatformCommandFileSystem { directory: None }),
        http_client: Arc::new(UnsupportedPlatformCommandHttpClient),
    }
}

fn path_uri(path: &str) -> Result<PathUri, ExecServerError> {
    PathUri::from_host_native_path(path)
        .map_err(|error| protocol_error(format!("平台执行环境路径无效 `{path}`：{error}")))
}

struct PlatformCommandExecBackend {
    callback: Arc<dyn PlatformCommandCallback>,
    inherited_environment: Arc<HashMap<String, String>>,
    required_environment: Arc<HashMap<String, String>>,
    host_runtime_keys: Arc<HashSet<String>>,
}

impl ExecBackend for PlatformCommandExecBackend {
    fn start(&self, params: ExecParams) -> ExecBackendFuture<'_> {
        Box::pin(async move {
            validate_exec_params(&params)?;
            let cwd = params
                .cwd
                .to_abs_path()
                .map_err(|error| protocol_error(format!("平台命令工作目录无效：{error}")))?
                .to_string_lossy()
                .into_owned();
            let request = PlatformCommandRequest {
                process_id: params.process_id.to_string(),
                thread_id: platform_command_thread_id(&params),
                argv: params.argv,
                cwd,
                environment: resolve_environment(
                    &self.inherited_environment,
                    &self.required_environment,
                    params.env_policy.as_ref(),
                    &params.env,
                    &self.host_runtime_keys,
                ),
            };
            let process = Arc::new(PlatformCommandProcess::new(params.process_id));
            let callback = Arc::clone(&self.callback);
            let process_for_task = Arc::clone(&process);
            tokio::spawn(async move {
                drive_platform_command(callback, request, process_for_task).await;
            });

            Ok(StartedExecProcess {
                process,
                sandbox_type: Some(SandboxType::None),
            })
        })
    }
}

fn platform_command_thread_id(params: &ExecParams) -> Option<String> {
    params
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.thread_id.as_ref())
        .map(ToString::to_string)
}

pub(super) fn validate_exec_params(params: &ExecParams) -> Result<(), ExecServerError> {
    if params.argv.is_empty() {
        return Err(protocol_error("平台命令参数不能为空"));
    }
    if params.tty {
        return Err(protocol_error("平台命令适配器不支持 TTY"));
    }
    if params.pipe_stdin {
        return Err(protocol_error("平台命令适配器不支持持续标准输入"));
    }
    if params.sandbox.as_ref().is_some_and(|sandbox| {
        sandbox.should_read_from_sandbox()
            || sandbox.should_write_into_sandbox()
            || sandbox.windows_sandbox_is_requested()
    }) {
        return Err(protocol_error("平台命令适配器不支持文件系统沙箱"));
    }
    if params.enforce_managed_network
        || params.managed_network.is_some()
        || params.network_proxy.is_some()
    {
        return Err(protocol_error("平台命令适配器不支持托管网络代理"));
    }
    if params.shell_snapshot.is_some() {
        return Err(protocol_error("平台命令适配器不支持 shell snapshot"));
    }
    if params.arg0.is_some() {
        return Err(protocol_error("平台命令适配器不支持自定义 argv0"));
    }
    Ok(())
}

fn resolve_environment(
    inherited_environment: &HashMap<String, String>,
    required_environment: &HashMap<String, String>,
    policy: Option<&codex_exec_server::ExecEnvPolicy>,
    overrides: &HashMap<String, String>,
    host_runtime_keys: &HashSet<String>,
) -> HashMap<String, String> {
    resolve_external_environment(
        inherited_environment,
        required_environment,
        policy,
        overrides,
        host_runtime_keys,
    )
    .into_iter()
    .collect()
}

#[derive(Default)]
struct PlatformCommandProcessState {
    output: VecDeque<ProcessOutputChunk>,
    next_seq: u64,
    exit_code: Option<i32>,
    closed: bool,
    failure: Option<String>,
}

pub(super) struct PlatformCommandProcess {
    process_id: ProcessId,
    state: Arc<Mutex<PlatformCommandProcessState>>,
    wake_tx: watch::Sender<u64>,
    events: ExecProcessEventLog,
    output_notify: Arc<Notify>,
    control: Option<Arc<dyn PlatformProcessControl>>,
}

impl PlatformCommandProcess {
    pub(super) fn new(process_id: ProcessId) -> Self {
        let (wake_tx, _wake_rx) = watch::channel(0);
        Self {
            process_id,
            state: Arc::new(Mutex::new(PlatformCommandProcessState {
                next_seq: 1,
                ..Default::default()
            })),
            wake_tx,
            events: ExecProcessEventLog::new(EVENT_CAPACITY, EVENT_BYTES),
            output_notify: Arc::new(Notify::new()),
            control: None,
        }
    }

    pub(super) fn with_control(mut self, control: Arc<dyn PlatformProcessControl>) -> Self {
        self.control = Some(control);
        self
    }

    pub(super) async fn fail(&self, message: String) {
        self.finish(255, Some(message)).await;
    }

    pub(super) async fn publish_output(&self, stream: ExecOutputStream, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let mut state = self.state.lock().await;
        let seq = state.next_seq;
        state.next_seq += 1;
        let chunk = ProcessOutputChunk {
            seq,
            stream,
            chunk: ByteChunk(bytes.into()),
        };
        state.output.push_back(chunk.clone());
        let _ = self.wake_tx.send(seq);
        self.events.publish(ExecProcessEvent::Output(chunk));
        self.output_notify.notify_waiters();
    }

    pub(super) async fn finish(&self, exit_code: i32, failure: Option<String>) {
        let mut state = self.state.lock().await;
        if let Some(failure) = failure {
            state.failure = Some(failure.clone());
            self.events.publish(ExecProcessEvent::Failed(failure));
        }
        state.exit_code = Some(exit_code);
        let exit_seq = state.next_seq;
        state.next_seq += 1;
        self.events.publish(ExecProcessEvent::Exited {
            seq: exit_seq,
            exit_code,
            sandbox_denied: Some(false),
        });
        state.closed = true;
        let close_seq = state.next_seq;
        state.next_seq += 1;
        let _ = self.wake_tx.send(close_seq);
        self.events
            .publish(ExecProcessEvent::Closed { seq: close_seq });
        self.output_notify.notify_waiters();
    }
}

impl ExecProcess for PlatformCommandProcess {
    fn process_id(&self) -> &ProcessId {
        &self.process_id
    }

    fn subscribe_wake(&self) -> watch::Receiver<u64> {
        self.wake_tx.subscribe()
    }

    fn subscribe_events(&self) -> ExecProcessEventReceiver {
        self.events.subscribe()
    }

    fn read(
        &self,
        after_seq: Option<u64>,
        max_bytes: Option<usize>,
        wait_ms: Option<u64>,
    ) -> ExecProcessFuture<'_, ReadResponse> {
        Box::pin(async move {
            let after_seq = after_seq.unwrap_or(0);
            let max_bytes = max_bytes.unwrap_or(usize::MAX);
            let deadline =
                tokio::time::Instant::now() + Duration::from_millis(wait_ms.unwrap_or_default());
            loop {
                let response = snapshot_process(&self.state, after_seq, max_bytes).await;
                if !response.chunks.is_empty()
                    || response.closed
                    || tokio::time::Instant::now() >= deadline
                {
                    return Ok(response);
                }
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                let _ = tokio::time::timeout(remaining, self.output_notify.notified()).await;
            }
        })
    }

    fn write(&self, _chunk: Vec<u8>) -> ExecProcessFuture<'_, WriteResponse> {
        Box::pin(async {
            Ok(WriteResponse {
                status: WriteStatus::StdinClosed,
            })
        })
    }

    fn signal(&self, _signal: ProcessSignal) -> ExecProcessFuture<'_, ()> {
        Box::pin(async { Err(protocol_error("平台命令适配器不支持发送信号")) })
    }

    fn terminate(&self) -> ExecProcessFuture<'_, ()> {
        Box::pin(async move {
            let control = self
                .control
                .as_ref()
                .ok_or_else(|| protocol_error("平台命令适配器不支持提前终止"))?;
            if self.state.lock().await.closed {
                return Ok(());
            }
            let control = Arc::clone(control);
            let process_id = self.process_id.to_string();
            tokio::task::spawn_blocking(move || control.terminate(process_id))
                .await
                .map_err(|err| protocol_error(err.to_string()))?
                .map_err(protocol_error)
        })
    }
}

async fn snapshot_process(
    state: &Mutex<PlatformCommandProcessState>,
    after_seq: u64,
    max_bytes: usize,
) -> ReadResponse {
    let state = state.lock().await;
    let mut chunks = Vec::new();
    let mut total_bytes = 0;
    let mut next_seq = state.next_seq;
    for chunk in state.output.iter().filter(|chunk| chunk.seq > after_seq) {
        let chunk_len = chunk.chunk.0.len();
        if !chunks.is_empty() && total_bytes + chunk_len > max_bytes {
            break;
        }
        total_bytes += chunk_len;
        chunks.push(chunk.clone());
        next_seq = chunk.seq + 1;
        if total_bytes >= max_bytes {
            break;
        }
    }
    ReadResponse {
        chunks,
        next_seq,
        exited: state.exit_code.is_some(),
        exit_code: state.exit_code,
        closed: state.closed,
        failure: state.failure.clone(),
        sandbox_denied: false,
    }
}

struct PlatformCommandFileSystem {
    directory: Option<super::platform_directory::PlatformDirectoryReader>,
}

fn unsupported_file_system<T>() -> ExecutorFileSystemFuture<'static, T> {
    Box::pin(async {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "平台命令适配器不提供文件系统接口",
        ))
    })
}

impl ExecutorFileSystem for PlatformCommandFileSystem {
    fn canonicalize<'a>(
        &'a self,
        _path: &'a PathUri,
        _sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, PathUri> {
        unsupported_file_system()
    }

    fn read_file<'a>(
        &'a self,
        _path: &'a PathUri,
        _options: ReadFileOptions,
        _sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, Vec<u8>> {
        unsupported_file_system()
    }

    fn read_file_stream<'a>(
        &'a self,
        _path: &'a PathUri,
        _sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, FileSystemReadStream> {
        unsupported_file_system()
    }

    fn write_file<'a>(
        &'a self,
        _path: &'a PathUri,
        _contents: Vec<u8>,
        _options: WriteFileOptions,
        _sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, ()> {
        unsupported_file_system()
    }

    fn create_directory<'a>(
        &'a self,
        _path: &'a PathUri,
        _options: CreateDirectoryOptions,
        _sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, ()> {
        unsupported_file_system()
    }

    fn get_metadata<'a>(
        &'a self,
        _path: &'a PathUri,
        _options: GetMetadataOptions,
        _sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, FileMetadata> {
        unsupported_file_system()
    }

    fn read_directory<'a>(
        &'a self,
        path: &'a PathUri,
        sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, Vec<ReadDirectoryEntry>> {
        let Some(directory) = &self.directory else {
            return unsupported_file_system();
        };
        Box::pin(async move {
            if sandbox.is_some_and(FileSystemSandboxContext::should_read_from_sandbox) {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "平台目录读取不支持文件系统沙箱",
                ));
            }
            directory.read(path).await
        })
    }

    fn walk<'a>(
        &'a self,
        _path: &'a PathUri,
        _options: WalkOptions,
        _sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, WalkOutcome> {
        unsupported_file_system()
    }

    fn remove<'a>(
        &'a self,
        _path: &'a PathUri,
        _options: RemoveOptions,
        _sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, ()> {
        unsupported_file_system()
    }

    fn copy<'a>(
        &'a self,
        _source_path: &'a PathUri,
        _destination_path: &'a PathUri,
        _options: CopyOptions,
        _sandbox: Option<&'a FileSystemSandboxContext>,
    ) -> ExecutorFileSystemFuture<'a, ()> {
        unsupported_file_system()
    }
}

struct UnsupportedPlatformCommandHttpClient;

impl HttpClient for UnsupportedPlatformCommandHttpClient {
    fn http_request(
        &self,
        _params: HttpRequestParams,
    ) -> BoxFuture<'_, Result<HttpRequestResponse, ExecServerError>> {
        Box::pin(async { Err(protocol_error("平台命令适配器不提供 HTTP 客户端")) })
    }

    fn http_request_stream(
        &self,
        _params: HttpRequestParams,
    ) -> BoxFuture<'_, Result<(HttpRequestResponse, HttpResponseBodyStream), ExecServerError>> {
        Box::pin(async { Err(protocol_error("平台命令适配器不提供 HTTP 流")) })
    }
}

fn protocol_error(message: impl Into<String>) -> ExecServerError {
    ExecServerError::Protocol(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_exec_server::ExecMetadata;
    use codex_protocol::ThreadId;
    use codex_protocol::config_types::ShellEnvironmentPolicyInherit;

    #[test]
    fn rejects_interactive_processes() {
        let params = ExecParams {
            process_id: ProcessId::new("test"),
            metadata: None,
            argv: vec!["echo".to_string()],
            cwd: path_uri("/tmp").expect("path"),
            env_policy: None,
            shell_snapshot: None,
            env: HashMap::new(),
            tty: true,
            pipe_stdin: false,
            arg0: None,
            sandbox: None,
            enforce_managed_network: false,
            managed_network: None,
            network_proxy: None,
        };
        assert_eq!(
            validate_exec_params(&params)
                .expect_err("tty must fail")
                .to_string(),
            "exec-server protocol error: 平台命令适配器不支持 TTY"
        );
    }

    #[test]
    fn applies_environment_policy_before_platform_callback() {
        let platform = HashMap::from([
            ("PATH".to_string(), "/platform/bin".to_string()),
            ("SECRET".to_string(), "hidden".to_string()),
        ]);
        let policy = codex_exec_server::ExecEnvPolicy {
            inherit: ShellEnvironmentPolicyInherit::All,
            ignore_default_excludes: false,
            exclude: Vec::new(),
            r#set: HashMap::from([("VISIBLE".to_string(), "yes".to_string())]),
            include_only: Vec::new(),
        };
        let resolved = resolve_environment(
            &platform,
            &HashMap::new(),
            Some(&policy),
            &HashMap::new(),
            &HashSet::new(),
        );
        assert_eq!(
            resolved.get("PATH").map(String::as_str),
            Some("/platform/bin")
        );
        assert_eq!(resolved.get("VISIBLE").map(String::as_str), Some("yes"));
        assert!(!resolved.contains_key("SECRET"));
    }

    #[test]
    fn forwards_explicit_thread_id_to_platform_callback() {
        let thread_id =
            ThreadId::from_string("019fdaf6-9fae-7580-9968-a0b7786578bd").expect("thread id");
        let params = ExecParams {
            process_id: ProcessId::new("test"),
            metadata: Some(ExecMetadata {
                thread_id: Some(thread_id),
                tool_call_id: None,
            }),
            argv: vec!["echo".to_string()],
            cwd: path_uri("/tmp").expect("path"),
            env_policy: None,
            shell_snapshot: None,
            env: HashMap::new(),
            tty: false,
            pipe_stdin: false,
            arg0: None,
            sandbox: None,
            enforce_managed_network: false,
            managed_network: None,
            network_proxy: None,
        };

        assert_eq!(
            platform_command_thread_id(&params).as_deref(),
            Some("019fdaf6-9fae-7580-9968-a0b7786578bd")
        );
    }
}
