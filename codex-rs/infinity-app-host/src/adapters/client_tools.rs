//! Registers tools for client owners without depending on their transports.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_extension_api::{
    ExtensionData, ExtensionFuture, FunctionCallError, ThreadLifecycleContributor,
    ThreadStartInput, ToolCall, ToolContributor, ToolExecutor, ToolExecutorFuture, ToolName,
    ToolOutput, ToolPayload, ToolSpec,
};
use codex_protocol::ThreadId;
use codex_protocol::dynamic_tools::{
    DynamicToolCallOutputContentItem, DynamicToolFunctionSpec, DynamicToolNamespaceTool,
    DynamicToolResponse, DynamicToolSpec,
};
use codex_protocol::models::{
    FunctionCallOutputBody, FunctionCallOutputPayload, ResponseInputItem,
};
use codex_tools::{
    CodeModeToolResult, ResponsesApiNamespace, ResponsesApiNamespaceTool, ToolExposure,
    dynamic_tool_to_responses_api_tool,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app::global_state::LocalProcessExecution;
use crate::transport::error::RpcBridgeError;
use crate::transport::jsonrpc_v2::{JsonRpcState, local_execution};

use super::client_tool_timeline as timeline;

#[path = "client_tool_code_mode.rs"]
mod code_mode;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClientToolRequest {
    pub(crate) thread_id: ThreadId,
    turn_id: String,
    call_id: String,
    namespace: Option<String>,
    tool: String,
    arguments: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    local_execution: Option<LocalExecution>,
}

#[derive(Serialize)]
struct LocalExecution {
    cwd: String,
}

pub(crate) type ClientToolResult = Result<DynamicToolResponse, String>;

#[async_trait::async_trait]
pub(crate) trait ClientToolCallback: Send + Sync {
    async fn execute(&self, request: ClientToolRequest) -> ClientToolResult;
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Scope {
    AnyEnvironment,
    Local,
    LocalWorkingDirectory,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CatalogGroup {
    pub(crate) scope: Scope,
    pub(crate) tools: Vec<DynamicToolSpec>,
}

#[derive(Clone)]
struct Definition {
    name: ToolName,
    spec: ToolSpec,
    scope: Scope,
    exposure: ToolExposure,
}

fn parse_definitions(providers: Vec<CatalogGroup>) -> Result<Vec<Definition>, RpcBridgeError> {
    let invalid = |message| RpcBridgeError::Internal(format!("客户端工具声明无效：{message}"));
    let mut definitions = Vec::new();
    let mut namespaces = BTreeSet::new();
    let mut names = HashSet::new();
    for provider in providers {
        let mut add = |namespace: Option<(&str, &str)>, tool: &DynamicToolFunctionSpec| {
            let name = ToolName::new(
                namespace.map(|(name, _)| name.to_owned()),
                tool.name.clone(),
            );
            if tool.name.trim().is_empty() || !names.insert(name.clone()) {
                return Err(invalid(format!("工具名为空或重复：{name}")));
            }
            let mut function = dynamic_tool_to_responses_api_tool(tool)?;
            function.defer_loading = None;
            let spec = match namespace {
                Some((name, description)) => ToolSpec::Namespace(ResponsesApiNamespace {
                    name: name.to_owned(),
                    description: description.to_owned(),
                    tools: vec![ResponsesApiNamespaceTool::Function(function)],
                }),
                None => ToolSpec::Function(function),
            };
            definitions.push(Definition {
                name,
                spec,
                scope: provider.scope,
                exposure: if tool.defer_loading {
                    ToolExposure::Deferred
                } else {
                    ToolExposure::Direct
                },
            });
            Ok::<(), RpcBridgeError>(())
        };
        for entry in provider.tools {
            match entry {
                DynamicToolSpec::Function(tool) => add(None, &tool)?,
                DynamicToolSpec::Namespace(group) => {
                    if group.name.trim().is_empty() || !namespaces.insert(group.name.clone()) {
                        return Err(invalid(format!("命名空间为空或重复：{}", group.name)));
                    }
                    for DynamicToolNamespaceTool::Function(tool) in &group.tools {
                        add(Some((&group.name, &group.description)), tool)?;
                    }
                }
            }
        }
    }
    Ok(definitions)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct RegistrationId(u64);

struct Registration {
    definitions: Vec<Definition>,
    available: Box<dyn Fn(ThreadId) -> bool + Send + Sync>,
    callback: Arc<dyn ClientToolCallback>,
    active: AtomicBool,
}

impl Registration {
    fn is_available(&self, thread_id: ThreadId) -> bool {
        self.active.load(Ordering::Acquire) && (self.available)(thread_id)
    }
}

#[derive(Default)]
pub(crate) struct ClientTools {
    registrations: Mutex<BTreeMap<RegistrationId, Arc<Registration>>>,
    next_id: AtomicU64,
}

impl ClientTools {
    pub(crate) fn register(
        &self,
        catalog: Vec<CatalogGroup>,
        available: impl Fn(ThreadId) -> bool + Send + Sync + 'static,
        callback: Arc<dyn ClientToolCallback>,
    ) -> Result<RegistrationId, RpcBridgeError> {
        let definitions = parse_definitions(catalog)?;
        let id = RegistrationId(self.next_id.fetch_add(1, Ordering::Relaxed));
        self.registrations.lock().unwrap().insert(
            id,
            Arc::new(Registration {
                definitions,
                available: Box::new(available),
                callback,
                active: AtomicBool::new(true),
            }),
        );
        Ok(id)
    }

    pub(crate) fn remove(&self, id: RegistrationId) {
        if let Some(registration) = self.registrations.lock().unwrap().remove(&id) {
            registration.active.store(false, Ordering::Release);
        }
    }

    fn snapshot(&self) -> Vec<Arc<Registration>> {
        // 可用条件属于注册方，调用它们时不能持有注册表锁。
        self.registrations
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect()
    }

    fn is_unique_owner(
        &self,
        thread_id: ThreadId,
        name: &ToolName,
        expected: &Arc<Registration>,
    ) -> bool {
        let mut matches = self.snapshot().into_iter().filter(|registration| {
            registration
                .definitions
                .iter()
                .any(|item| &item.name == name)
                && registration.is_available(thread_id)
        });
        matches
            .next()
            .is_some_and(|owner| Arc::ptr_eq(&owner, expected))
            && matches.next().is_none()
    }

    fn available_tools(&self, thread_id: ThreadId) -> Vec<(Definition, Arc<Registration>)> {
        let mut candidates = BTreeMap::new();
        for registration in self.snapshot() {
            if !registration.is_available(thread_id) {
                continue;
            }
            for definition in &registration.definitions {
                let key = (
                    definition.name.namespace.clone(),
                    definition.name.name.clone(),
                );
                candidates
                    .entry(key)
                    // 同一个会话中有多个持有者时，不按登记次序选一个执行。
                    .and_modify(|candidate| *candidate = None)
                    .or_insert_with(|| Some((definition.clone(), Arc::clone(&registration))));
            }
        }
        candidates.into_values().flatten().collect()
    }
}

pub(crate) struct ClientToolContributor {
    pub(crate) state: Weak<JsonRpcState>,
    pub(crate) local_execution: LocalProcessExecution,
}
struct UserThread;

impl ThreadLifecycleContributor<Config> for ClientToolContributor {
    fn on_thread_start<'a>(
        &'a self,
        input: ThreadStartInput<'a, Config>,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            if !input.session_source.is_internal() {
                input.thread_store.insert(UserThread);
            }
        })
    }
}

impl ToolContributor for ClientToolContributor {
    fn tools(
        &self,
        _session_store: &ExtensionData,
        thread_store: &ExtensionData,
    ) -> Vec<Arc<dyn ToolExecutor>> {
        if thread_store.get::<UserThread>().is_none() {
            return Vec::new();
        }
        let (Some(state), Ok(thread_id)) = (
            self.state.upgrade(),
            ThreadId::from_string(thread_store.level_id()),
        ) else {
            return Vec::new();
        };
        let Some(manager) = state.execution_thread_manager.get() else {
            return Vec::new();
        };
        state
            .client_tools
            .available_tools(thread_id)
            .into_iter()
            .map(|(definition, registration)| {
                Arc::new(Executor {
                    thread_id,
                    local_execution: self.local_execution,
                    definition,
                    registration,
                    state: Arc::downgrade(&state),
                    manager: manager.clone(),
                }) as Arc<dyn ToolExecutor>
            })
            .collect()
    }
}

struct Executor {
    thread_id: ThreadId,
    local_execution: LocalProcessExecution,
    definition: Definition,
    registration: Arc<Registration>,
    state: Weak<JsonRpcState>,
    manager: Weak<ThreadManager>,
}

impl ToolExecutor for Executor {
    fn tool_name(&self) -> ToolName {
        self.definition.name.clone()
    }

    fn spec(&self) -> ToolSpec {
        self.definition.spec.clone()
    }

    fn exposure(&self) -> ToolExposure {
        self.definition.exposure
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        match self.definition.scope {
            Scope::LocalWorkingDirectory => self.local_execution.supports_parallel_embedded_calls(),
            Scope::AnyEnvironment | Scope::Local => true,
        }
    }

    fn handle<'a>(&'a self, call: ToolCall<'a>) -> ToolExecutorFuture<'a> {
        Box::pin(async move {
            let arguments: Value = serde_json::from_str(call.function_arguments()?)
                .map_err(|_| FunctionCallError::RespondToModel("工具参数不是有效 JSON".into()))?;
            if !arguments.is_object() {
                return Err(FunctionCallError::RespondToModel(
                    "工具参数必须是 JSON 对象".into(),
                ));
            }
            let state = self.state.upgrade().ok_or_else(host_unavailable)?;
            let manager = self.manager.upgrade().ok_or_else(host_unavailable)?;
            let thread = manager
                .get_thread(self.thread_id)
                .await
                .map_err(|_| host_unavailable())?;
            let started = Instant::now();
            let timeline = timeline::ToolTimeline::start(
                &state,
                &thread,
                self.thread_id,
                &call,
                arguments.clone(),
            )
            .await
            .map_err(persistence_failure)?;
            let response = match self.execute(&state, &thread, &call, arguments).await {
                Ok(result) => result,
                Err(text) => DynamicToolResponse {
                    success: false,
                    content_items: vec![DynamicToolCallOutputContentItem::InputText { text }],
                },
            };
            timeline
                .finish(&response, started.elapsed())
                .await
                .map_err(persistence_failure)?;
            Ok(Box::new(Output(response)) as Box<dyn ToolOutput>)
        })
    }
}

impl Executor {
    async fn execute(
        &self,
        state: &JsonRpcState,
        thread: &codex_core::CodexThread,
        call: &ToolCall<'_>,
        arguments: Value,
    ) -> Result<DynamicToolResponse, String> {
        let local_execution = match self.definition.scope {
            Scope::AnyEnvironment => None,
            Scope::Local => {
                let providers = local_execution::platform_ids(&state.execution_catalog).await?;
                // 读取该调用所属轮次实际生效的环境，不从工具参数推断。
                let selections = thread
                    .current_turn_environment_selections(&call.turn_id)
                    .await
                    .ok_or_else(|| "发起工具调用的轮次已不在运行".to_owned())?;
                local_execution::require_only_local(
                    selections
                        .iter()
                        .map(|selection| selection.environment_id.as_str()),
                    &providers,
                )?;
                None
            }
            Scope::LocalWorkingDirectory => Some(local_working_directory(thread, call).await?),
        };
        if !state.client_tools.is_unique_owner(
            self.thread_id,
            &self.definition.name,
            &self.registration,
        ) {
            return Err("客户端工具没有唯一有效的登记".into());
        }
        self.registration
            .callback
            .execute(ClientToolRequest {
                thread_id: self.thread_id,
                turn_id: call.turn_id.clone(),
                call_id: call.call_id.clone(),
                namespace: self.definition.name.namespace.clone(),
                tool: self.definition.name.name.clone(),
                arguments,
                local_execution,
            })
            .await
    }
}

async fn local_working_directory(
    thread: &codex_core::CodexThread,
    call: &ToolCall<'_>,
) -> Result<LocalExecution, String> {
    let [environment] = call.environments.as_slice() else {
        return Err("此工具仅支持单一本机执行环境。".into());
    };
    if environment.environment_id != codex_exec_server::LOCAL_ENVIRONMENT_ID {
        return Err("此工具只在当前设备上运行。".into());
    }
    // 只核对轮次和工作目录，避免工具参数或会话切换把操作重定向到其他目录。
    let active = thread
        .current_turn_environment_selections(&call.turn_id)
        .await
        .ok_or("发起工具调用的轮次已不在运行。")?;
    if !matches!(active.as_slice(), [selection]
        if selection.environment_id == environment.environment_id
            && selection.cwd == environment.cwd)
    {
        return Err("工具调用所属的本机工作目录已变更。".into());
    }
    let cwd = environment
        .cwd
        .to_abs_path()
        .map_err(|_| "工具调用没有有效的本机工作目录。")?;
    Ok(LocalExecution {
        cwd: cwd
            .as_path()
            .to_str()
            .ok_or("本机工作目录不是有效的 UTF-8 路径。")?
            .to_owned(),
    })
}

fn host_unavailable() -> FunctionCallError {
    FunctionCallError::RespondToModel("客户端工具所属的会话不可用".into())
}

fn persistence_failure(error: codex_thread_store::ThreadStoreError) -> FunctionCallError {
    tracing::warn!(%error, "客户端工具记录写入失败");
    FunctionCallError::RespondToModel("客户端工具记录写入失败；请不要自动重试有副作用的操作".into())
}

struct Output(DynamicToolResponse);

impl ToolOutput for Output {
    fn log_output(&self) -> String {
        format!("客户端工具回执：{} 个内容项", self.0.content_items.len())
    }

    fn success_for_logging(&self) -> bool {
        self.0.success
    }

    fn code_mode_result(&self, _payload: &ToolPayload) -> CodeModeToolResult {
        code_mode::result(self.0.content_items.clone()).into()
    }

    fn into_code_mode_result(self: Box<Self>, _payload: &ToolPayload) -> CodeModeToolResult {
        // 直接移交截图数据，避免为大图再复制一份 Base64。
        code_mode::result(self.0.content_items).into()
    }

    fn to_response_item(&self, call_id: &str, _payload: &ToolPayload) -> ResponseInputItem {
        ResponseInputItem::FunctionCallOutput {
            call_id: call_id.to_owned(),
            output: FunctionCallOutputPayload {
                body: FunctionCallOutputBody::ContentItems(
                    self.0
                        .content_items
                        .iter()
                        .cloned()
                        .map(Into::into)
                        .collect(),
                ),
                success: Some(self.0.success),
            },
        }
    }
}

#[cfg(test)]
#[path = "client_tools_tests.rs"]
mod tests;
