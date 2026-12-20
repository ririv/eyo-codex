use async_trait::async_trait;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value as JsonValue;

/// Host 工具只能属于整个应用或一个指定会话。
#[derive(Clone, Debug, Deserialize, Serialize, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum PluginScope {
    Application,
    Thread {
        #[serde(rename = "threadId")]
        thread_id: String,
    },
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
/// 同一插件在不同连接或作用域中具有独立实例，调用和清理必须使用完整身份。
pub struct PluginInstanceId {
    pub scope: PluginScope,
    pub connection_id: u64,
    pub plugin_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginHostTool {
    pub namespace: String,
    pub namespace_description: String,
    pub name: String,
    pub description: String,
    pub input_schema: JsonValue,
    pub defer_loading: bool,
}

#[async_trait]
pub trait HostRunner: Send + Sync {
    async fn validate(&self, source: String) -> Result<(), String>;

    async fn activate(
        &self,
        instance_id: PluginInstanceId,
        package_id: String,
        source: String,
    ) -> Result<Vec<PluginHostTool>, String>;

    async fn call(
        &self,
        instance_id: PluginInstanceId,
        namespace: String,
        tool: String,
        arguments: JsonValue,
    ) -> Result<JsonValue, String>;

    async fn deactivate(&self, instance_id: PluginInstanceId) -> Result<(), String>;

    async fn reset(&self) -> Result<(), String>;
}
