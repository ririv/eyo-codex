//! 将 UniFFI/WebSocket 接成上游传输连接，不重写标准协议语义。

use super::timeline_presentation;
use super::{INTERNAL_ERROR_CODE, JsonRpcState, UNIFFI_CONNECTION_ID, jsonrpc_error};
use codex_app_server::host_hooks::{AppServerControl, ThreadReloadMcpPolicy};
use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, JSONRPCRequest, RequestId};
use codex_app_server_transport::{
    CHANNEL_CAPACITY, ConnectionId, ConnectionOrigin, OutgoingMessage, TransportEvent,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

type Pending = HashMap<(u64, RequestId), (JSONRPCRequest, oneshot::Sender<JSONRPCMessage>)>;

pub(crate) struct UpstreamTransport {
    tx: mpsc::Sender<TransportEvent>,
    epoch: String,
    connections: tokio::sync::Mutex<HashMap<u64, Arc<CancellationToken>>>,
    attachment_gate: tokio::sync::Mutex<()>,
    pending: Mutex<Pending>,
    pub(crate) control: OnceLock<AppServerControl>,
    state: OnceLock<Weak<JsonRpcState>>,
}

impl UpstreamTransport {
    pub(crate) fn new(tx: mpsc::Sender<TransportEvent>) -> Self {
        Self {
            tx,
            epoch: uuid::Uuid::new_v4().to_string(),
            connections: tokio::sync::Mutex::new(HashMap::new()),
            attachment_gate: tokio::sync::Mutex::new(()),
            pending: Mutex::new(HashMap::new()),
            control: OnceLock::new(),
            state: OnceLock::new(),
        }
    }
    pub(crate) fn bind(&self, state: &Arc<JsonRpcState>) {
        self.state
            .set(Arc::downgrade(state))
            .expect("上游传输只绑定一次");
    }

    pub(crate) async fn connect(&self, connection: u64) -> Result<Arc<CancellationToken>, String> {
        let mut connections = self.connections.lock().await;
        if let Some(lease) = connections.get(&connection) {
            return Ok(Arc::clone(lease));
        }
        let (writer, mut rx) =
            mpsc::channel::<codex_app_server_transport::QueuedOutgoingMessage>(CHANNEL_CAPACITY);
        let cancellation = Arc::new(CancellationToken::new());
        self.tx
            .send(TransportEvent::ConnectionOpened {
                connection_id: ConnectionId(connection),
                origin: ConnectionOrigin::InProcess,
                auth: None,
                writer,
                // 与上游 TUI 的内嵌传输一致：队列满时等待，不因流式输出突发而断开。
                // 远端 WebSocket 仍可以被隔离，避免慢客户端阻塞其它连接。
                disconnect_sender: (connection != UNIFFI_CONNECTION_ID)
                    .then(|| cancellation.as_ref().clone()),
            })
            .await
            .map_err(|_| "上游 app-server 已关闭".to_owned())?;
        connections.insert(connection, cancellation.clone());
        let lease = Arc::clone(&cancellation);
        let state = self.state.get().expect("传输已绑定").clone();
        tokio::spawn(async move {
            loop {
                let queued = tokio::select! {
                    _ = cancellation.cancelled() => break,
                    queued = rx.recv() => match queued { Some(queued) => queued, None => break },
                };
                let Some(state) = state.upgrade() else { break };
                // 保留上游通知信封（包括 emittedAtMs），不重新拼装协议载荷。
                let mut payload = match serde_json::to_value(&queued.message) {
                    Ok(payload) => payload,
                    Err(error) => match &queued.message {
                        OutgoingMessage::Response(response) => {
                            serde_json::to_value(transport_error(
                                response.id.clone(),
                                &format!("上游响应序列化失败：{error}"),
                            ))
                            .expect("错误可序列化")
                        }
                        _ => {
                            log::error!("上游消息序列化失败：{error}");
                            break;
                        }
                    },
                };
                state.upstream.externalize(&mut payload);
                let mut message: JSONRPCMessage =
                    serde_json::from_value(payload.clone()).expect("上游消息符合 JSON-RPC");
                state.observe(connection, &message);
                let response_id = match &message {
                    JSONRPCMessage::Response(response) => Some(&response.id),
                    JSONRPCMessage::Error(error) => Some(&error.id),
                    _ => None,
                };
                let reply = response_id.and_then(|id| {
                    state
                        .upstream
                        .pending
                        .lock()
                        .unwrap()
                        .remove(&(connection, id.clone()))
                });
                if let Some((request, reply)) = reply {
                    state.observe_response(connection, &request, &message);
                    if let JSONRPCMessage::Response(response) = &mut message {
                        timeline_presentation::project_response(
                            &request.method,
                            &mut response.result,
                        );
                    }
                    let _ = reply.send(message);
                } else {
                    timeline_presentation::project_event(&mut payload);
                    state.hub().emit_payload_for_connection(
                        serde_json::to_string(&payload).expect("JSON 可序列化"),
                        connection,
                    );
                }
                if let Some(written) = queued.write_complete_tx {
                    let _ = written.send(());
                }
            }
            if let Some(state) = state.upgrade() {
                let closed = state
                    .upstream
                    .disconnect_current(connection, &cancellation)
                    .await;
                if closed && connection == UNIFFI_CONNECTION_ID {
                    log::warn!("UniFFI 的 app-server 事件流已关闭");
                    // WebView 的 MessagePort 可以仍然在线；必须明确通知后端会话已断开。
                    state.hub().emit_payload_for_connection(
                        serde_json::json!({
                            "jsonrpc": "2.0",
                            "method": "host/appServerDisconnected"
                        })
                        .to_string(),
                        connection,
                    );
                }
            }
        });
        Ok(lease)
    }

    pub(crate) async fn send(
        &self,
        connection: u64,
        mut message: JSONRPCMessage,
    ) -> Result<(), String> {
        match &mut message {
            JSONRPCMessage::Response(response) => response.id = self.internal_id(&response.id)?,
            JSONRPCMessage::Error(error) => error.id = self.internal_id(&error.id)?,
            _ => {}
        }
        self.connect(connection).await?;
        self.tx
            .send(TransportEvent::IncomingMessage {
                connection_id: ConnectionId(connection),
                message,
            })
            .await
            .map_err(|_| "上游 app-server 已关闭".to_owned())
    }

    pub(crate) async fn request(&self, connection: u64, request: JSONRPCRequest) -> JSONRPCMessage {
        let id = request.id.clone();
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap();
            if pending.contains_key(&(connection, id.clone())) {
                return transport_error(id, "请求 ID 已在处理中");
            }
            pending.insert((connection, id.clone()), (request.clone(), tx));
        }
        if let Err(error) = self
            .send(connection, JSONRPCMessage::Request(request))
            .await
        {
            self.pending
                .lock()
                .unwrap()
                .remove(&(connection, id.clone()));
            return transport_error(id, &error);
        }
        rx.await
            .unwrap_or_else(|_| transport_error(id, "上游连接已关闭"))
    }

    fn external_id(&self, id: &RequestId) -> RequestId {
        RequestId::String(format!(
            "{}:{}",
            self.epoch,
            serde_json::to_string(id).expect("请求 ID 可序列化")
        ))
    }

    pub(crate) async fn attach(
        &self,
        connection: u64,
        id: RequestId,
        params: codex_app_server_protocol::InitializeParams,
    ) -> JSONRPCMessage {
        let _gate = self.attachment_gate.lock().await;
        let params = serde_json::to_value(params).expect("初始化参数可序列化");
        if let Some(attachment) = self
            .state
            .get()
            .and_then(Weak::upgrade)
            .and_then(|state| state.attachment(connection))
        {
            if attachment.params != params {
                return jsonrpc_error(
                    id,
                    JSONRPCErrorError {
                        code: super::INVALID_PARAMS_ERROR_CODE,
                        message: "连接能力已改变，请建立新的连接".into(),
                        data: None,
                    },
                );
            }
            return JSONRPCMessage::Response(codex_app_server_protocol::JSONRPCResponse {
                id,
                result: attachment.result,
            });
        }
        self.request(
            connection,
            JSONRPCRequest {
                id,
                method: "initialize".into(),
                params: Some(params),
                trace: None,
            },
        )
        .await
    }

    pub(crate) async fn reload_for_host(
        &self,
        connection: u64,
        params: codex_app_server_protocol::ThreadResumeParams,
        mcp: ThreadReloadMcpPolicy,
    ) -> JSONRPCMessage {
        let id = RequestId::String(format!("host-thread-reload/{}", uuid::Uuid::now_v7()));
        let request = JSONRPCRequest {
            id: id.clone(),
            method: "thread/resume".into(),
            trace: None,
            params: Some(serde_json::to_value(&params).expect("恢复参数可序列化")),
        };
        if !self
            .state
            .get()
            .and_then(Weak::upgrade)
            .is_some_and(|state| state.initialized(connection))
        {
            return transport_error(id, "连接尚未初始化");
        }
        let Some(control) = self.control.get() else {
            return transport_error(id, "上游 app-server 未就绪");
        };
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap();
            if pending.contains_key(&(connection, id.clone())) {
                return transport_error(id, "请求 ID 已在处理中");
            }
            pending.insert((connection, id.clone()), (request, tx));
        }
        if let Err(error) = control
            .reload_thread(connection, id.clone(), params, mcp)
            .await
        {
            self.pending
                .lock()
                .unwrap()
                .remove(&(connection, id.clone()));
            return jsonrpc_error(id, error);
        }
        rx.await
            .unwrap_or_else(|_| transport_error(id, "上游连接已关闭"))
    }

    fn internal_id(&self, id: &RequestId) -> Result<RequestId, String> {
        let RequestId::String(id) = id else {
            return Err("服务端请求不属于当前宿主".into());
        };
        let encoded = id
            .strip_prefix(&format!("{}:", self.epoch))
            .ok_or("服务端请求已失效")?;
        serde_json::from_str(encoded).map_err(|error| format!("无效的服务端请求 ID：{error}"))
    }

    fn externalize(&self, payload: &mut serde_json::Value) {
        let id_path = if payload.get("method").is_some() && payload.get("id").is_some() {
            "/id"
        } else if payload.get("method").and_then(|m| m.as_str()) == Some("serverRequest/resolved") {
            "/params/requestId"
        } else {
            return;
        };
        if let Some(id) = payload.pointer_mut(id_path) {
            let original = serde_json::from_value(id.clone()).expect("上游请求 ID 有效");
            *id = serde_json::to_value(self.external_id(&original)).expect("请求 ID 可序列化");
        }
    }

    #[cfg(any(feature = "desktop", test))]
    pub(crate) async fn disconnect(&self, connection: u64) {
        let current = self.connections.lock().await.get(&connection).cloned();
        if let Some(current) = current {
            self.disconnect_current(connection, &current).await;
        }
    }

    async fn disconnect_current(&self, connection: u64, expected: &Arc<CancellationToken>) -> bool {
        let mut connections = self.connections.lock().await;
        if !connections
            .get(&connection)
            .is_some_and(|current| Arc::ptr_eq(current, expected))
        {
            return false;
        }
        connections.remove(&connection);
        expected.cancel();
        self.pending
            .lock()
            .unwrap()
            .retain(|(owner, _), _| *owner != connection);
        if let Some(state) = self.state.get().and_then(Weak::upgrade) {
            state.remove_connection(connection);
        }
        let _ = self
            .tx
            .send(TransportEvent::ConnectionClosed {
                connection_id: ConnectionId(connection),
            })
            .await;
        true
    }
}

fn transport_error(id: RequestId, message: &str) -> JSONRPCMessage {
    jsonrpc_error(
        id,
        JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: message.to_owned(),
            data: None,
        },
    )
}

#[cfg(test)]
#[path = "upstream_tests.rs"]
mod tests;
