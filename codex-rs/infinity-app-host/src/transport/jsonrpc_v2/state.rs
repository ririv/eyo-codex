//! 宿主旁路索引：只记录上游已经发出的请求，不自行执行或完成交互。

use super::hub::JsonRpcEventHub;
use super::upstream::UpstreamTransport;
use codex_app_server_protocol::{JSONRPCMessage, RequestId, ServerRequest};
use codex_protocol::ThreadId;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InteractionReference {
    pub thread_id: ThreadId,
    pub request_id: RequestId,
}

pub struct JsonRpcState {
    #[cfg(feature = "desktop")]
    pub(crate) frontend_skills: OnceLock<std::path::PathBuf>,
    hub: JsonRpcEventHub,
    pub(crate) upstream: UpstreamTransport,
    pending: Mutex<Vec<(u64, ServerRequest)>>,
    subscriptions: Mutex<HashMap<u64, HashSet<String>>>,
    initialized: Mutex<HashMap<u64, Attachment>>,
    pub(crate) model_connection_save: tokio::sync::Mutex<()>,
    pub(crate) model_connections: Arc<crate::storage::ModelConnections>,
    pub(crate) openai_model_catalog: OnceLock<codex_models_manager::manager::SharedModelsManager>,
    pub(crate) model_selections: super::model_selection::ModelSelections,
    pub(crate) deepseek_search_rounds: super::deepseek_search_rounds::SearchRounds,
    pub(crate) workspace_admission: crate::domain::thread_workspaces::Admission,
    pub(crate) project_store: OnceLock<Arc<dyn codex_thread_store::ThreadStore>>,
    pub(crate) project_updates: tokio::sync::RwLock<()>,
    plugin_host: Mutex<Option<crate::plugin_host::PluginHost>>,
    pub(crate) application_plugin_tools: Arc<crate::plugin_host::RuntimePluginTools>,
    pub(crate) app_ui_tools: super::app_ui_tools::AppUiTools,
    pub(crate) client_tools: crate::adapters::client_tools::ClientTools,
    pub(crate) platform_tools: crate::adapters::platform_tools::PlatformToolAttachment,
    pub(crate) execution_catalog: Arc<infinity_execution_environments::Catalog>,
    pub(crate) execution_approvals: super::execution_approval::ExecutionApprovals,
    pub(crate) platform_environment_prepare: tokio::sync::Mutex<()>,
    pub(crate) remote_previews: super::remote_preview::RemotePreviews,
    pub(crate) execution_thread_manager: OnceLock<Weak<codex_core::ThreadManager>>,
}

impl JsonRpcState {
    pub(crate) fn new(
        upstream: UpstreamTransport,
        model_connections: crate::storage::ModelConnections,
    ) -> Self {
        let execution_catalog = Arc::new(infinity_execution_environments::Catalog::new(
            if cfg!(target_os = "android") {
                infinity_execution_environments::DiscoveryMode::Native
            } else {
                infinity_execution_environments::DiscoveryMode::Unsupported
            },
        ));
        #[cfg(any(
            target_os = "ios",
            target_os = "macos",
            target_os = "linux",
            target_os = "windows"
        ))]
        execution_catalog
            .ssh_store()
            .attach_password_store(Arc::new(crate::platform::ssh_passwords::SystemSshPasswords));
        Self {
            #[cfg(feature = "desktop")]
            frontend_skills: OnceLock::new(),
            hub: JsonRpcEventHub::new(),
            upstream,
            pending: Mutex::new(Vec::new()),
            subscriptions: Mutex::new(HashMap::new()),
            initialized: Mutex::new(HashMap::new()),
            model_connection_save: Default::default(),
            model_connections: Arc::new(model_connections),
            openai_model_catalog: OnceLock::new(),
            model_selections: Default::default(),
            deepseek_search_rounds: Default::default(),
            workspace_admission: Default::default(),
            project_store: OnceLock::new(),
            project_updates: Default::default(),
            plugin_host: Mutex::new(None),
            application_plugin_tools: Arc::default(),
            app_ui_tools: Default::default(),
            client_tools: Default::default(),
            platform_tools: Default::default(),
            execution_approvals: Default::default(),
            platform_environment_prepare: Default::default(),
            remote_previews: Default::default(),
            execution_thread_manager: OnceLock::new(),
            execution_catalog,
        }
    }
    pub fn hub(&self) -> &JsonRpcEventHub {
        &self.hub
    }

    pub(crate) fn notify_openai_catalog_changed(&self) {
        let connections = self.initialized.lock().unwrap().keys().copied().collect::<Vec<_>>();
        let payload = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "ext/modelCatalog/changed",
            "params": { "providerId": super::openai_catalog::PROVIDER_ID },
        })
        .to_string();
        for connection in connections {
            self.hub.emit_payload_for_connection(payload.clone(), connection);
        }
    }

    pub(crate) fn notify_model_selection_changed(&self, thread_id: ThreadId, owner: u64) {
        let thread = thread_id.to_string();
        let mut connections = HashSet::from([owner]);
        connections.extend(
            self.subscriptions
                .lock()
                .unwrap()
                .iter()
                .filter_map(|(connection, threads)| {
                    threads.contains(&thread).then_some(*connection)
                }),
        );
        let payload = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "ext/thread/modelSelection/changed",
            "params": { "threadId": thread_id },
        })
        .to_string();
        for connection in connections {
            self.hub
                .emit_payload_for_connection(payload.clone(), connection);
        }
    }

    pub(crate) fn observe(&self, connection: u64, message: &JSONRPCMessage) {
        match message {
            JSONRPCMessage::Notification(notification)
                if notification.method == "thread/closed" =>
            {
                if let Some(id) = notification
                    .params
                    .as_ref()
                    .and_then(|p| p.get("threadId"))
                    .and_then(|id| id.as_str())
                {
                    for threads in self.subscriptions.lock().unwrap().values_mut() {
                        threads.remove(id);
                    }
                }
            }
            JSONRPCMessage::Request(request) if restorable_interaction(request) => {
                let request = serde_json::from_value::<ServerRequest>(
                    serde_json::to_value(request).expect("协议请求可序列化"),
                )
                .expect("已发送的交互符合上游类型");
                self.pending.lock().unwrap().push((connection, request));
            }
            JSONRPCMessage::Notification(notification)
                if notification.method == "serverRequest/resolved" =>
            {
                if let Some(id) = notification
                    .params
                    .as_ref()
                    .and_then(|p| p.get("requestId"))
                    .and_then(|id| serde_json::from_value::<RequestId>(id.clone()).ok())
                {
                    self.pending
                        .lock()
                        .unwrap()
                        .retain(|(owner, req)| *owner != connection || req.id() != &id);
                }
            }
            JSONRPCMessage::Notification(notification)
                if notification.method == "thread/started" =>
            {
                if let Some(id) = notification
                    .params
                    .as_ref()
                    .and_then(|p| p.pointer("/thread/id"))
                    .and_then(|id| id.as_str())
                {
                    self.subscriptions
                        .lock()
                        .unwrap()
                        .entry(connection)
                        .or_default()
                        .insert(id.to_owned());
                }
            }
            _ => {}
        }
    }

    pub(crate) fn connection_subscribed_to(&self, connection: u64, thread: &str) -> bool {
        self.subscriptions
            .lock()
            .unwrap()
            .get(&connection)
            .is_some_and(|threads| threads.contains(thread))
    }

    pub(crate) fn emit_to_thread_subscribers(&self, thread: &str, payload: String) {
        let connections = self
            .subscriptions
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(&id, threads)| threads.contains(thread).then_some(id))
            .collect::<Vec<_>>();
        for connection in connections {
            self.hub
                .emit_payload_for_connection(payload.clone(), connection);
        }
    }

    pub(crate) fn subscribed_connection(&self, thread: &str) -> Option<u64> {
        let connections = self
            .subscriptions
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(&id, threads)| threads.contains(thread).then_some(id))
            .collect::<Vec<_>>();
        connections
            .into_iter()
            .filter(|&id| self.initialized(id))
            .min()
    }

    pub(crate) fn observe_response(
        &self,
        connection: u64,
        request: &codex_app_server_protocol::JSONRPCRequest,
        message: &JSONRPCMessage,
    ) {
        let JSONRPCMessage::Response(response) = message else {
            return;
        };
        match request.method.as_str() {
            "initialize" => {
                let params: codex_app_server_protocol::InitializeParams =
                    serde_json::from_value(request.params.clone().expect("初始化有参数"))
                        .expect("上游已接受初始化参数");
                self.initialized.lock().unwrap().insert(
                    connection,
                    Attachment {
                        params: serde_json::to_value(params).expect("初始化参数可序列化"),
                        result: response.result.clone(),
                    },
                );
            }
            "thread/start" | "thread/resume" | "thread/fork" => {
                if let Some(id) = response
                    .result
                    .pointer("/thread/id")
                    .and_then(|id| id.as_str())
                {
                    self.subscriptions
                        .lock()
                        .unwrap()
                        .entry(connection)
                        .or_default()
                        .insert(id.into());
                }
            }
            "thread/unsubscribe" => {
                if let Some(id) = request
                    .params
                    .as_ref()
                    .and_then(|p| p.get("threadId"))
                    .and_then(|id| id.as_str())
                {
                    if let Some(threads) = self.subscriptions.lock().unwrap().get_mut(&connection) {
                        threads.remove(id);
                    }
                }
            }
            _ => {}
        }
    }
    pub(crate) fn remove_connection(&self, connection: u64) {
        self.remote_previews.close_connection(connection);
        self.initialized.lock().unwrap().remove(&connection);
        self.pending
            .lock()
            .unwrap()
            .retain(|(owner, _)| *owner != connection);
        self.subscriptions.lock().unwrap().remove(&connection);
        self.app_ui_tools
            .remove_connection(&self.client_tools, connection);
    }

    pub(crate) fn initialized(&self, connection: u64) -> bool {
        self.initialized.lock().unwrap().contains_key(&connection)
    }

    pub(crate) fn attachment(&self, connection: u64) -> Option<Attachment> {
        self.initialized.lock().unwrap().get(&connection).cloned()
    }
    pub(crate) fn pending_interactions(
        &self,
        connection: u64,
        threads: &[ThreadId],
    ) -> Vec<ServerRequest> {
        self.pending
            .lock()
            .unwrap()
            .iter()
            .filter(|(owner, req)| {
                *owner == connection
                    && request_thread(req)
                        .is_some_and(|thread| threads.iter().any(|id| id.to_string() == thread))
            })
            .map(|(_, req)| req.clone())
            .collect()
    }
    pub(crate) fn resolved_interactions(
        &self,
        connection: u64,
        requests: Vec<InteractionReference>,
    ) -> Vec<InteractionReference> {
        let pending = self.pending.lock().unwrap();
        requests
            .into_iter()
            .filter(|reference| {
                !pending.iter().any(|(owner, req)| {
                    *owner == connection
                        && req.id() == &reference.request_id
                        && request_thread(req).as_deref() == Some(&reference.thread_id.to_string())
                })
            })
            .collect()
    }
    pub(crate) fn plugin_host(&self) -> Result<crate::plugin_host::PluginHost, String> {
        let mut host = self.plugin_host.lock().unwrap();
        if host.is_none() {
            *host = Some(crate::plugin_host::PluginHost::new()?);
        }
        Ok(host.as_ref().expect("插件宿主已创建").clone())
    }
    pub(crate) fn existing_plugin_host(&self) -> Option<crate::plugin_host::PluginHost> {
        self.plugin_host.lock().unwrap().clone()
    }
}

fn restorable_interaction(request: &codex_app_server_protocol::JSONRPCRequest) -> bool {
    match request.method.as_str() {
        "item/commandExecution/requestApproval"
        | "item/fileChange/requestApproval"
        | "item/permissions/requestApproval"
        | "item/tool/requestUserInput" => true,
        // 只恢复 Web 能展示的 MCP 交互，避免不支持的模式使页面恢复失败。
        "mcpServer/elicitation/request" => matches!(
            request
                .params
                .as_ref()
                .and_then(|params| params["mode"].as_str()),
            Some("form" | "url" | "openai/form")
        ),
        _ => false,
    }
}

#[derive(Clone)]
pub(crate) struct Attachment {
    pub params: serde_json::Value,
    pub result: serde_json::Value,
}

fn request_thread(request: &ServerRequest) -> Option<String> {
    serde_json::to_value(request)
        .ok()?
        .pointer("/params/threadId")?
        .as_str()
        .map(str::to_owned)
}
