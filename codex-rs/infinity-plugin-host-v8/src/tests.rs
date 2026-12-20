use pretty_assertions::assert_eq;
use serde_json::json;

use infinity_plugin_host_api::HostRunner;
use infinity_plugin_host_api::PluginHostTool;
use infinity_plugin_host_api::PluginInstanceId;

use super::V8PluginHost;

const SOURCE: &str = r#"
return {
  apply(ctx) {
    api.tools.register(ctx, {
      namespace: "pet",
      namespaceDescription: "Pet controls.",
      name: "feed",
      description: "Feed the pet.",
      inputSchema: { type: "object", properties: { food: { type: "string" } } },
      handle(args) { return { message: `fed ${args.food}`, packageId: api.packageId }; },
    });
  },
};
"#;

fn instance(thread_id: &str, connection_id: u64, plugin_id: &str) -> PluginInstanceId {
    PluginInstanceId {
        scope: infinity_plugin_host_api::PluginScope::Thread {
            thread_id: thread_id.to_string(),
        },
        connection_id,
        plugin_id: plugin_id.to_string(),
    }
}

#[tokio::test]
async fn application_and_thread_instances_do_not_share_lifecycle() {
    let host = V8PluginHost::new().expect("启动 Host");
    let application = PluginInstanceId {
        scope: infinity_plugin_host_api::PluginScope::Application,
        connection_id: 1,
        plugin_id: "pet.whale".to_string(),
    };
    let thread = instance("thread-a", 1, "pet.whale");
    host.activate(
        application.clone(),
        "application-v1".to_string(),
        SOURCE.to_string(),
    )
    .await
    .expect("激活应用实例");
    host.activate(thread.clone(), "thread-v1".to_string(), SOURCE.to_string())
        .await
        .expect("激活会话实例");
    let global_result = host
        .call(
            application.clone(),
            "pet".to_string(),
            "feed".to_string(),
            json!({ "food": "fish" }),
        )
        .await
        .expect("调用应用工具");
    assert_eq!(global_result["packageId"], "application-v1");
    host.deactivate(application).await.expect("卸载应用实例");
    let thread_result = host
        .call(
            thread,
            "pet".to_string(),
            "feed".to_string(),
            json!({ "food": "fish" }),
        )
        .await
        .expect("会话实例仍然可用");
    assert_eq!(thread_result["packageId"], "thread-v1");
}

#[tokio::test]
async fn activates_calls_and_deactivates_host_plugin() {
    let host = V8PluginHost::new().expect("host should start");
    host.validate(SOURCE.to_string())
        .await
        .expect("source should validate");
    let tools = host
        .activate(
            instance("thread-a", 1, "pet.whale"),
            "1.0.0".to_string(),
            SOURCE.to_string(),
        )
        .await
        .expect("plugin should activate");
    assert_eq!(
        tools,
        vec![PluginHostTool {
            namespace: "pet".to_string(),
            namespace_description: "Pet controls.".to_string(),
            name: "feed".to_string(),
            description: "Feed the pet.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "food": { "type": "string" } }
            }),
            defer_loading: false,
        }]
    );
    assert_eq!(
        host.call(
            instance("thread-a", 1, "pet.whale"),
            "pet".to_string(),
            "feed".to_string(),
            json!({ "food": "krill" }),
        )
        .await
        .expect("tool should run"),
        json!({ "message": "fed krill", "packageId": "1.0.0" })
    );

    host.deactivate(instance("thread-a", 1, "pet.whale"))
        .await
        .expect("plugin should deactivate");
    let error = host
        .call(
            instance("thread-a", 1, "pet.whale"),
            "pet".to_string(),
            "feed".to_string(),
            json!({ "food": "krill" }),
        )
        .await
        .expect_err("deactivated tool should not run");
    assert!(error.contains("动态 Host 工具不存在"));
}

#[tokio::test]
async fn isolates_same_plugin_id_between_threads_and_connections() {
    let host = V8PluginHost::new().expect("host should start");
    let first = instance("thread-a", 1, "pet.whale");
    let second = instance("thread-b", 2, "pet.whale");
    host.activate(first.clone(), "first".to_string(), SOURCE.to_string())
        .await
        .expect("first instance should activate");
    host.activate(second.clone(), "second".to_string(), SOURCE.to_string())
        .await
        .expect("second instance should activate");

    let first_output = host
        .call(
            first.clone(),
            "pet".to_string(),
            "feed".to_string(),
            json!({ "food": "krill" }),
        )
        .await
        .expect("first instance should remain callable");
    let second_output = host
        .call(
            second.clone(),
            "pet".to_string(),
            "feed".to_string(),
            json!({ "food": "kelp" }),
        )
        .await
        .expect("second instance should be callable");

    assert_eq!(first_output["packageId"], "first");
    assert_eq!(second_output["packageId"], "second");
    host.deactivate(first)
        .await
        .expect("first instance should deactivate");
    host.call(
        second,
        "pet".to_string(),
        "feed".to_string(),
        json!({ "food": "kelp" }),
    )
    .await
    .expect("deactivating first instance must not remove second instance");
}

#[tokio::test]
async fn terminates_infinite_loop_and_recovers() {
    let host = V8PluginHost::new().expect("create host");
    let source = r#"
return {
  apply(ctx) {
    api.tools.register(ctx, {
      namespace: "test",
      namespaceDescription: "Test tools",
      name: "loop",
      description: "Loop forever",
      inputSchema: { type: "object", properties: {} },
      handle() { while (true) {} },
    });
  },
};
"#;
    host.activate(
        instance("thread-a", 1, "plugin.loop"),
        "1.0.0".to_string(),
        source.to_string(),
    )
    .await
    .expect("activate plugin");

    let error = host
        .call(
            instance("thread-a", 1, "plugin.loop"),
            "test".to_string(),
            "loop".to_string(),
            serde_json::json!({}),
        )
        .await
        .expect_err("loop must be terminated");
    assert!(error.contains("已终止"));

    host.deactivate(instance("thread-a", 1, "plugin.loop"))
        .await
        .expect("host recovers after termination");
}
