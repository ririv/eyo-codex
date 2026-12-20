//! Adapts renderer RPC connections to the shared client-tool registration.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, RequestId};
use codex_protocol::ThreadId;
use codex_protocol::dynamic_tools::DynamicToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::hub::JsonRpcEventHub;
use super::{INVALID_PARAMS_ERROR_CODE, INVALID_REQUEST_ERROR_CODE, JsonRpcState};
use crate::adapters::client_tools::{
    CatalogGroup, ClientToolCallback, ClientToolRequest, ClientToolResult, ClientTools,
    RegistrationId, Scope,
};

const CALL_METHOD: &str = "ext/appUiTools/call";
const CALL_ID_PREFIX: &str = "infinity:app-ui-tool:";

type PendingKey = (u64, String);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Binding {
    connection: u64,
    generation: Uuid,
}

impl Binding {
    fn new(connection: u64) -> Self {
        Self {
            connection,
            generation: Uuid::new_v4(),
        }
    }
}

struct Attachment {
    binding: Binding,
    registration: RegistrationId,
}

#[derive(Default)]
struct Connections {
    attached: HashMap<u64, Attachment>,
    pending: HashMap<PendingKey, oneshot::Sender<ClientToolResult>>,
}

impl Connections {
    fn is_current(&self, binding: Binding) -> bool {
        self.attached
            .get(&binding.connection)
            .is_some_and(|entry| entry.binding == binding)
    }

    fn attach(&mut self, tools: &ClientTools, attachment: Attachment) {
        let connection = attachment.binding.connection;
        if let Some(previous) = self.attached.insert(connection, attachment) {
            tools.remove(previous.registration);
            self.pending.retain(|(owner, _), _| *owner != connection);
        }
    }
}

#[derive(Default)]
pub(crate) struct AppUiTools(Mutex<Connections>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegisterParams {
    tools: Vec<DynamicToolSpec>,
}

impl AppUiTools {
    pub(crate) fn register(
        &self,
        state: &Arc<JsonRpcState>,
        connection: u64,
        params: RegisterParams,
    ) -> Result<(), JSONRPCErrorError> {
        let error = |code, message| JSONRPCErrorError {
            code,
            message,
            data: None,
        };
        if params.tools.iter().any(|spec| {
            !matches!(spec, DynamicToolSpec::Namespace(group)
            if matches!(group.name.as_str(), "app_ui" | "app_plugin"))
        }) {
            return Err(error(
                INVALID_PARAMS_ERROR_CODE,
                "Web 工具必须使用 app_ui 或 app_plugin 命名空间".into(),
            ));
        }
        let mut connections = self.0.lock().unwrap();
        if !state.attachment(connection).is_some_and(|attachment| {
            attachment
                .params
                .pointer("/clientInfo/name")
                .and_then(Value::as_str)
                == Some("app-ui")
        }) {
            return Err(error(
                INVALID_REQUEST_ERROR_CODE,
                "仅已连接的 app-ui 可以注册 Web 工具".into(),
            ));
        }

        let binding = Binding::new(connection);
        let owner = Arc::downgrade(state);
        let registration = state
            .client_tools
            .register(
                vec![CatalogGroup {
                    scope: Scope::AnyEnvironment,
                    tools: params.tools,
                }],
                move |thread_id| {
                    owner.upgrade().is_some_and(|state| {
                        state.app_ui_tools.is_available(&state, binding, thread_id)
                    })
                },
                Arc::new(WebCallback {
                    state: Arc::downgrade(state),
                    binding,
                }),
            )
            .map_err(|err| error(INVALID_PARAMS_ERROR_CODE, err.to_string()))?;

        connections.attach(
            &state.client_tools,
            Attachment {
                binding,
                registration,
            },
        );
        Ok(())
    }

    pub(crate) fn remove_connection(&self, tools: &ClientTools, connection: u64) {
        let mut connections = self.0.lock().unwrap();
        if let Some(entry) = connections.attached.remove(&connection) {
            tools.remove(entry.registration);
        }
        connections
            .pending
            .retain(|(owner, _), _| *owner != connection);
    }

    fn is_available(&self, state: &JsonRpcState, binding: Binding, thread_id: ThreadId) -> bool {
        let connections = self.0.lock().unwrap();
        if !connections.is_current(binding) {
            return false;
        }
        let thread_id = thread_id.to_string();
        let mut subscribed = connections
            .attached
            .keys()
            .filter(|&&connection| state.connection_subscribed_to(connection, &thread_id));
        subscribed.next() == Some(&binding.connection) && subscribed.next().is_none()
    }

    async fn execute(
        &self,
        hub: &JsonRpcEventHub,
        binding: Binding,
        params: Value,
    ) -> ClientToolResult {
        let id = format!("{CALL_ID_PREFIX}{}", Uuid::new_v4());
        let key = (binding.connection, id.clone());
        let (tx, rx) = oneshot::channel();
        {
            let mut connections = self.0.lock().unwrap();
            if !connections.is_current(binding) {
                return Err("Web 工具所属连接已断开".into());
            }
            connections.pending.insert(key.clone(), tx);
        }
        let _pending = PendingCall { tools: self, key };
        let payload = json!({"jsonrpc": "2.0", "id": id, "method": CALL_METHOD, "params": params});
        if !hub.emit_payload_for_connection(payload.to_string(), binding.connection) {
            return Err("Web 工具所属连接不可用".into());
        }
        rx.await.map_err(|_| "Web 工具所属连接已断开".to_owned())?
    }

    pub(crate) fn accept_reply(&self, connection: u64, message: &JSONRPCMessage) -> bool {
        let id = match message {
            JSONRPCMessage::Response(response) => &response.id,
            JSONRPCMessage::Error(response) => &response.id,
            _ => return false,
        };
        let RequestId::String(id) = id else {
            return false;
        };
        if !id.starts_with(CALL_ID_PREFIX) {
            return false;
        }
        let sender = self
            .0
            .lock()
            .unwrap()
            .pending
            .remove(&(connection, id.clone()));
        if let Some(sender) = sender {
            let reply = match message {
                JSONRPCMessage::Response(response) => {
                    serde_json::from_value(response.result.clone())
                        .map_err(|_| "Web 工具结果格式无效".into())
                }
                JSONRPCMessage::Error(response) => Err(response.error.message.clone()),
                _ => unreachable!("只处理 JSON-RPC 回执"),
            };
            let _ = sender.send(reply);
        }
        // 已取消或来自其它连接的回执不能被转发给上游。
        true
    }
}

struct PendingCall<'a> {
    tools: &'a AppUiTools,
    key: PendingKey,
}

impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        self.tools.0.lock().unwrap().pending.remove(&self.key);
    }
}

struct WebCallback {
    state: Weak<JsonRpcState>,
    binding: Binding,
}

#[async_trait::async_trait]
impl ClientToolCallback for WebCallback {
    async fn execute(&self, request: ClientToolRequest) -> ClientToolResult {
        let state = self.state.upgrade().ok_or("Web 工具所属宿主已退出")?;
        if !state.connection_subscribed_to(self.binding.connection, &request.thread_id.to_string())
        {
            return Err("Web 工具所属连接已不再订阅此会话".into());
        }
        let params = serde_json::to_value(request).map_err(|err| err.to_string())?;
        state
            .app_ui_tools
            .execute(state.hub(), self.binding, params)
            .await
    }
}

#[cfg(test)]
#[path = "app_ui_tools_tests.rs"]
mod tests;
