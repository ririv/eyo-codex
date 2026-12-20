#![cfg(feature = "desktop")]

use axum::Router;
use axum::extract::Query;
use axum::extract::State;
use axum::extract::ws::Message;
use axum::extract::ws::WebSocket;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::get;
use futures_util::SinkExt;
use futures_util::StreamExt;
use log::info;
use log::warn;
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::app::global_state::GLOBAL_DESKTOP_STATE;
use crate::app::global_state::GlobalDesktopState;
use crate::app::global_state::with_global_state;
use crate::transport::error::RpcBridgeError;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::JsonRpcEventListener;
use crate::transport::jsonrpc_v2::JsonRpcState;
use codex_app_server_protocol::JSONRPCError;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::JSONRPCMessage;
use codex_app_server_protocol::RequestId;

#[derive(Debug)]
pub struct UiWsServerHandle {
    shutdown: oneshot::Sender<()>,
    join_handle: JoinHandle<()>,
}

#[derive(Debug, thiserror::Error)]
pub enum UiWsServerError {
    #[error("UI WS server already running")]
    AlreadyRunning,
    #[error("UI WS server not running")]
    NotRunning,
    #[error("Failed to bind UI WS server: {0}")]
    BindFailed(#[from] std::io::Error),
    #[error("Global state not initialized")]
    NotInitialized,
}

#[derive(Clone)]
struct WsServerState {
    jsonrpc_state: std::sync::Arc<JsonRpcState>,
    auth_token: Option<String>,
    allowed_origins: Vec<String>,
}

#[derive(Deserialize)]
struct WsQuery {
    token: Option<String>,
}

pub fn start_ui_ws_server(bind_addr: String) -> Result<String, UiWsServerError> {
    let (jsonrpc_state, rt_handle) =
        with_global_state(|state| (state.jsonrpc_state.clone(), state.rt.handle().clone()))
            .map_err(|_| UiWsServerError::NotInitialized)?;
    let auth_token = load_auth_token();
    let allowed_origins = load_allowed_origins();
    info!(
        "ui_ws_server: bind_addr={bind_addr} token_set={} allowed_origins={:?}",
        auth_token.is_some(),
        allowed_origins
    );

    let std_listener = std::net::TcpListener::bind(bind_addr)?;
    std_listener
        .set_nonblocking(true)
        .map_err(UiWsServerError::BindFailed)?;
    let addr = std_listener
        .local_addr()
        .map_err(UiWsServerError::BindFailed)?;

    let listener = {
        let _guard = rt_handle.enter();
        tokio::net::TcpListener::from_std(std_listener).map_err(UiWsServerError::BindFailed)?
    };

    with_desktop_state_mut(|state| {
        if state.ui_ws_server.is_some() {
            return Err(UiWsServerError::AlreadyRunning);
        }

        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let server_state = WsServerState {
            jsonrpc_state,
            auth_token,
            allowed_origins,
        };
        let app = Router::new()
            .route("/ui/ws", get(ws_handler))
            .with_state(server_state);

        let join_handle = rt_handle.spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        state.ui_ws_server = Some(UiWsServerHandle {
            shutdown: shutdown_tx,
            join_handle,
        });

        Ok(())
    })?;

    Ok(addr.to_string())
}

pub fn stop_ui_ws_server() -> Result<(), UiWsServerError> {
    let rt_handle = with_global_state(|state| state.rt.handle().clone())
        .map_err(|_| UiWsServerError::NotInitialized)?;
    with_desktop_state_mut(|state| {
        let Some(handle) = state.ui_ws_server.take() else {
            return Err(UiWsServerError::NotRunning);
        };
        let _ = handle.shutdown.send(());
        rt_handle.spawn(async move {
            let _ = handle.join_handle.await;
        });
        Ok(())
    })
}

fn with_desktop_state_mut<T>(
    f: impl FnOnce(&mut GlobalDesktopState) -> Result<T, UiWsServerError>,
) -> Result<T, UiWsServerError> {
    let mut guard = GLOBAL_DESKTOP_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.is_none() {
        *guard = Some(GlobalDesktopState { ui_ws_server: None });
    }
    let Some(state) = guard.as_mut() else {
        return Err(UiWsServerError::NotInitialized);
    };
    f(state)
}

async fn ws_handler(
    State(state): State<WsServerState>,
    ws: WebSocketUpgrade,
    Query(query): Query<WsQuery>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(
        &headers,
        state.auth_token.as_deref(),
        query.token.as_deref(),
    ) {
        warn!("ui_ws_server: unauthorized websocket request");
        return (axum::http::StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    if !is_origin_allowed(&headers, &state.allowed_origins) {
        warn!("ui_ws_server: forbidden websocket origin");
        return (axum::http::StatusCode::FORBIDDEN, "forbidden").into_response();
    }
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: WsServerState) {
    info!("ui_ws_server: websocket connected");
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let tx_out = tx.clone();
    let listener_id = state
        .jsonrpc_state
        .hub()
        .add_listener_with_id(std::sync::Arc::new(WsJsonRpcEventListener { tx }));
    let (mut sender, mut receiver) = socket.split();
    let connection = match state.jsonrpc_state.upstream.connect(listener_id).await {
        Ok(connection) => connection,
        Err(error) => {
            let error = RpcBridgeError::Internal(error);
            let _ = sender.send(Message::Text(build_error(&error).into())).await;
            state.jsonrpc_state.hub().remove_listener(listener_id);
            return;
        }
    };

    let send_task = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if sender.send(Message::Text(msg.into())).await.is_err() {
                break;
            }
        }
    });

    let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(
        codex_app_server_transport::CHANNEL_CAPACITY,
    ));
    let mut requests = tokio::task::JoinSet::new();
    loop {
        let message = tokio::select! {
            _ = connection.cancelled() => None,
            message = receiver.next() => message,
        };
        let Some(Ok(message)) = message else { break };
        while requests.try_join_next().is_some() {}
        match message {
            Message::Text(text) => {
                let payload = text.to_string();
                if matches!(
                    serde_json::from_str::<JSONRPCMessage>(&payload),
                    Ok(JSONRPCMessage::Request(_))
                ) {
                    let Ok(permit) = slots.clone().try_acquire_owned() else {
                        let request =
                            serde_json::from_str::<JSONRPCMessage>(&payload).expect("请求已解析");
                        if let JSONRPCMessage::Request(request) = request {
                            let error = crate::transport::jsonrpc_v2::jsonrpc_error(
                                request.id,
                                JSONRPCErrorError {
                                    code: -32001,
                                    message: "请求队列已满".into(),
                                    data: None,
                                },
                            );
                            let _ =
                                tx_out.send(serde_json::to_string(&error).expect("错误可序列化"));
                        }
                        continue;
                    };
                    let tx_out = tx_out.clone();
                    requests.spawn(async move {
                        let _permit = permit;
                        if let Err(error) =
                            handle_ws_jsonrpc_message(payload, &tx_out, listener_id).await
                        {
                            let _ = tx_out.send(build_error(&error));
                        }
                    });
                } else if let Err(error) =
                    handle_ws_jsonrpc_message(payload, &tx_out, listener_id).await
                {
                    let _ = tx_out.send(build_error(&error));
                }
            }
            Message::Binary(_) => {
                let _ = tx_out.send(build_error_payload(
                    WS_INVALID_REQUEST_ERROR_CODE,
                    "binary payload not supported",
                ));
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    requests.abort_all();
    state.jsonrpc_state.hub().remove_listener(listener_id);
    state.jsonrpc_state.upstream.disconnect(listener_id).await;
    let instance_ids = state
        .jsonrpc_state
        .application_plugin_tools
        .remove_connection(listener_id);
    if let Some(host) = state.jsonrpc_state.existing_plugin_host() {
        for instance_id in instance_ids {
            if let Err(error) = host.deactivate(instance_id.clone()).await {
                warn!(
                    "动态 Host 插件 {} 在连接断开时清理失败：{error}",
                    instance_id.plugin_id
                );
            }
        }
    }
    send_task.abort();
}

async fn handle_ws_jsonrpc_message(
    payload: String,
    tx_out: &mpsc::UnboundedSender<String>,
    connection_id: u64,
) -> Result<(), RpcBridgeError> {
    let ctx = with_global_state(JsonRpcContext::new).map_err(RpcBridgeError::from)?;
    if let Some(payload) = crate::transport::jsonrpc_v2::handle_jsonrpc_to_payload_for_connection(
        &ctx,
        payload.as_str(),
        connection_id,
    )
    .await?
    {
        let _ = tx_out.send(payload);
    }
    Ok(())
}

const WS_NOT_INITIALIZED_ERROR_CODE: i64 = -32001;
const WS_INVALID_REQUEST_ERROR_CODE: i64 = -32600;
const WS_INTERNAL_ERROR_CODE: i64 = -32603;

fn build_error(err: &RpcBridgeError) -> String {
    match err {
        RpcBridgeError::NotInitialized => {
            build_error_payload(WS_NOT_INITIALIZED_ERROR_CODE, "not initialized")
        }
        RpcBridgeError::Internal(message) => {
            warn!("ui_ws_server: rpc bridge internal error: {message}");
            build_error_payload(WS_INTERNAL_ERROR_CODE, "internal error")
        }
    }
}

fn build_error_payload(code: i64, message: &str) -> String {
    let payload = JSONRPCMessage::Error(JSONRPCError {
        error: JSONRPCErrorError {
            code,
            message: message.to_string(),
            data: None,
        },
        id: RequestId::Integer(0),
    });
    match serde_json::to_string(&payload) {
        Ok(value) => value,
        Err(_) => serde_json::json!({
            "jsonrpc": "2.0",
            "id": 0,
            "error": {
                "code": code,
                "message": "internal error",
            },
        })
        .to_string(),
    }
}

fn load_auth_token() -> Option<String> {
    std::env::var("CODEX_UI_WS_TOKEN")
        .ok()
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
}

fn load_allowed_origins() -> Vec<String> {
    std::env::var("CODEX_UI_WS_ALLOWED_ORIGINS")
        .ok()
        .map(|value| {
            value
                .split(',')
                .map(|item| item.trim().to_string())
                .filter(|item| !item.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

fn is_authorized(headers: &HeaderMap, expected: Option<&str>, query_token: Option<&str>) -> bool {
    let Some(expected) = expected else {
        return true;
    };

    if let Some(query_token) = query_token {
        return query_token == expected;
    }

    let Some(value) = headers.get("x-codex-token") else {
        return false;
    };
    match value.to_str() {
        Ok(actual) => actual == expected,
        Err(_) => false,
    }
}

fn is_origin_allowed(headers: &HeaderMap, allowed: &[String]) -> bool {
    if !is_loopback_host(headers) {
        return false;
    }

    let origin = headers.get("origin").and_then(|value| value.to_str().ok());
    let Some(origin) = origin else {
        return true;
    };

    if !allowed.is_empty() {
        return allowed.iter().any(|item| item == origin);
    }

    // Default local-only allowlist.
    matches!(origin, "file://" | "null")
        || origin.starts_with("http://localhost")
        || origin.starts_with("http://127.0.0.1")
        || origin.starts_with("http://[::1]")
        || origin.starts_with("https://localhost")
        || origin.starts_with("https://127.0.0.1")
        || origin.starts_with("https://[::1]")
}

fn is_loopback_host(headers: &HeaderMap) -> bool {
    let host = headers.get("host").and_then(|value| value.to_str().ok());
    let Some(host) = host else {
        return false;
    };

    let host = host.trim();
    let host = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        host.split(':').next().unwrap_or(host)
    };

    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

struct WsJsonRpcEventListener {
    tx: mpsc::UnboundedSender<String>,
}

impl JsonRpcEventListener for WsJsonRpcEventListener {
    fn on_event(&self, message: String) {
        let _ = self.tx.send(message);
    }
}
