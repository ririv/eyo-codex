use infinity_runtime_provider_protocol::CommandExecParams;
use infinity_runtime_provider_protocol::CommandExecResult;
use infinity_runtime_provider_protocol::DisplayCloseParams;
use infinity_runtime_provider_protocol::DisplayLaunchParams;
use infinity_runtime_provider_protocol::DisplayLaunchResult;
use infinity_runtime_provider_protocol::DisplayOpenParams;
use infinity_runtime_provider_protocol::DisplayOpenResult;
use infinity_runtime_provider_protocol::DisplayTarget;
use infinity_runtime_provider_protocol::JsonRpcRequest;
use infinity_runtime_provider_protocol::JsonRpcResponse;
use infinity_runtime_provider_protocol::PROTOCOL_VERSION;
use infinity_runtime_provider_protocol::ProviderCapability;
use infinity_runtime_provider_protocol::ProviderDescription;
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;
use tokio::sync::Mutex;
use uuid::Uuid;

const INVALID_PARAMS: i64 = -32602;
const METHOD_NOT_FOUND: i64 = -32601;
const INTERNAL_ERROR: i64 = -32603;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let state = Arc::new(Mutex::new(ProviderState::default()));
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    let mut output = tokio::io::stdout();
    while let Some(line) = input.next_line().await? {
        let response = match serde_json::from_str::<JsonRpcRequest>(&line) {
            Ok(request) => dispatch(request, state.clone()).await,
            Err(error) => JsonRpcResponse::failure(0, INVALID_PARAMS, error.to_string()),
        };
        output
            .write_all(serde_json::to_string(&response)?.as_bytes())
            .await?;
        output.write_all(b"\n").await?;
        output.flush().await?;
    }
    Ok(())
}

#[derive(Default)]
struct ProviderState {
    displays: HashMap<String, DisplaySession>,
    processes: HashMap<String, DisplayProcess>,
}

struct DisplaySession {
    remote_socket: String,
}

struct DisplayProcess {
    session_id: String,
    child: tokio::process::Child,
}

async fn dispatch(request: JsonRpcRequest, state: Arc<Mutex<ProviderState>>) -> JsonRpcResponse {
    let id = request.id;
    match request.method.as_str() {
        "provider.describe" => success(
            id,
            &ProviderDescription {
                protocol_version: PROTOCOL_VERSION,
                provider: "infinity-linux".to_string(),
                provider_version: env!("CARGO_PKG_VERSION").to_string(),
                architecture: provider_architecture().to_string(),
                capabilities: vec![
                    ProviderCapability::Describe,
                    ProviderCapability::CommandExec,
                    ProviderCapability::DisplayOpen,
                    ProviderCapability::DisplayLaunch,
                    ProviderCapability::DisplayClose,
                ],
            },
        ),
        "command.exec" => match serde_json::from_value::<CommandExecParams>(request.params) {
            Ok(params) => match execute(params).await {
                Ok(result) => success(id, &result),
                Err(error) => JsonRpcResponse::failure(id, INTERNAL_ERROR, error),
            },
            Err(error) => JsonRpcResponse::failure(id, INVALID_PARAMS, error.to_string()),
        },
        "display.open" => match serde_json::from_value::<DisplayOpenParams>(request.params) {
            Ok(params) => match display_open(params, state).await {
                Ok(result) => success(id, &result),
                Err(error) => JsonRpcResponse::failure(id, INTERNAL_ERROR, error),
            },
            Err(error) => JsonRpcResponse::failure(id, INVALID_PARAMS, error.to_string()),
        },
        "display.launch" => match serde_json::from_value::<DisplayLaunchParams>(request.params) {
            Ok(params) => match display_launch(params, state).await {
                Ok(result) => success(id, &result),
                Err(error) => JsonRpcResponse::failure(id, INTERNAL_ERROR, error),
            },
            Err(error) => JsonRpcResponse::failure(id, INVALID_PARAMS, error.to_string()),
        },
        "display.close" => match serde_json::from_value::<DisplayCloseParams>(request.params) {
            Ok(params) => match display_close(params, state).await {
                Ok(()) => success(id, &serde_json::json!({})),
                Err(error) => JsonRpcResponse::failure(id, INTERNAL_ERROR, error),
            },
            Err(error) => JsonRpcResponse::failure(id, INVALID_PARAMS, error.to_string()),
        },
        _ => JsonRpcResponse::failure(id, METHOD_NOT_FOUND, "当前 Provider 不支持该方法"),
    }
}

async fn display_open(
    params: DisplayOpenParams,
    state: Arc<Mutex<ProviderState>>,
) -> Result<DisplayOpenResult, String> {
    if params.owner_id.trim().is_empty() {
        return Err("ownerId 不能为空".to_string());
    }
    let session_id = Uuid::new_v4().to_string();
    let remote_socket = format!("/tmp/infinity-runtime-provider-wayland-{session_id}.sock");
    state.lock().await.displays.insert(
        session_id.clone(),
        DisplaySession {
            remote_socket: remote_socket.clone(),
        },
    );
    Ok(DisplayOpenResult {
        session_id,
        remote_socket,
    })
}

async fn display_launch(
    params: DisplayLaunchParams,
    state: Arc<Mutex<ProviderState>>,
) -> Result<DisplayLaunchResult, String> {
    let remote_socket = state
        .lock()
        .await
        .displays
        .get(&params.session_id)
        .map(|session| session.remote_socket.clone())
        .ok_or_else(|| "display session 不存在".to_string())?;
    if params.program.trim().is_empty() {
        return Err("program 不能为空".to_string());
    }
    for name in params.environment.keys() {
        if RESERVED_ENVIRONMENT.contains(&name.as_str()) {
            return Err(format!("不能覆盖 Provider 保留环境变量：{name}"));
        }
    }
    let mut command = tokio::process::Command::new("waypipe");
    command
        .arg("--socket")
        .arg(remote_socket)
        .arg("server")
        .arg("--")
        .arg(params.program)
        .args(params.arguments)
        .envs(params.environment)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(working_directory) = params.working_directory {
        command.current_dir(working_directory);
    }
    let child = command
        .spawn()
        .map_err(|error| format!("无法启动 waypipe：{error}"))?;
    let process_id = Uuid::new_v4().to_string();
    state.lock().await.processes.insert(
        process_id.clone(),
        DisplayProcess {
            session_id: params.session_id,
            child,
        },
    );
    Ok(DisplayLaunchResult { process_id })
}

async fn display_close(
    params: DisplayCloseParams,
    state: Arc<Mutex<ProviderState>>,
) -> Result<(), String> {
    let mut guard = state.lock().await;
    if guard.displays.remove(&params.session_id).is_none() {
        return Err("display session 不存在".to_string());
    }
    let process_ids = guard
        .processes
        .iter()
        .filter(|(_, process)| process.session_id == params.session_id)
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    for process_id in process_ids {
        if let Some(mut process) = guard.processes.remove(&process_id) {
            let _ = process.child.kill().await;
        }
    }
    Ok(())
}

async fn execute(params: CommandExecParams) -> Result<CommandExecResult, String> {
    if params.program.trim().is_empty() {
        return Err("program 不能为空".to_string());
    }
    if !matches!(params.display, DisplayTarget::None) {
        return Err("command.exec 不接受图形会话，请使用 display.launch".to_string());
    }
    for name in params.environment.keys() {
        if RESERVED_ENVIRONMENT.contains(&name.as_str()) {
            return Err(format!("不能覆盖 Provider 保留环境变量：{name}"));
        }
    }
    let mut command = tokio::process::Command::new(params.program);
    command
        .args(params.arguments)
        .envs(params.environment)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(working_directory) = params.working_directory {
        command.current_dir(working_directory);
    }
    let result = command
        .output()
        .await
        .map_err(|error| format!("无法启动程序：{error}"))?;
    Ok(CommandExecResult {
        exit_code: result.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&result.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&result.stderr).into_owned(),
    })
}

fn success<T: serde::Serialize>(id: u64, value: &T) -> JsonRpcResponse {
    JsonRpcResponse::success(id, value).unwrap_or_else(|error| {
        JsonRpcResponse::failure(id, INTERNAL_ERROR, format!("无法编码响应：{error}"))
    })
}

const fn provider_architecture() -> &'static str {
    #[cfg(target_arch = "aarch64")]
    {
        "aarch64"
    }
    #[cfg(target_arch = "x86_64")]
    {
        "x86_64"
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        "unsupported"
    }
}

const RESERVED_ENVIRONMENT: &[&str] = &[
    "HOME",
    "TMPDIR",
    "XDG_RUNTIME_DIR",
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "INFINITY_WAYLAND_CONTROL_SOCKET",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn executes_argv_without_a_shell() {
        let response = dispatch(
            JsonRpcRequest::new(
                1,
                "command.exec",
                &CommandExecParams {
                    program: "/usr/bin/printf".to_string(),
                    arguments: vec!["%s".to_string(), "hello world".to_string()],
                    working_directory: None,
                    environment: Default::default(),
                    display: DisplayTarget::None,
                },
            )
            .expect("request"),
            Arc::new(Mutex::new(ProviderState::default())),
        )
        .await;
        let result: CommandExecResult =
            serde_json::from_value(response.into_result().expect("result"))
                .expect("command result");
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.stdout, "hello world");
    }

    #[tokio::test]
    async fn rejects_provider_owned_environment_keys() {
        let response = dispatch(
            JsonRpcRequest::new(
                2,
                "command.exec",
                &CommandExecParams {
                    program: "/usr/bin/true".to_string(),
                    arguments: vec![],
                    working_directory: None,
                    environment: [("WAYLAND_DISPLAY".to_string(), "bad".to_string())]
                        .into_iter()
                        .collect(),
                    display: DisplayTarget::None,
                },
            )
            .expect("request"),
            Arc::new(Mutex::new(ProviderState::default())),
        )
        .await;
        assert!(response.into_result().is_err());
    }

    #[tokio::test]
    async fn opens_display_session_without_hard_coding_display_name() {
        let response = dispatch(
            JsonRpcRequest::new(
                3,
                "display.open",
                &DisplayOpenParams {
                    owner_id: "thread-1".to_string(),
                },
            )
            .expect("request"),
            Arc::new(Mutex::new(ProviderState::default())),
        )
        .await;
        let result: DisplayOpenResult =
            serde_json::from_value(response.into_result().expect("result")).expect("display");
        assert!(!result.session_id.is_empty());
        assert!(
            result
                .remote_socket
                .starts_with("/tmp/infinity-runtime-provider-wayland-")
        );
    }
}
