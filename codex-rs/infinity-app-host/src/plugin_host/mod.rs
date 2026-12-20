use std::sync::Arc;

use infinity_plugin_host_api::HostRunner;
use infinity_plugin_host_api::PluginHostTool;
use infinity_plugin_host_api::PluginInstanceId;
use serde_json::Value as JsonValue;

mod extension;

pub(crate) use extension::RuntimePluginTools;
pub(crate) use extension::install_runtime_plugin_tools;

#[derive(Clone)]
pub(crate) struct PluginHost {
    runner: Arc<dyn HostRunner>,
}

impl PluginHost {
    #[cfg(feature = "plugin-host-v8")]
    pub(crate) fn new() -> Result<Self, String> {
        Ok(Self {
            runner: Arc::new(infinity_plugin_host_v8::V8PluginHost::new()?),
        })
    }

    #[cfg(not(feature = "plugin-host-v8"))]
    pub(crate) fn new() -> Result<Self, String> {
        Err("当前构建未装配动态插件 HostRunner".to_string())
    }

    pub(crate) async fn validate(&self, source: String) -> Result<(), String> {
        self.runner.validate(source).await
    }

    pub(crate) async fn activate(
        &self,
        instance_id: PluginInstanceId,
        package_id: String,
        source: String,
    ) -> Result<Vec<PluginHostTool>, String> {
        self.runner.activate(instance_id, package_id, source).await
    }

    pub(crate) async fn call(
        &self,
        instance_id: PluginInstanceId,
        namespace: String,
        tool: String,
        arguments: JsonValue,
    ) -> Result<JsonValue, String> {
        self.runner
            .call(instance_id, namespace, tool, arguments)
            .await
    }

    pub(crate) async fn deactivate(&self, instance_id: PluginInstanceId) -> Result<(), String> {
        self.runner.deactivate(instance_id).await
    }
}
