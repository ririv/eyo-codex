use super::*;
use crate::adapters::platform_tools::EmbeddedCommandExecution;
use crate::adapters::platform_tools::EmbeddedCommandObservation;
use crate::adapters::platform_tools::PlatformToolCallback;
use crate::transport::error::RpcBridgeError;

const SCREENSHOT: &str = "data:image/png;base64,dGVzdA==";

struct Screenshot(mpsc::UnboundedSender<Value>);

#[async_trait::async_trait]
impl PlatformToolCallback for Screenshot {
    async fn execute(&self, request_json: String) -> Result<String, RpcBridgeError> {
        let request: Value = serde_json::from_str(&request_json)?;
        assert!(self.0.send(request).is_ok());
        Ok(json!({
            "success": true,
            "contentItems": [{"type":"inputImage","imageUrl":SCREENSHOT}],
        })
        .to_string())
    }

    async fn execute_command(
        &self,
        command: String,
        cwd: String,
        _timeout_ms: Option<u64>,
        observation: Arc<EmbeddedCommandObservation>,
    ) -> Result<String, RpcBridgeError> {
        assert_eq!(observation.execution(), EmbeddedCommandExecution::App);
        assert!(self.0.send(json!({
            "tool": "exec_command", "localExecution": {"cwd": cwd}, "arguments": {"cmd": command}
        })).is_ok());
        let bytes = "来自项目目录".as_bytes();
        observation.send_output(false, bytes[..2].to_vec());
        observation.send_output(false, bytes[2..].to_vec());
        Ok(json!({
            "exitCode": 0, "stdout": "来自项目目录", "stderr": "", "truncated": false, "timedOut": false
        }).to_string())
    }
}

async fn platform_tool_test(
    root: &std::path::Path,
    server: &wiremock::MockServer,
    catalog: Value,
    execution: LocalProcessExecution,
) -> anyhow::Result<(
    JsonRpcContext,
    mpsc::UnboundedReceiver<Value>,
    mpsc::UnboundedReceiver<Value>,
)> {
    let (calls, native_calls) = mpsc::unbounded_channel();
    let (ctx, received) = platform_tool_host(
        root,
        server,
        catalog,
        execution,
        Arc::new(Screenshot(calls)),
    )
    .await?;
    Ok((ctx, received, native_calls))
}

async fn platform_tool_host(
    root: &std::path::Path,
    server: &wiremock::MockServer,
    catalog: Value,
    execution: LocalProcessExecution,
    callback: Arc<dyn PlatformToolCallback>,
) -> anyhow::Result<(JsonRpcContext, mpsc::UnboundedReceiver<Value>)> {
    let home = root.join(".codex");
    std::fs::create_dir(&home)?;
    std::fs::write(
        home.join("config.toml"),
        format!(
            "model = \"gpt-5.1\"\nmodel_provider = \"platform_test\"\n\
        [model_providers.platform_test]\nname = \"Platform Test\"\nbase_url = \"{}/v1\"\n\
        wire_api = \"responses\"\nrequires_openai_auth = false\n",
            server.uri(),
        ),
    )?;
    let parts = timeout(
        Duration::from_secs(30),
        build_global_state_parts(home.clone(), None, None, None, execution),
    )
    .await??;
    let state = parts.jsonrpc_state.clone();
    state
        .platform_tools
        .attach(&state.client_tools, &catalog.to_string(), callback)?;
    let ctx = JsonRpcContext {
        rt_handle: tokio::runtime::Handle::current(),
        config: parts.config,
        state_db: parts.state_db,
        thread_store: parts.thread_store,
        thread_manager: parts.thread_manager,
        auth_manager: parts.auth_manager,
        env_vars: Arc::new(Mutex::new(parts.env_vars)),
        instances: parts.instances,
        codex_home: home,
        jsonrpc_state: state.clone(),
    };
    let (events, received) = mpsc::unbounded_channel();
    state
        .hub()
        .set_listener_for_connection(0, Arc::new(Events(events)));
    let initialized = host_rpc(
        &ctx,
        1,
        "initialize",
        json!({
            "clientInfo":{"name":"platform_tool_test","version":"1"},
            "capabilities":{"experimentalApi":true}
        }),
    )
    .await?;
    assert!(initialized.get("result").is_some(), "{initialized}");
    Ok((ctx, received))
}

#[test]
fn platform_contributor_invokes_native_tool_and_persists_its_image() -> anyhow::Result<()> {
    run_host_test(check_native_tool_image())
}

async fn check_native_tool_image() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let server = start_mock_server().await;
    let (ctx, mut received, mut native_calls) = platform_tool_test(root.path(), &server, json!([{
        "scope": "anyEnvironment",
        "tools": [{
           "type": "namespace", "name": "android_screen", "description": "Physical screen",
           "tools": [{"type":"function","name":"screenshot","description":"Capture frame",
                      "inputSchema":{"type":"object","properties":{},"additionalProperties":false}}],
        }],
    }]), LocalProcessExecution::Enabled).await?;
    let model = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_response_created("platform-1"),
                ev_function_call_with_namespace(
                    "screen-call",
                    "android_screen",
                    "screenshot",
                    "{}",
                ),
                ev_completed("platform-1"),
            ]),
            sse(vec![
                ev_response_created("platform-2"),
                ev_assistant_message("platform-result", "已截图。"),
                ev_completed("platform-2"),
            ]),
        ],
    )
    .await;
    let opened = host_rpc(&ctx, 2, "thread/start", json!({"historyMode":"paginated"})).await?;
    let thread = opened["result"]["thread"]["id"]
        .as_str()
        .expect("应创建会话");
    let started = host_rpc(
        &ctx,
        3,
        "turn/start",
        json!({
            "threadId":thread,"input":[{"type":"text","text":"截图"}]
        }),
    )
    .await?;
    let turn = started["result"]["turn"]["id"]
        .as_str()
        .expect("应开始轮次");

    let mut tool_events = vec![];
    timeout(Duration::from_secs(20), async {
        loop {
            let value = received.recv().await.expect("应收到会话事件");
            assert_ne!(value["method"], "item/tool/call");
            if value["params"]["item"]["id"] == "screen-call" {
                tool_events.push(value.clone());
            }
            if value["method"] == "turn/completed" {
                break;
            }
        }
    })
    .await?;
    assert_eq!(
        native_calls.try_recv()?,
        json!({
            "threadId":thread, "turnId":turn, "callId":"screen-call",
            "namespace":"android_screen", "tool":"screenshot", "arguments":{},
        })
    );
    assert!(native_calls.try_recv().is_err());
    assert_eq!(tool_events.len(), 2, "{tool_events:?}");
    assert_eq!(tool_events[0]["method"], "item/started");
    assert_eq!(tool_events[1]["method"], "item/completed");
    assert_eq!(tool_events[0]["params"]["item"]["type"], "clientToolCall");
    assert_eq!(tool_events[1]["params"]["item"]["type"], "clientToolCall");
    assert_eq!(
        tool_events[1]["params"]["item"]["contentItems"][0]["imageUrl"],
        SCREENSHOT
    );
    assert_eq!(model.requests().len(), 2);
    let saved = host_rpc(
        &ctx,
        4,
        "thread/items/list",
        json!({
            "threadId":thread, "turnId":turn, "limit":20,
        }),
    )
    .await?;
    let items = saved["result"]["data"].as_array().expect("应读取分页条目");
    let screenshot = items
        .iter()
        .map(|entry| &entry["item"])
        .find(|item| item["id"] == "screen-call")
        .expect("应保留截图条目");
    assert_eq!(screenshot["type"], "clientToolCall");
    assert_eq!(screenshot["contentItems"][0]["imageUrl"], SCREENSHOT);
    ctx.jsonrpc_state.upstream.disconnect(0).await;
    Ok(())
}

#[test]
fn embedded_execution_uses_the_selected_project_without_a_permission_switch() -> anyhow::Result<()>
{
    run_host_test(check_embedded_project())
}

async fn check_embedded_project() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let cwd = root.path().canonicalize()?.join("project");
    std::fs::create_dir_all(&cwd)?;
    let server = start_mock_server().await;
    let (ctx, mut events, mut native_calls) = platform_tool_test(
        root.path(),
        &server,
        json!([{
            "scope": "localWorkingDirectory",
            "tools": [{"type":"function","name":"workspace_probe","description":"Run a native tool",
                       "inputSchema":{"type":"object","properties":{}}}],
        }]),
        LocalProcessExecution::Disabled,
    )
    .await?;
    let model = mount_sse_sequence(
        &server,
        [
            ("exec_command", r#"{"cmd":"cat marker.txt"}"#),
            ("workspace_probe", "{}"),
        ]
        .into_iter()
        .flat_map(|(name, args)| {
            let first = format!("{name}-request");
            let second = format!("{name}-response");
            [
                sse(vec![
                    ev_response_created(&first),
                    ev_function_call(name, name, args),
                    ev_completed(&first),
                ]),
                sse(vec![
                    ev_response_created(&second),
                    ev_assistant_message(name, "完成。"),
                    ev_completed(&second),
                ]),
            ]
        })
        .collect(),
    )
    .await;

    let project = host_rpc(
        &ctx,
        5,
        "project/create",
        json!({
            "name":"已选项目","idempotencyKey":"native-execution-project",
            "roots":[{"path":cwd}],
            "metadata":{"infinity.environmentId":"local","infinity.defaultRoot":cwd}
        }),
    )
    .await?;
    let project_id = project["result"]["project"]["id"]
        .as_str()
        .expect("应创建项目");
    let started = host_rpc(
        &ctx,
        2,
        "thread/start",
        json!({"projectId":project_id,"permissions":":workspace","approvalPolicy":"on-request"}),
    )
    .await?;
    let thread = started["result"]["thread"]["id"]
        .as_str()
        .expect("应创建项目会话");
    for tool in ["exec_command", "workspace_probe"] {
        let turn = host_rpc(
            &ctx,
            3,
            "turn/start",
            json!({
                "threadId":thread,"input":[{"type":"text","text":"运行本机工具"}],
            }),
        )
        .await?;
        assert!(turn.get("result").is_some(), "{turn}");
        if tool == "exec_command" {
            let delta = event(&mut events, "item/commandExecution/outputDelta").await;
            assert_eq!(delta["params"]["itemId"], "exec_command");
            assert_eq!(delta["params"]["delta"], "来自项目目录");
        }
        event(&mut events, "turn/completed").await;
        let request = native_calls.try_recv()?;
        assert_eq!(request["tool"], tool);
        assert_eq!(request["localExecution"], json!({"cwd": cwd}));
        if tool == "workspace_probe" {
            assert_eq!(request["turnId"], turn["result"]["turn"]["id"]);
        }
    }
    let requests = model.requests();
    let body = requests[0].body_json();
    let tool = body["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|tool| tool["name"] == "exec_command"))
        .expect("应公开内嵌命令");
    let fields = &tool["parameters"]["properties"];
    let profiles = fields["execution"]["oneOf"]
        .as_array()
        .expect("应公开执行方式");
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0]["properties"]["type"]["enum"], json!(["app"]));
    assert!(profiles[0]["properties"].get("timeout_ms").is_none());
    assert!(fields.get("timeout_ms").is_none());
    let tools = body["tools"].to_string();
    assert!(tools.contains("\"exec_command\""), "{tools}");
    assert!(
        !tools.contains("\"run_command\"") && !tools.contains("\"write_stdin\""),
        "{tools}"
    );
    assert!(
        requests[1]
            .function_call_output_text("exec_command")
            .unwrap()
            .contains("来自项目目录")
    );
    ctx.jsonrpc_state.upstream.disconnect(0).await;
    Ok(())
}

struct ParallelWorkers(tokio::sync::Barrier);

#[async_trait::async_trait]
impl PlatformToolCallback for ParallelWorkers {
    async fn execute(&self, _request_json: String) -> Result<String, RpcBridgeError> {
        Err(RpcBridgeError::Internal("未预期的平台工具".into()))
    }

    async fn execute_command(
        &self,
        command: String,
        _cwd: String,
        timeout_ms: Option<u64>,
        observation: Arc<EmbeddedCommandObservation>,
    ) -> Result<String, RpcBridgeError> {
        let (expected_execution, expected_timeout) = match command.as_str() {
            "echo first" => (EmbeddedCommandExecution::Worker, None),
            "echo second" => (EmbeddedCommandExecution::Worker, Some(10_000)),
            "echo app" => (EmbeddedCommandExecution::App, None),
            _ => panic!("未预期的命令：{command}"),
        };
        assert_eq!(observation.execution(), expected_execution);
        assert_eq!(timeout_ms, expected_timeout);
        observation.send_output(false, command.as_bytes().to_vec());
        timeout(Duration::from_secs(5), self.0.wait())
            .await
            .map_err(|_| RpcBridgeError::Internal("同轮调用未同时进入平台".into()))?;
        let timed_out = expected_timeout.is_some();
        Ok(json!({
            "exitCode": if timed_out { 124 } else { 0 },
            "stdout": command, "stderr": "", "truncated": false, "timedOut": timed_out
        })
        .to_string())
    }
}

#[test]
fn embedded_execution_profiles_keep_worker_parallelism_and_validate_timeouts() -> anyhow::Result<()>
{
    run_host_test(check_worker_overlap())
}

async fn check_worker_overlap() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let server = start_mock_server().await;
    let (ctx, mut events) = platform_tool_host(
        root.path(),
        &server,
        json!([]),
        LocalProcessExecution::EmbeddedWorkers,
        Arc::new(ParallelWorkers(tokio::sync::Barrier::new(3))),
    )
    .await?;
    let model = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_response_created("workers-1"),
                ev_function_call("shell-a", "exec_command", r#"{"cmd":"echo first"}"#),
                ev_function_call(
                    "shell-b",
                    "exec_command",
                    r#"{"cmd":"echo second","execution":{"type":"worker","timeout_ms":10000}}"#,
                ),
                ev_function_call(
                    "shell-app",
                    "exec_command",
                    r#"{"cmd":"echo app","execution":{"type":"app"}}"#,
                ),
                ev_function_call(
                    "app-timeout",
                    "exec_command",
                    r#"{"cmd":"echo must-not-run","execution":{"type":"app","timeout_ms":10000}}"#,
                ),
                ev_function_call(
                    "top-level-timeout",
                    "exec_command",
                    r#"{"cmd":"echo must-not-run","timeout_ms":10000}"#,
                ),
                ev_completed("workers-1"),
            ]),
            sse(vec![
                ev_response_created("workers-2"),
                ev_assistant_message("workers-result", "完成。"),
                ev_completed("workers-2"),
            ]),
        ],
    )
    .await;
    let opened = host_rpc(&ctx, 2, "thread/start", json!({"model":"gpt-5.5"})).await?;
    let thread = opened["result"]["thread"]["id"]
        .as_str()
        .expect("应创建本机会话");
    let turn = host_rpc(
        &ctx,
        3,
        "turn/start",
        json!({"threadId":thread,"input":[{"type":"text","text":"执行独立任务"}]}),
    )
    .await?;
    assert!(turn.get("result").is_some(), "{turn}");
    let completed = event(&mut events, "turn/completed").await;
    assert_eq!(completed["params"]["turn"]["status"], "completed");
    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    let body = requests[0].body_json();
    let tool = body["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|tool| tool["name"] == "exec_command"))
        .expect("应公开内嵌命令");
    let fields = &tool["parameters"]["properties"];
    let profiles = fields["execution"]["oneOf"]
        .as_array()
        .expect("应公开执行方式");
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[0]["properties"]["type"]["enum"], json!(["worker"]));
    assert_eq!(profiles[0]["properties"]["timeout_ms"]["type"], "integer");
    assert_eq!(profiles[1]["properties"]["type"]["enum"], json!(["app"]));
    assert!(profiles[1]["properties"].get("timeout_ms").is_none());
    assert!(fields.get("timeout_ms").is_none());
    for (id, expected) in [
        ("shell-a", "echo first"),
        ("shell-b", "echo second"),
        ("shell-app", "echo app"),
    ] {
        let (text, _) = requests[1]
            .function_call_output_content_and_success(id)
            .unwrap();
        let text = text.expect("模型应收到工具结果");
        assert!(text.contains(expected), "{id}: {text}");
        if id == "shell-b" {
            assert!(text.contains("命令已超时并终止"), "{text}");
        }
    }
    for id in ["app-timeout", "top-level-timeout"] {
        let (rejection, _) = requests[1]
            .function_call_output_content_and_success(id)
            .unwrap();
        let rejection = rejection.expect("模型应收到超时配置错误");
        assert!(rejection.contains("timeout_ms"), "{rejection}");
    }
    ctx.jsonrpc_state.upstream.disconnect(0).await;
    Ok(())
}
