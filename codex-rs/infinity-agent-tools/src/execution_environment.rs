//! Provides read-only execution environment bindings for the calling turn.

use std::{
    path::PathBuf,
    sync::{Arc, OnceLock, Weak},
};

use codex_core::ThreadManager;
use codex_core::config::Config;
use codex_extension_api::{
    ExtensionData, ExtensionFuture, FunctionCallError, JsonToolOutput, ThreadLifecycleContributor,
    ThreadStartInput, ToolCall, ToolContributor, ToolExecutor, ToolExecutorFuture, ToolName,
    ToolOutput, ToolSpec,
};
use codex_protocol::ThreadId;
use codex_protocol::protocol::TurnEnvironmentSelection;
use codex_tools::{JsonSchema, ResponsesApiNamespace, ResponsesApiNamespaceTool, ResponsesApiTool};
use codex_utils_path_uri::PathUri;
use infinity_execution_environments::Catalog;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::execution_actions;

const NAMESPACE: &str = "execution_environment";
const CURRENT: &str = "current";
const LIST: &str = "list";

pub(super) struct ExecutionEnvironmentTools {
    manager: Arc<OnceLock<Weak<ThreadManager>>>,
    catalog: Arc<Catalog>,
    codex_home: PathBuf,
    actions: Option<Arc<infinity_execution_environments::actions::Service>>,
}

impl ExecutionEnvironmentTools {
    pub(super) fn new(
        codex_home: PathBuf,
        catalog: Arc<Catalog>,
        actions: Option<Arc<infinity_execution_environments::actions::Service>>,
    ) -> Self {
        Self {
            manager: Arc::default(),
            codex_home,
            actions,
            catalog,
        }
    }

    pub(super) fn attach(&self, manager: &Arc<ThreadManager>) {
        // 工具注册表属于 ThreadManager，反向引用不得让引擎无法释放。
        assert!(self.manager.set(Arc::downgrade(manager)).is_ok());
    }
}

struct ClientVisibleEnvironmentScope;

impl ThreadLifecycleContributor<Config> for ExecutionEnvironmentTools {
    fn on_thread_start<'a>(
        &'a self,
        input: ThreadStartInput<'a, Config>,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            // 私有辅助会话不在 ThreadManager 的公开查询范围内，不注册这个工具。
            if !input.session_source.is_internal() {
                input.thread_store.insert(ClientVisibleEnvironmentScope);
            }
        })
    }
}

impl ToolContributor for ExecutionEnvironmentTools {
    fn tools(
        &self,
        _session_store: &ExtensionData,
        thread_store: &ExtensionData,
    ) -> Vec<Arc<dyn ToolExecutor>> {
        if thread_store
            .get::<ClientVisibleEnvironmentScope>()
            .is_none()
        {
            return Vec::new();
        }
        let Ok(thread_id) = ThreadId::from_string(thread_store.level_id()) else {
            return Vec::new();
        };
        let mut tools: Vec<Arc<dyn ToolExecutor>> = vec![
            Arc::new(CurrentEnvironment {
                manager: self.manager.clone(),
                thread_id,
            }),
            Arc::new(ListEnvironments {
                manager: self.manager.clone(),
                catalog: self.catalog.clone(),
                codex_home: self.codex_home.clone(),
            }),
        ];
        if let Some(host) = &self.actions {
            tools.extend(execution_actions::tools(thread_id, host));
        }
        tools
    }
}

struct CurrentEnvironment {
    manager: Arc<OnceLock<Weak<ThreadManager>>>,
    thread_id: ThreadId,
}

struct ListEnvironments {
    manager: Arc<OnceLock<Weak<ThreadManager>>>,
    catalog: Arc<Catalog>,
    codex_home: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrentArguments {}

fn read_tool_spec(name: &str, description: &str) -> ToolSpec {
    ToolSpec::Namespace(ResponsesApiNamespace {
        name: NAMESPACE.to_owned(),
        description: "Inspect and explicitly select the execution environment for a task."
            .to_owned(),
        tools: vec![ResponsesApiNamespaceTool::Function(ResponsesApiTool {
            name: name.to_owned(),
            description: description.to_owned(),
            strict: true,
            defer_loading: None,
            parameters: JsonSchema::object(
                Default::default(),
                Some(Vec::new()),
                Some(false.into()),
            ),
            output_schema: None,
        })],
    })
}

fn validate_no_arguments(call: &ToolCall<'_>) -> Result<(), FunctionCallError> {
    serde_json::from_str::<CurrentArguments>(call.function_arguments()?)
        .map(|_| ())
        .map_err(|error| FunctionCallError::RespondToModel(format!("此工具不接受参数：{error}")))
}

impl ToolExecutor for ListEnvironments {
    fn tool_name(&self) -> ToolName {
        ToolName::namespaced(NAMESPACE, LIST)
    }

    fn spec(&self) -> ToolSpec {
        read_tool_spec(
            LIST,
            "List bindTargets and what binding each changes: localDevice and sshDevice select the machine, while onDeviceExecutor changes the default executor within an on-device turn. savedSshProfiles include offline profiles; use ssh.connect to connect those. onDeviceExecutors report discovery and connection status. For a single command use exec_command.environment_id from the current environment context. This call does not connect or bind.",
        )
    }

    fn handle<'a>(&'a self, call: ToolCall<'a>) -> ToolExecutorFuture<'a> {
        Box::pin(async move {
            validate_no_arguments(&call)?;
            let manager = self.manager.get().and_then(Weak::upgrade).ok_or_else(|| {
                FunctionCallError::RespondToModel("执行环境宿主尚未就绪".to_owned())
            })?;
            let inventory = self
                .catalog
                .list(self.codex_home.clone(), &manager.environment_manager())
                .await
                .map_err(|error| FunctionCallError::RespondToModel(error.to_string()))?;
            Ok(Box::new(JsonToolOutput::new(json!(inventory))) as Box<dyn ToolOutput>)
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EnvironmentBinding {
    environment_id: String,
    cwd_uri: PathUri,
}

impl From<TurnEnvironmentSelection> for EnvironmentBinding {
    fn from(selection: TurnEnvironmentSelection) -> Self {
        Self {
            environment_id: selection.environment_id,
            cwd_uri: selection.cwd,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CurrentEnvironmentOutput {
    current_turn: Vec<EnvironmentBinding>,
    configured_for_future_turns: Vec<EnvironmentBinding>,
    local_registered: bool,
}

impl ToolExecutor for CurrentEnvironment {
    fn tool_name(&self) -> ToolName {
        ToolName::namespaced(NAMESPACE, CURRENT)
    }

    fn spec(&self) -> ToolSpec {
        read_tool_spec(
            CURRENT,
            "Read this turn's live execution targets and the separate thread configuration for future turns. Choose a target for one command with exec_command.environment_id; only the bindTargets returned by execution_environment.list may be passed to execution_environment.bind. A binding does not guarantee readiness. This tool does not discover targets or change any binding.",
        )
    }

    fn handle<'a>(&'a self, call: ToolCall<'a>) -> ToolExecutorFuture<'a> {
        Box::pin(async move {
            validate_no_arguments(&call)?;
            let manager = self.manager.get().and_then(Weak::upgrade).ok_or_else(|| {
                FunctionCallError::RespondToModel("执行环境宿主尚未就绪".to_owned())
            })?;
            let thread = manager.get_thread(self.thread_id).await.map_err(|error| {
                FunctionCallError::RespondToModel(format!("无法读取工具所属会话：{error}"))
            })?;
            let configured = thread.environment_selections().await;
            // 从实际轮次读取，不能用采样快照、未来轮配置或 Web 页面选择代替。
            let current = thread
                .current_turn_environment_selections(&call.turn_id)
                .await
                .ok_or_else(|| {
                    FunctionCallError::RespondToModel("发起工具调用的轮次已不在运行".to_owned())
                })?;
            let output = CurrentEnvironmentOutput {
                current_turn: current.into_iter().map(Into::into).collect(),
                configured_for_future_turns: configured.into_iter().map(Into::into).collect(),
                local_registered: manager
                    .environment_manager()
                    .try_local_environment()
                    .is_some(),
            };
            Ok(Box::new(JsonToolOutput::new(json!(output))) as Box<dyn ToolOutput>)
        })
    }
}
