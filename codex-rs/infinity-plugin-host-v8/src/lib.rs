use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use codex_code_mode_runtime::V8JitMode;
use infinity_plugin_host_api::HostRunner;
use infinity_plugin_host_api::PluginHostTool;
use infinity_plugin_host_api::PluginInstanceId;
use serde_json::Value as JsonValue;
use tokio::sync::oneshot;

use async_trait::async_trait;

#[derive(Clone, Debug)]
pub struct V8PluginHost {
    command_tx: mpsc::Sender<Command>,
    request_gate: Arc<tokio::sync::Semaphore>,
    terminate_handle: v8::IsolateHandle,
}

#[cfg(not(test))]
const EXECUTION_TIMEOUT: Duration = Duration::from_secs(10);

#[cfg(test)]
const EXECUTION_TIMEOUT: Duration = Duration::from_millis(250);

enum Command {
    Validate {
        source: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Activate {
        instance_id: PluginInstanceId,
        package_id: String,
        source: String,
        reply: oneshot::Sender<Result<Vec<PluginHostTool>, String>>,
    },
    Call {
        instance_id: PluginInstanceId,
        namespace: String,
        tool: String,
        arguments: JsonValue,
        reply: oneshot::Sender<Result<JsonValue, String>>,
    },
    Deactivate {
        instance_id: PluginInstanceId,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Reset {
        reply: oneshot::Sender<Result<(), String>>,
    },
}

impl V8PluginHost {
    pub fn new() -> Result<Self, String> {
        codex_code_mode_runtime::initialize_v8(V8JitMode::Enabled)?;
        let (command_tx, command_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("infinity-plugin-v8".to_string())
            .spawn(move || run_actor(command_rx, ready_tx))
            .map_err(|error| format!("无法启动动态插件 V8 线程：{error}"))?;
        let terminate_handle = ready_rx
            .recv()
            .map_err(|_| "动态插件 V8 线程在初始化时退出".to_string())??;
        Ok(Self {
            command_tx,
            request_gate: Arc::new(tokio::sync::Semaphore::new(1)),
            terminate_handle,
        })
    }
}

#[async_trait]
impl HostRunner for V8PluginHost {
    async fn validate(&self, source: String) -> Result<(), String> {
        self.request(|reply| Command::Validate { source, reply })
            .await
    }

    async fn activate(
        &self,
        instance_id: PluginInstanceId,
        package_id: String,
        source: String,
    ) -> Result<Vec<PluginHostTool>, String> {
        self.request(|reply| Command::Activate {
            instance_id,
            package_id,
            source,
            reply,
        })
        .await
    }

    async fn call(
        &self,
        instance_id: PluginInstanceId,
        namespace: String,
        tool: String,
        arguments: JsonValue,
    ) -> Result<JsonValue, String> {
        self.request(|reply| Command::Call {
            instance_id,
            namespace,
            tool,
            arguments,
            reply,
        })
        .await
    }

    async fn deactivate(&self, instance_id: PluginInstanceId) -> Result<(), String> {
        self.request(|reply| Command::Deactivate { instance_id, reply })
            .await
    }

    async fn reset(&self) -> Result<(), String> {
        self.request(|reply| Command::Reset { reply }).await
    }
}

impl V8PluginHost {
    async fn request<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<Result<T, String>>) -> Command,
    ) -> Result<T, String> {
        let _request_permit = self
            .request_gate
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "动态插件 V8 Host 执行门已关闭".to_string())?;
        let (reply_tx, reply_rx) = oneshot::channel();
        self.command_tx
            .send(command(reply_tx))
            .map_err(|_| "动态插件 V8 Host 已停止".to_string())?;
        match tokio::time::timeout(EXECUTION_TIMEOUT, reply_rx).await {
            Ok(result) => result.map_err(|_| "动态插件 V8 Host 未返回结果".to_string())?,
            Err(_) => {
                let _ = self.terminate_handle.terminate_execution();
                Err(format!(
                    "动态插件 V8 执行超过 {} 秒，已终止",
                    EXECUTION_TIMEOUT.as_secs_f32()
                ))
            }
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ToolKey {
    instance_id: PluginInstanceId,
    namespace: String,
    name: String,
}

struct RegisteredTool {
    metadata: PluginHostTool,
    handler: v8::Global<v8::Function>,
}

#[derive(Default)]
struct RuntimeState {
    activating_instance_id: Option<PluginInstanceId>,
    tools: HashMap<ToolKey, RegisteredTool>,
    plugin_tools: HashMap<PluginInstanceId, Vec<ToolKey>>,
    disposers: HashMap<PluginInstanceId, v8::Global<v8::Function>>,
}

fn run_actor(
    command_rx: mpsc::Receiver<Command>,
    ready_tx: mpsc::SyncSender<Result<v8::IsolateHandle, String>>,
) {
    let isolate = &mut v8::Isolate::new(v8::CreateParams::default());
    let terminate_handle = isolate.thread_safe_handle();
    isolate.set_slot(RuntimeState::default());
    let context = {
        v8::scope!(let scope, isolate);
        v8::Global::new(scope, v8::Context::new(scope, Default::default()))
    };
    let _ = ready_tx.send(Ok(terminate_handle));

    for command in command_rx {
        {
            v8::scope!(let scope, isolate);
            let local_context = v8::Local::new(scope, &context);
            let scope = &mut v8::ContextScope::new(scope, local_context);
            match command {
                Command::Validate { source, reply } => {
                    let _ = reply.send(validate_source(scope, &source));
                }
                Command::Activate {
                    instance_id,
                    package_id,
                    source,
                    reply,
                } => {
                    let _ = reply.send(activate_plugin(scope, &instance_id, &package_id, &source));
                }
                Command::Call {
                    instance_id,
                    namespace,
                    tool,
                    arguments,
                    reply,
                } => {
                    let _ = reply.send(call_tool(
                        scope,
                        &ToolKey {
                            instance_id,
                            namespace,
                            name: tool,
                        },
                        &arguments,
                    ));
                }
                Command::Deactivate { instance_id, reply } => {
                    let _ = reply.send(deactivate_plugin(scope, &instance_id));
                }
                Command::Reset { reply } => {
                    let _ = reply.send(reset_plugins(scope));
                }
            }
        }
        let _ = isolate.cancel_terminate_execution();
    }
}

fn validate_source(scope: &mut v8::PinScope<'_, '_>, source: &str) -> Result<(), String> {
    compile_factory(scope, source).map(|_| ())
}

fn activate_plugin(
    scope: &mut v8::PinScope<'_, '_>,
    instance_id: &PluginInstanceId,
    package_id: &str,
    source: &str,
) -> Result<Vec<PluginHostTool>, String> {
    deactivate_plugin(scope, instance_id)?;
    let factory = compile_factory(scope, source)?;
    let api = build_api(scope, instance_id, package_id)?;
    set_activating_plugin(scope, Some(instance_id.clone()))?;
    let result = call_function(scope, factory, &[api.into()])
        .and_then(|activation| read_function(scope, activation, "apply"))
        .and_then(|apply| {
            let context = v8::Object::new(scope);
            call_function(scope, apply, &[context.into()])
        });
    set_activating_plugin(scope, None)?;

    let apply_result = match result {
        Ok(value) => value,
        Err(error) => {
            remove_plugin_tools(scope, instance_id);
            return Err(error);
        }
    };
    if apply_result.is_function() {
        let disposer = v8::Local::<v8::Function>::try_from(apply_result)
            .map_err(|_| "无法读取动态 Host 插件清理函数".to_string())?;
        let disposer = v8::Global::new(scope, disposer);
        scope
            .get_slot_mut::<RuntimeState>()
            .ok_or_else(|| "动态插件 V8 状态不可用".to_string())?
            .disposers
            .insert(instance_id.clone(), disposer);
    }
    plugin_tools(scope, instance_id)
}

fn deactivate_plugin(
    scope: &mut v8::PinScope<'_, '_>,
    instance_id: &PluginInstanceId,
) -> Result<(), String> {
    let disposer = scope
        .get_slot_mut::<RuntimeState>()
        .ok_or_else(|| "动态插件 V8 状态不可用".to_string())?
        .disposers
        .remove(instance_id);
    if let Some(disposer) = disposer {
        let disposer = v8::Local::new(scope, &disposer);
        call_function(scope, disposer, &[])?;
    }
    remove_plugin_tools(scope, instance_id);
    Ok(())
}

fn reset_plugins(scope: &mut v8::PinScope<'_, '_>) -> Result<(), String> {
    let state = scope
        .get_slot::<RuntimeState>()
        .ok_or_else(|| "动态插件 V8 状态不可用".to_string())?;
    let instance_ids = state
        .plugin_tools
        .keys()
        .chain(state.disposers.keys())
        .cloned()
        .collect::<std::collections::HashSet<_>>();
    for instance_id in instance_ids {
        deactivate_plugin(scope, &instance_id)?;
    }
    Ok(())
}

fn remove_plugin_tools(scope: &mut v8::PinScope<'_, '_>, instance_id: &PluginInstanceId) {
    let Some(state) = scope.get_slot_mut::<RuntimeState>() else {
        return;
    };
    let keys = state.plugin_tools.remove(instance_id).unwrap_or_default();
    for key in keys {
        state.tools.remove(&key);
    }
}

fn plugin_tools(
    scope: &mut v8::PinScope<'_, '_>,
    instance_id: &PluginInstanceId,
) -> Result<Vec<PluginHostTool>, String> {
    let state = scope
        .get_slot::<RuntimeState>()
        .ok_or_else(|| "动态插件 V8 状态不可用".to_string())?;
    Ok(state
        .plugin_tools
        .get(instance_id)
        .into_iter()
        .flatten()
        .filter_map(|key| state.tools.get(key))
        .map(|tool| tool.metadata.clone())
        .collect())
}

fn call_tool(
    scope: &mut v8::PinScope<'_, '_>,
    key: &ToolKey,
    arguments: &JsonValue,
) -> Result<JsonValue, String> {
    let handler = scope
        .get_slot::<RuntimeState>()
        .and_then(|state| state.tools.get(key))
        .map(|tool| tool.handler.clone())
        .ok_or_else(|| {
            format!(
                "动态 Host 工具不存在：{}.{} ({})",
                key.namespace, key.name, key.instance_id.plugin_id
            )
        })?;
    let handler = v8::Local::new(scope, &handler);
    let arguments = json_to_v8(scope, arguments)?;
    let result = call_function(scope, handler, &[arguments])?;
    v8_to_json(scope, result)
}

fn compile_factory<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: &str,
) -> Result<v8::Local<'s, v8::Function>, String> {
    let wrapped = format!("(function(api){{\"use strict\";\n{source}\n}})");
    let tc = std::pin::pin!(v8::TryCatch::new(scope));
    let mut tc = tc.init();
    let source =
        v8::String::new(&tc, &wrapped).ok_or_else(|| "无法分配动态插件源码".to_string())?;
    let script = v8::Script::compile(&tc, source, None).ok_or_else(|| {
        tc.exception()
            .map(|exception| value_error_text(&mut tc, exception))
            .unwrap_or_else(|| "动态 Host 插件编译失败".to_string())
    })?;
    let value = script.run(&tc).ok_or_else(|| {
        tc.exception()
            .map(|exception| value_error_text(&mut tc, exception))
            .unwrap_or_else(|| "动态 Host 插件求值失败".to_string())
    })?;
    v8::Local::<v8::Function>::try_from(value).map_err(|_| "动态 Host 插件入口不是函数".to_string())
}

fn build_api<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    instance_id: &PluginInstanceId,
    package_id: &str,
) -> Result<v8::Local<'s, v8::Object>, String> {
    let api = v8::Object::new(scope);
    set_string(scope, api, "pluginId", &instance_id.plugin_id)?;
    set_string(scope, api, "packageId", package_id)?;
    let tools = v8::Object::new(scope);
    let register = v8::FunctionTemplate::new(scope, register_tool_callback)
        .get_function(scope)
        .ok_or_else(|| "无法创建动态 Host 工具注册函数".to_string())?;
    set_value(scope, tools, "register", register.into())?;
    set_value(scope, api, "tools", tools.into())?;
    Ok(api)
}

fn register_tool_callback(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments,
    mut retval: v8::ReturnValue<v8::Value>,
) {
    let registration = v8::Global::new(scope, args.get(1));
    let result = capture_tool_registration(scope, &registration);
    match result {
        Ok(()) => retval.set(v8::undefined(scope).into()),
        Err(error) => throw_error(scope, &error),
    }
}

fn capture_tool_registration<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    registration: &v8::Global<v8::Value>,
) -> Result<(), String> {
    let registration = v8::Local::new(scope, registration);
    let registration = v8::Local::<v8::Object>::try_from(registration)
        .map_err(|_| "动态 Host 工具注册参数必须是对象".to_string())?;
    let instance_id = scope
        .get_slot::<RuntimeState>()
        .and_then(|state| state.activating_instance_id.clone())
        .ok_or_else(|| "动态 Host 工具只能在插件激活阶段注册".to_string())?;
    let metadata = PluginHostTool {
        namespace: required_string(scope, registration, "namespace")?,
        namespace_description: required_string(scope, registration, "namespaceDescription")?,
        name: required_string(scope, registration, "name")?,
        description: required_string(scope, registration, "description")?,
        input_schema: required_json(scope, registration, "inputSchema")?,
        defer_loading: optional_bool(scope, registration, "deferLoading")?.unwrap_or(false),
    };
    let handler = required_function(scope, registration, "handle")?;
    let key = ToolKey {
        instance_id: instance_id.clone(),
        namespace: metadata.namespace.clone(),
        name: metadata.name.clone(),
    };
    let handler = v8::Global::new(scope, handler);
    let state = scope
        .get_slot_mut::<RuntimeState>()
        .ok_or_else(|| "动态插件 V8 状态不可用".to_string())?;
    if state.tools.contains_key(&key) {
        return Err(format!(
            "动态 Host 工具重复：{}.{}",
            metadata.namespace, metadata.name
        ));
    }
    state
        .plugin_tools
        .entry(instance_id)
        .or_default()
        .push(key.clone());
    state
        .tools
        .insert(key, RegisteredTool { metadata, handler });
    Ok(())
}

fn set_activating_plugin(
    scope: &mut v8::PinScope<'_, '_>,
    instance_id: Option<PluginInstanceId>,
) -> Result<(), String> {
    scope
        .get_slot_mut::<RuntimeState>()
        .ok_or_else(|| "动态插件 V8 状态不可用".to_string())?
        .activating_instance_id = instance_id;
    Ok(())
}

fn call_function<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    function: v8::Local<'s, v8::Function>,
    arguments: &[v8::Local<'s, v8::Value>],
) -> Result<v8::Local<'s, v8::Value>, String> {
    let tc = std::pin::pin!(v8::TryCatch::new(scope));
    let mut tc = tc.init();
    let receiver = v8::undefined(&tc).into();
    let value = function.call(&tc, receiver, arguments).ok_or_else(|| {
        tc.exception()
            .map(|exception| value_error_text(&mut tc, exception))
            .unwrap_or_else(|| "动态 Host 插件调用失败".to_string())
    })?;
    tc.perform_microtask_checkpoint();
    if !value.is_promise() {
        return Ok(value);
    }
    let promise = v8::Local::<v8::Promise>::try_from(value)
        .map_err(|_| "无法读取动态 Host 插件 Promise".to_string())?;
    match promise.state() {
        v8::PromiseState::Fulfilled => Ok(promise.result(&tc)),
        v8::PromiseState::Rejected => {
            let result = promise.result(&tc);
            Err(value_error_text(&mut tc, result))
        }
        v8::PromiseState::Pending => Err(
            "动态 Host 插件返回了尚未完成的 Promise；当前 Host API 尚未提供异步 I/O".to_string(),
        ),
    }
}

fn read_function<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Value>,
    key: &str,
) -> Result<v8::Local<'s, v8::Function>, String> {
    let object = v8::Local::<v8::Object>::try_from(object)
        .map_err(|_| "动态 Host 插件必须返回对象".to_string())?;
    required_function(scope, object, key)
}

fn required_function<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    key: &str,
) -> Result<v8::Local<'s, v8::Function>, String> {
    let value = get_value(scope, object, key)?;
    v8::Local::<v8::Function>::try_from(value)
        .map_err(|_| format!("动态 Host 插件字段 `{key}` 必须是函数"))
}

fn required_string<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    key: &str,
) -> Result<String, String> {
    let value = get_value(scope, object, key)?;
    if !value.is_string() {
        return Err(format!("动态 Host 插件字段 `{key}` 必须是字符串"));
    }
    Ok(value.to_rust_string_lossy(scope))
}

fn required_json<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    key: &str,
) -> Result<JsonValue, String> {
    let value = get_value(scope, object, key)?;
    v8_to_json(scope, value)
}

fn optional_bool<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    key: &str,
) -> Result<Option<bool>, String> {
    let value = get_value(scope, object, key)?;
    if value.is_undefined() {
        return Ok(None);
    }
    if !value.is_boolean() {
        return Err(format!("动态 Host 插件字段 `{key}` 必须是布尔值"));
    }
    Ok(Some(value.boolean_value(scope)))
}

fn get_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    key: &str,
) -> Result<v8::Local<'s, v8::Value>, String> {
    let key = v8::String::new(scope, key).ok_or_else(|| "无法分配属性名".to_string())?;
    object
        .get(scope, key.into())
        .ok_or_else(|| "无法读取动态 Host 插件字段".to_string())
}

fn set_string(
    scope: &mut v8::PinScope<'_, '_>,
    object: v8::Local<'_, v8::Object>,
    key: &str,
    value: &str,
) -> Result<(), String> {
    let value = v8::String::new(scope, value).ok_or_else(|| "无法分配字符串".to_string())?;
    set_value(scope, object, key, value.into())
}

fn set_value(
    scope: &mut v8::PinScope<'_, '_>,
    object: v8::Local<'_, v8::Object>,
    key: &str,
    value: v8::Local<'_, v8::Value>,
) -> Result<(), String> {
    let key = v8::String::new(scope, key).ok_or_else(|| "无法分配属性名".to_string())?;
    if object.set(scope, key.into(), value) == Some(true) {
        Ok(())
    } else {
        Err("无法设置动态 Host 插件字段".to_string())
    }
}

fn json_to_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: &JsonValue,
) -> Result<v8::Local<'s, v8::Value>, String> {
    let json = serde_json::to_string(value)
        .map_err(|error| format!("无法序列化动态 Host 工具参数：{error}"))?;
    let json = v8::String::new(scope, &json).ok_or_else(|| "无法分配 JSON".to_string())?;
    v8::json::parse(scope, json).ok_or_else(|| "无法解析动态 Host 工具参数".to_string())
}

fn v8_to_json(
    scope: &mut v8::PinScope<'_, '_>,
    value: v8::Local<'_, v8::Value>,
) -> Result<JsonValue, String> {
    if value.is_undefined() {
        return Ok(JsonValue::Null);
    }
    let stringified = v8::json::stringify(scope, value)
        .ok_or_else(|| "动态 Host 工具返回值必须可序列化为 JSON".to_string())?;
    serde_json::from_str(&stringified.to_rust_string_lossy(scope))
        .map_err(|error| format!("无法解析动态 Host 工具返回值：{error}"))
}

fn value_error_text(scope: &mut v8::PinScope<'_, '_>, value: v8::Local<'_, v8::Value>) -> String {
    if value.is_object()
        && let Ok(object) = v8::Local::<v8::Object>::try_from(value)
        && let Some(key) = v8::String::new(scope, "stack")
        && let Some(stack) = object.get(scope, key.into())
        && stack.is_string()
    {
        return stack.to_rust_string_lossy(scope);
    }
    value.to_rust_string_lossy(scope)
}

fn throw_error(scope: &mut v8::PinScope<'_, '_>, message: &str) {
    if let Some(message) = v8::String::new(scope, message) {
        scope.throw_exception(message.into());
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
