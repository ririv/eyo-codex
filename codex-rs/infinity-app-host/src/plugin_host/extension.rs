use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

use codex_core::config::Config;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::FunctionCallError;
use codex_extension_api::JsonToolOutput;
use codex_extension_api::ToolCall;
use codex_extension_api::ToolContributor;
use codex_extension_api::ToolExecutor;
use codex_extension_api::ToolName;
use codex_extension_api::ToolOutput;
use codex_extension_api::ToolSpec;
use codex_extension_api::parse_tool_input_schema;
use codex_tools::ResponsesApiNamespace;
use codex_tools::ResponsesApiNamespaceTool;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolExposure;
use infinity_plugin_host_api::PluginHostTool;
use infinity_plugin_host_api::PluginInstanceId;
use infinity_plugin_host_api::PluginScope;

use super::PluginHost;
#[derive(Clone)]
struct RuntimePluginTool {
    instance_id: PluginInstanceId,
    host: PluginHost,
    metadata: PluginHostTool,
    spec: ToolSpec,
}

impl RuntimePluginTool {
    fn new(
        instance_id: PluginInstanceId,
        host: PluginHost,
        metadata: PluginHostTool,
    ) -> Result<Self, String> {
        let parameters = parse_tool_input_schema(&metadata.input_schema).map_err(|error| {
            format!(
                "动态 Host 工具 {}.{} 的输入结构无效：{error}",
                metadata.namespace, metadata.name
            )
        })?;
        let spec = ToolSpec::Namespace(ResponsesApiNamespace {
            name: metadata.namespace.clone(),
            description: metadata.namespace_description.clone(),
            tools: vec![ResponsesApiNamespaceTool::Function(ResponsesApiTool {
                name: metadata.name.clone(),
                description: metadata.description.clone(),
                strict: false,
                // Host 插件工具统一延迟加载，避免运行时插件污染初始顶层工具列表。
                defer_loading: Some(true),
                parameters,
                output_schema: None,
            })],
        });
        Ok(Self {
            instance_id,
            host,
            metadata,
            spec,
        })
    }

    fn identity(&self) -> (&str, &str) {
        (&self.metadata.namespace, &self.metadata.name)
    }
}

impl ToolExecutor for RuntimePluginTool {
    fn tool_name(&self) -> ToolName {
        ToolName::namespaced(&self.metadata.namespace, &self.metadata.name)
    }

    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn exposure(&self) -> ToolExposure {
        ToolExposure::Deferred
    }

    fn handle<'a>(&'a self, call: ToolCall<'a>) -> codex_extension_api::ToolExecutorFuture<'a> {
        Box::pin(async move {
            let arguments = serde_json::from_str(call.function_arguments()?).map_err(|error| {
                FunctionCallError::RespondToModel(format!(
                    "动态 Host 工具 {}.{} 的参数不是有效 JSON：{error}",
                    self.metadata.namespace, self.metadata.name
                ))
            })?;
            let value = self
                .host
                .call(
                    self.instance_id.clone(),
                    self.metadata.namespace.clone(),
                    self.metadata.name.clone(),
                    arguments,
                )
                .await
                .map_err(FunctionCallError::RespondToModel)?;
            Ok(Box::new(JsonToolOutput::new(value)) as Box<dyn ToolOutput>)
        })
    }
}

/// 保存各连接的应用级与会话级 Host 工具，按作用域提供给模型。
#[derive(Default)]
pub(crate) struct RuntimePluginTools {
    tools_by_owner: Mutex<BTreeMap<PluginInstanceId, Vec<RuntimePluginTool>>>,
}

impl RuntimePluginTools {
    pub(crate) fn replace_plugin(
        &self,
        instance_id: PluginInstanceId,
        host: PluginHost,
        tools: Vec<PluginHostTool>,
    ) -> Result<(), String> {
        let mut next = Vec::with_capacity(tools.len());
        for tool in tools {
            next.push(RuntimePluginTool::new(
                instance_id.clone(),
                host.clone(),
                tool,
            )?);
        }
        next.sort_by(|left, right| left.identity().cmp(&right.identity()));

        let mut seen = BTreeSet::new();
        for tool in &next {
            if !seen.insert(tool.identity()) {
                return Err(format!(
                    "动态 Host 工具重复：{}.{}",
                    tool.metadata.namespace, tool.metadata.name
                ));
            }
        }
        for (index, tool) in next.iter().enumerate() {
            if let Some(conflicting) = next[index + 1..].iter().find(|candidate| {
                candidate.metadata.namespace == tool.metadata.namespace
                    && candidate.metadata.namespace_description
                        != tool.metadata.namespace_description
            }) {
                return Err(format!(
                    "动态 Host 工具命名空间 {} 的描述不一致：{} / {}",
                    tool.metadata.namespace,
                    tool.metadata.namespace_description,
                    conflicting.metadata.namespace_description
                ));
            }
        }

        let mut tools_by_owner = self
            .tools_by_owner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (existing_owner, existing_tools) in tools_by_owner.iter() {
            if existing_owner == &instance_id
                || !scopes_overlap(&existing_owner.scope, &instance_id.scope)
            {
                continue;
            }
            for tool in &next {
                if let Some(existing) = existing_tools.iter().find(|existing| {
                    existing.metadata.namespace == tool.metadata.namespace
                        && existing.metadata.namespace_description
                            != tool.metadata.namespace_description
                }) {
                    return Err(format!(
                        "动态 Host 工具命名空间 {} 与插件 {} 的描述不一致",
                        tool.metadata.namespace, existing.instance_id.plugin_id
                    ));
                }
                if let Some(existing) = existing_tools
                    .iter()
                    .find(|existing| existing.identity() == tool.identity())
                {
                    return Err(format!(
                        "动态 Host 工具与插件 {} 冲突：{}.{}",
                        existing.instance_id.plugin_id, tool.metadata.namespace, tool.metadata.name
                    ));
                }
            }
        }
        tools_by_owner.insert(instance_id, next);
        Ok(())
    }

    pub(crate) fn remove_plugin(&self, instance_id: &PluginInstanceId) {
        self.tools_by_owner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(instance_id);
    }

    pub(crate) fn remove_connection(&self, connection_id: u64) -> Vec<PluginInstanceId> {
        let mut tools_by_owner = self
            .tools_by_owner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let owners = tools_by_owner
            .keys()
            .filter(|owner| owner.connection_id == connection_id)
            .cloned()
            .collect::<Vec<_>>();
        let mut instance_ids = Vec::with_capacity(owners.len());
        for owner in owners {
            tools_by_owner.remove(&owner);
            instance_ids.push(owner);
        }
        instance_ids
    }

    fn snapshot(&self, thread_id: &str) -> Vec<RuntimePluginTool> {
        self.tools_by_owner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(owner, _)| match &owner.scope {
                PluginScope::Application => true,
                PluginScope::Thread {
                    thread_id: owner_thread,
                } => owner_thread == thread_id,
            })
            .flat_map(|(_, tools)| tools)
            .cloned()
            .collect()
    }
}

fn scopes_overlap(left: &PluginScope, right: &PluginScope) -> bool {
    match (left, right) {
        (PluginScope::Application, _) | (_, PluginScope::Application) => true,
        (PluginScope::Thread { thread_id: left }, PluginScope::Thread { thread_id: right }) => {
            left == right
        }
    }
}

struct RuntimePluginToolContributor {
    tools: Arc<RuntimePluginTools>,
}

impl ToolContributor for RuntimePluginToolContributor {
    fn tools(
        &self,
        _session_store: &ExtensionData,
        thread_store: &ExtensionData,
    ) -> Vec<Arc<dyn ToolExecutor>> {
        self.tools
            .snapshot(thread_store.level_id())
            .into_iter()
            .map(|tool| Arc::new(tool) as Arc<dyn ToolExecutor>)
            .collect()
    }
}

pub(crate) fn install_runtime_plugin_tools(
    registry: &mut ExtensionRegistryBuilder<Config>,
    tools: Arc<RuntimePluginTools>,
) {
    registry.tool_contributor(Arc::new(RuntimePluginToolContributor { tools }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use codex_extension_api::ConversationHistory;
    use codex_extension_api::NoopTurnItemEmitter;
    use codex_extension_api::ToolCallSource;
    use codex_extension_api::ToolPayload;
    use infinity_plugin_host_api::HostRunner;
    use infinity_plugin_host_api::PluginInstanceId;
    use serde_json::Value as JsonValue;

    #[derive(Default)]
    struct TestHostRunner;

    #[async_trait]
    impl HostRunner for TestHostRunner {
        async fn validate(&self, _source: String) -> Result<(), String> {
            Ok(())
        }

        async fn activate(
            &self,
            _instance_id: PluginInstanceId,
            _package_id: String,
            _source: String,
        ) -> Result<Vec<PluginHostTool>, String> {
            Ok(Vec::new())
        }

        async fn call(
            &self,
            instance_id: PluginInstanceId,
            namespace: String,
            tool: String,
            arguments: JsonValue,
        ) -> Result<JsonValue, String> {
            Ok(serde_json::json!({
                "pluginId": instance_id.plugin_id,
                "scope": instance_id.scope,
                "connectionId": instance_id.connection_id,
                "namespace": namespace,
                "tool": tool,
                "arguments": arguments,
            }))
        }

        async fn deactivate(&self, _instance_id: PluginInstanceId) -> Result<(), String> {
            Ok(())
        }

        async fn reset(&self) -> Result<(), String> {
            Ok(())
        }
    }

    fn test_host() -> PluginHost {
        PluginHost {
            runner: Arc::new(TestHostRunner),
        }
    }

    fn test_tool() -> PluginHostTool {
        PluginHostTool {
            namespace: "pet".to_string(),
            namespace_description: "宠物工具".to_string(),
            name: "feed".to_string(),
            description: "喂食".to_string(),
            input_schema: serde_json::json!({ "type": "object" }),
            defer_loading: false,
        }
    }

    fn test_instance(plugin_id: &str) -> PluginInstanceId {
        PluginInstanceId {
            scope: PluginScope::Thread {
                thread_id: "thread-1".to_string(),
            },
            connection_id: 1,
            plugin_id: plugin_id.to_string(),
        }
    }

    #[test]
    fn application_tools_reach_all_threads_but_thread_tools_remain_isolated() {
        let tools = RuntimePluginTools::default();
        let mut global = test_instance("installed");
        global.scope = PluginScope::Application;
        let mut global_tool = test_tool();
        global_tool.name = "global".to_string();
        tools
            .replace_plugin(global, test_host(), vec![global_tool])
            .expect("应用工具注册成功");
        tools
            .replace_plugin(test_instance("draft"), test_host(), vec![test_tool()])
            .expect("会话工具注册成功");
        assert_eq!(tools.snapshot("thread-1").len(), 2);
        assert_eq!(tools.snapshot("thread-2").len(), 1);
        assert_eq!(tools.snapshot("future-thread").len(), 1);
    }

    #[test]
    fn rejects_collisions_only_between_overlapping_scopes() {
        let tools = RuntimePluginTools::default();
        tools
            .replace_plugin(test_instance("first"), test_host(), vec![test_tool()])
            .expect("注册第一个会话");
        let mut second = test_instance("second");
        second.scope = PluginScope::Thread {
            thread_id: "thread-2".to_string(),
        };
        tools
            .replace_plugin(second, test_host(), vec![test_tool()])
            .expect("不同会话可以使用同名工具");
        let mut global = test_instance("installed");
        global.scope = PluginScope::Application;
        assert!(
            tools
                .replace_plugin(global, test_host(), vec![test_tool()])
                .is_err()
        );
        assert_eq!(tools.snapshot("thread-1").len(), 1);
        assert_eq!(tools.snapshot("thread-2").len(), 1);
    }

    #[test]
    fn connection_cleanup_preserves_other_connections_and_scopes() {
        let tools = RuntimePluginTools::default();
        let mut application = test_instance("installed");
        application.scope = PluginScope::Application;
        tools
            .replace_plugin(application, test_host(), vec![test_tool()])
            .expect("注册应用工具");
        let mut other = test_instance("other");
        other.connection_id = 2;
        let mut tool = test_tool();
        tool.name = "other".to_string();
        tools
            .replace_plugin(other, test_host(), vec![tool])
            .expect("注册其他连接工具");
        assert_eq!(tools.remove_connection(1).len(), 1);
        assert_eq!(tools.snapshot("thread-1").len(), 1);
        assert!(tools.snapshot("thread-2").is_empty());
    }

    #[test]
    fn rejects_duplicate_tool_names_before_replacing_state() {
        let state = RuntimePluginTools::default();
        let tool = test_tool();

        let error = state
            .replace_plugin(test_instance("pet"), test_host(), vec![tool.clone(), tool])
            .expect_err("重复工具必须被拒绝");

        assert!(error.contains("动态 Host 工具重复"));
        assert!(state.snapshot("thread-1").is_empty());
    }

    #[test]
    fn rejects_conflicting_namespace_descriptions() {
        let state = RuntimePluginTools::default();
        let first = test_tool();
        let mut second = test_tool();
        second.name = "play".to_string();
        second.namespace_description = "另一份描述".to_string();

        let error = state
            .replace_plugin(test_instance("pet"), test_host(), vec![first, second])
            .expect_err("同一命名空间必须使用同一份描述");

        assert!(error.contains("命名空间 pet 的描述不一致"));
        assert!(state.snapshot("thread-1").is_empty());
    }

    #[tokio::test]
    async fn contributes_deferred_tool_and_executes_with_same_host() {
        let state = Arc::new(RuntimePluginTools::default());
        state
            .replace_plugin(test_instance("pet-plugin"), test_host(), vec![test_tool()])
            .expect("注册动态 Host 工具");
        let thread_store = ExtensionData::new("thread-1");
        let tools = RuntimePluginToolContributor { tools: state }
            .tools(&ExtensionData::new("session-1"), &thread_store);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].exposure(), ToolExposure::Deferred);

        let payload = ToolPayload::Function {
            arguments: serde_json::json!({ "food": "fish" }).to_string(),
        };
        let output = tools[0]
            .handle(ToolCall {
                turn_id: "turn-1".to_string(),
                call_id: "call-1".to_string(),
                tool_name: ToolName::namespaced("pet", "feed"),
                model: "test-model".to_string(),
                codex_turn_metadata: None,
                truncation_policy: codex_protocol::protocol::TruncationPolicy::Bytes(1024),
                source: ToolCallSource::Direct,
                conversation_history: ConversationHistory::default(),
                turn_item_emitter: Arc::new(NoopTurnItemEmitter),
                attachment_store: codex_core::passthrough_image_store(),
                ephemeral: false,
                environments: Vec::new(),
                payload: payload.clone(),
            })
            .await
            .expect("执行动态 Host 工具");

        assert_eq!(
            output.post_tool_use_response("call-1", &payload),
            Some(serde_json::json!({
                "pluginId": "pet-plugin",
                "scope": { "type": "thread", "threadId": "thread-1" },
                "connectionId": 1,
                "namespace": "pet",
                "tool": "feed",
                "arguments": { "food": "fish" },
            }))
        );
    }
}
