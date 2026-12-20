//! 经真实上游 MessageProcessor 回归宿主接线；不调用停用的 handler。

use super::*;
use crate::transport::jsonrpc_v2::{JsonRpcContext, JsonRpcEventListener};
use base64::Engine;
use codex_app_server_protocol::{JSONRPCMessage, JSONRPCRequest, RequestId};
use codex_protocol::ThreadId;
use core_test_support::responses::{
    ev_assistant_message, ev_completed, ev_function_call, ev_function_call_with_namespace,
    ev_reasoning_item, ev_response_created, mount_sse_sequence, sse, start_mock_server,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Duration, timeout};

#[path = "upstream_runtime_tests/conversation_relay.rs"]
mod conversation_relay;
#[path = "upstream_runtime_tests/app_ui_tools.rs"]
mod app_ui_tools;
#[path = "upstream_runtime_tests/deepseek_search.rs"]
mod deepseek_search;
#[path = "upstream_runtime_tests/platform_tools.rs"]
mod platform_tools;
#[path = "upstream_runtime_tests/mcp_reload.rs"]
mod mcp_reload;
#[path = "upstream_runtime_tests/local_environment.rs"]
mod local_environment;
#[path = "upstream_runtime_tests/plugin_marketplace.rs"]
mod plugin_marketplace;

fn run_host_test(test: impl Future<Output = anyhow::Result<()>>) -> anyhow::Result<()> {
    // 宿主启动会写入进程级 CODEX_HOME；同一测试进程内不能并行运行不同的宿主。
    static HOST: Mutex<()> = Mutex::new(());
    let _host = HOST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // 使用与生产宿主相同的 worker 栈空间。
    build_runtime()?.block_on(test)
}

struct Events(mpsc::UnboundedSender<Value>);

#[cfg(target_os = "android")]
struct TestDiscovery;

#[cfg(target_os = "android")]
impl infinity_execution_environments::PlatformDiscovery for TestDiscovery {
    fn discover(&self) -> Result<Vec<infinity_execution_environments::ProviderCandidate>, String> {
        Ok(vec![infinity_execution_environments::ProviderCandidate {
            id: "local:termux".to_owned(),
            environment_id: "local:termux".to_owned(),
            display_name: "Termux".to_owned(),
        }])
    }
}

fn write_chatgpt_auth(home: &std::path::Path, plan: &str, expires_at: i64) -> anyhow::Result<()> {
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        json!({
            "exp": expires_at,
            "https://api.openai.com/auth": {
                "chatgpt_plan_type": plan,
                "chatgpt_user_id": "test-user",
                "chatgpt_account_id": "test-account"
            }
        })
        .to_string(),
    );
    let token = format!("e30.{payload}.test-signature");
    std::fs::write(
        home.join("auth.json"),
        json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "id_token": token,
                "access_token": token,
                "refresh_token": "test-expired-refresh-token",
                "account_id": "test-account"
            },
            "last_refresh": "2020-01-01T00:00:00Z"
        })
        .to_string(),
    )?;
    Ok(())
}

struct RefreshEndpointRestore(Option<std::ffi::OsString>);

impl Drop for RefreshEndpointRestore {
    fn drop(&mut self) {
        // 测试进程中的认证地址覆盖不能泄漏给其它回归。
        unsafe {
            match &self.0 {
                Some(value) => std::env::set_var("CODEX_REFRESH_TOKEN_URL_OVERRIDE", value),
                None => std::env::remove_var("CODEX_REFRESH_TOKEN_URL_OVERRIDE"),
            }
        }
    }
}

async fn check_cloud_auth_boundaries(
    root: &std::path::Path,
    server: &wiremock::MockServer,
) -> anyhow::Result<()> {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(403))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/backend-api/wham/config/bundle"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "config_toml": null, "requirements_toml": null
        })))
        .mount(server)
        .await;

    for plan in ["prolite", "enterprise", "unknown-plan"] {
        let home = root.join(plan);
        std::fs::create_dir_all(&home)?;
        write_chatgpt_auth(&home, plan, 1)?;
        std::fs::write(
            home.join("config.toml"),
            format!(
                "chatgpt_base_url = \"{}/backend-api/\"\ncli_auth_credentials_store = \"file\"\n",
                server.uri()
            ),
        )?;
        let config = build_config(home.clone()).await?;
        let auth = codex_login::AuthManager::shared_from_config(config.as_ref(), false).await?;
        assert!(auth.auth_cached().is_some(), "合成登录态必须实际加载");
        let before = server.received_requests().await.unwrap().len();
        use codex_app_server::host_hooks::CloudConfigAccount;
        let saved = auth.auth_cached().expect("合成登录态必须实际加载");
        for account in [CloudConfigAccount::Active(auth), CloudConfigAccount::Saved(saved)] {
            let loader = crate::domain::account_policy::cloud_config_bundle_loader(
                account,
                &config,
                Some(format!("{}/backend-api/", server.uri())),
                config.http_client_factory(),
                /*previous*/ None,
            )
            .await;
            timeout(Duration::from_secs(3), loader.get()).await??;
        }
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), before, "{plan} 不应隐式启用 Codex 云托管");
    }
    Ok(())
}
impl JsonRpcEventListener for Events {
    fn on_event(&self, message: String) {
        self.0
            .send(serde_json::from_str(&message).unwrap())
            .unwrap();
    }
}

async fn rpc(state: &JsonRpcState, connection: u64, id: i64, method: &str, params: Value) -> Value {
    let reply = timeout(
        Duration::from_secs(20),
        state.upstream.request(
            connection,
            JSONRPCRequest {
                id: RequestId::Integer(id),
                method: method.into(),
                params: Some(params),
                trace: None,
            },
        ),
    )
    .await
    .unwrap_or_else(|error| panic!("上游请求 {connection}/{id} {method} 挂起：{error}"));
    serde_json::to_value(reply).unwrap()
}

async fn host_rpc(
    ctx: &JsonRpcContext,
    id: i64,
    method: &str,
    params: Value,
) -> anyhow::Result<Value> {
    let request = JSONRPCMessage::Request(JSONRPCRequest {
        id: RequestId::Integer(id),
        method: method.into(),
        params: Some(params),
        trace: None,
    });
    let reply = crate::transport::jsonrpc_v2::handle_jsonrpc_to_payload(
        ctx,
        &serde_json::to_string(&request)?,
    )
    .await?
    .context("宿主请求没有回复")?;
    Ok(serde_json::from_str(&reply)?)
}

async fn event(rx: &mut mpsc::UnboundedReceiver<Value>, method: &str) -> Value {
    timeout(Duration::from_secs(20), async {
        loop {
            let value = rx.recv().await.unwrap();
            if value["method"] == method {
                return value;
            }
        }
    })
    .await
    .expect("应收到上游事件")
}

fn write_test_catalog(
    home: &std::path::Path,
    model: codex_protocol::openai_models::ModelInfo,
) -> anyhow::Result<PathBuf> {
    let path = home.join("model-catalog.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&codex_protocol::openai_models::ModelsResponse { models: vec![model] })?,
    )?;
    Ok(path)
}

async fn start_test_host(
    home: PathBuf,
) -> anyhow::Result<(
    GlobalCoreStateParts,
    JsonRpcContext,
    mpsc::UnboundedReceiver<Value>,
)> {
    start_test_host_with_local_execution(home, LocalProcessExecution::Enabled).await
}

async fn start_test_host_with_local_execution(
    home: PathBuf,
    execution: LocalProcessExecution,
) -> anyhow::Result<(
    GlobalCoreStateParts,
    JsonRpcContext,
    mpsc::UnboundedReceiver<Value>,
)> {
    let parts = timeout(
        Duration::from_secs(30),
        build_global_state_parts(home.clone(), None, None, None, execution),
    )
    .await
    .context("上游宿主启动超时")??;
    let state = &parts.jsonrpc_state;
    #[cfg(target_os = "android")]
    state.execution_catalog.attach_platform(Arc::new(TestDiscovery))?;
    let ctx = JsonRpcContext {
        rt_handle: tokio::runtime::Handle::current(),
        config: parts.config.clone(),
        state_db: parts.state_db.clone(),
        thread_store: parts.thread_store.clone(),
        thread_manager: parts.thread_manager.clone(),
        auth_manager: parts.auth_manager.clone(),
        env_vars: Arc::new(Mutex::new(parts.env_vars.clone())),
        instances: parts.instances.clone(),
        codex_home: home,
        jsonrpc_state: state.clone(),
    };
    let (tx, rx) = mpsc::unbounded_channel();
    state.hub().set_listener_for_connection(0, Arc::new(Events(tx)));
    Ok((parts, ctx, rx))
}

#[test]
fn upstream_runtime_handles_threads_dynamic_tools_and_reload() -> anyhow::Result<()> {
    run_host_test(check_threads_dynamic_tools_and_reload())
}

async fn check_threads_dynamic_tools_and_reload() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path().join(".codex");
    std::fs::create_dir_all(&home)?;
    let server = start_mock_server().await;
    let _refresh_endpoint_restore =
        RefreshEndpointRestore(std::env::var_os("CODEX_REFRESH_TOKEN_URL_OVERRIDE"));
    unsafe {
        std::env::set_var(
            "CODEX_REFRESH_TOKEN_URL_OVERRIDE",
            format!("{}/oauth/token", server.uri()),
        );
    }
    check_cloud_auth_boundaries(root.path(), &server).await?;
    let cloud_probe_requests = server.received_requests().await.unwrap().len();
    write_chatgpt_auth(&home, "enterprise", 1)?;
    // 所有认证探测都指向测试回环服务，不使用真实账号或外部认证服务。
    crate::storage::write_env_vars(
        &home,
        &crate::storage::PersistedEnvVars::try_from(std::collections::BTreeMap::from([(
            "CODEX_REFRESH_TOKEN_URL_OVERRIDE".into(),
            format!("{}/oauth/token", server.uri()),
        )]))?,
    )?;
    let foreign_reasoning =
        ev_reasoning_item("reasoning-one", &["来源提供商推理"], &["provider-one"]);
    let current_reasoning =
        ev_reasoning_item("reasoning-two", &["当前提供商推理"], &["provider-two"]);
    let foreign_encrypted = foreign_reasoning["item"]["encrypted_content"].clone();
    let current_encrypted = current_reasoning["item"]["encrypted_content"].clone();
    let model_requests = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_response_created("response-1"),
                foreign_reasoning,
                ev_function_call_with_namespace("env-current", "execution_environment", "current", "{}"),
                ev_function_call_with_namespace("env-list", "execution_environment", "list", "{}"),
                ev_function_call_with_namespace("call-1", "execution_environment", "client_inventory", "{}"),
                ev_completed("response-1"),
            ]),
            sse(vec![
                ev_response_created("response-2"),
                ev_function_call("question-1", "request_user_input", &json!({"questions":[{"id":"confirm","header":"确认","question":"继续吗？","options":[{"label":"继续","description":"完成测试"},{"label":"停止","description":"结束测试"}]}]}).to_string()),
                ev_completed("response-2"),
            ]),
            sse(vec![
                ev_response_created("response-3"),
                ev_assistant_message("message-3", "done"),
                ev_completed("response-3"),
            ]),
            sse(vec![
                ev_response_created("response-4"),
                current_reasoning,
                ev_assistant_message("message-4", "switched"),
                ev_completed("response-4"),
            ]),
            sse(vec![
                ev_response_created("response-5"),
                ev_assistant_message("message-5", "resumed"),
                ev_completed("response-5"),
            ]),
        ].into_iter().chain(deepseek_search::responses()).collect(),
    )
    .await;
    // priority 必须由模型目录明确声明；空目录不能再作为支持该档位的证据。
    let mut model = codex_models_manager::model_info::model_info_from_slug("gpt-5.1");
    model.service_tiers = vec![codex_protocol::openai_models::ModelServiceTier {
        id: "priority".into(),
        name: "Priority".into(),
        description: "测试模型支持的优先档位".into(),
    }];
    let catalog = write_test_catalog(&home, model)?;
    std::fs::write(
        home.as_path().join("config.toml"),
        format!(
            r#"
model = "gpt-5.1"
model_provider = "test_provider"
chatgpt_base_url = "{}/backend-api/"
cli_auth_credentials_store = "file"
model_catalog_json = "{}"
[model_providers.test_provider]
name = "Test Provider"
base_url = "{}/v1"
wire_api = "responses"
requires_openai_auth = false
 [model_providers.second_provider]
 name = "Second Test Provider"
 base_url = "{}/v1"
 wire_api = "responses"
 requires_openai_auth = false
[model_providers.deepseek]
name = "DeepSeek Test"
base_url = "{}/v1"
wire_api = "responses"
requires_openai_auth = false
"#,
            server.uri(),
            catalog.display(),
            server.uri(),
            server.uri(),
            server.uri()
        ),
    )?;
    let (parts, ctx, mut rx) = start_test_host(home.clone()).await?;
    assert!(root.path().join("workspace").is_dir());
    let state = parts.jsonrpc_state.clone();
    let uninitialized = rpc(&state, 7, 1, "thread/loaded/list", json!({})).await;
    assert!(uninitialized.get("error").is_some(), "{uninitialized}");
    let init = json!({"clientInfo":{"name":"infinity_test","version":"1"},"capabilities":{"experimentalApi":true}});
    for connection in [0, 7] {
        let initialized = rpc(&state, connection, 1, "initialize", init.clone()).await;
        assert!(initialized.get("result").is_some(), "{initialized}");
    }
    let discovery = host_rpc(
        &ctx,
        23,
        "ext/executionEnvironment/platformProviders",
        json!({}),
    )
    .await?;
    #[cfg(target_os = "android")]
    assert_eq!(
        discovery["result"]["providers"][0]["environmentId"],
        "local:termux"
    );
    #[cfg(not(target_os = "android"))]
    assert_eq!(discovery["result"]["availability"], "unsupported");
    let workspace = home.as_path().to_string_lossy();
    let prepared = host_rpc(
        &ctx,
        24,
        "ext/executionEnvironment/prepare",
        json!({"type":"local","workspace":{"type":"path","path":workspace}}),
    )
    .await?;
    assert_eq!(
        prepared["result"],
        json!({
            "type":"ready", "environmentId":"local", "cwd":workspace,
            "runtimeWorkspaceRoots":[workspace],
        })
    );
    let missing = home.as_path().join("deleted-workspace");
    let prepared_missing = host_rpc(
        &ctx,
        25,
        "ext/executionEnvironment/prepare",
        json!({"type":"local","workspace":{"type":"path","path":missing}}),
    )
    .await?;
    assert_eq!(
        prepared_missing["result"],
        json!({"type":"ready","environmentId":"local","cwd":missing,"runtimeWorkspaceRoots":[missing]}),
    );
    let listing = host_rpc(
        &ctx,
        27,
        "ext/executionEnvironment/prepare",
        json!({"type":"local","workspace":{"type":"browse","path":workspace}}),
    )
    .await?;
    assert_eq!(listing["result"]["type"], "directory");
    assert_eq!(listing["result"]["environmentId"], "local");
    assert_eq!(listing["result"]["listing"]["path"], workspace.as_ref());
    assert!(listing["result"]["listing"]["entries"].is_array());
    let missing_listing = host_rpc(
        &ctx,
        28,
        "ext/executionEnvironment/prepare",
        json!({"type":"local","workspace":{"type":"browse","path":missing}}),
    )
    .await?;
    assert_eq!(missing_listing["result"]["type"], "directoryUnavailable");
    assert_eq!(missing_listing["result"]["path"], json!(missing));
    let wrong_provider = host_rpc(
        &ctx,
        26,
        "ext/executionEnvironment/prepare",
        json!({"type":"platformProvider","providerId":"termux","environmentId":"another",
               "workspace":{"type":"default"}}),
    )
    .await?;
    assert_eq!(wrong_provider["result"]["type"], "unavailable");
    let attach_params: codex_app_server_protocol::InitializeParams =
        serde_json::from_value(init.clone())?;
    let attachment = state
        .upstream
        .attach(0, RequestId::Integer(20), attach_params.clone())
        .await;
    let reattachment = state
        .upstream
        .attach(0, RequestId::Integer(21), attach_params.clone())
        .await;
    let attachment = serde_json::to_value(attachment)?;
    let reattachment = serde_json::to_value(reattachment)?;
    assert!(attachment.get("result").is_some(), "{attachment}");
    assert_eq!(attachment["result"], reattachment["result"]);
    let mut changed = attach_params;
    changed.capabilities.as_mut().unwrap().experimental_api = false;
    assert!(matches!(
        state
            .upstream
            .attach(0, RequestId::Integer(22), changed)
            .await,
        JSONRPCMessage::Error(_)
    ));
    let duplicate = rpc(&state, 0, 2, "initialize", init.clone()).await;
    assert!(duplicate.get("error").is_some());
    let (one, two) = tokio::join!(
        rpc(&state, 0, 3, "thread/loaded/list", json!({})),
        rpc(&state, 7, 3, "thread/loaded/list", json!({}))
    );
    assert!(one.get("result").is_some() && two.get("result").is_some());
    state.upstream.disconnect(7).await;

    let mcp_status = rpc(&state, 0, 30, "mcpServerStatus/list", json!({})).await;
    assert!(mcp_status.get("result").is_some(), "{mcp_status}");
    // 无匹配服务也必须先完成正常校验，不能为 MCP 管理刷新过期的模型凭据。
    for (id, method, params) in [
        (
            31,
            "mcpServer/oauth/login",
            json!({"name":"not-configured"}),
        ),
        (
            32,
            "mcpServer/resource/read",
            json!({"server":"not-configured","uri":"test://resource"}),
        ),
    ] {
        let response = rpc(&state, 0, id, method, params).await;
        assert!(
            response["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("not-configured")),
            "应进入 MCP 服务校验，而不是参数／路由错误：{response}"
        );
    }

    let turn_workspace = tempfile::tempdir_in(root.path())?;
    let turn_cwd = turn_workspace.path().to_owned();
    let project = host_rpc(
        &ctx,
        45,
        "project/create",
        json!({
            "name":"测试项目", "idempotencyKey":"workspaces-project",
            "roots":[{"path":turn_cwd},{"path":home.as_path()}],
            "metadata":{"infinity.environmentId":"local","infinity.defaultRoot":turn_cwd}
        }),
    )
    .await?;
    let project_id = project["result"]["project"]["id"]
        .as_str()
        .expect("项目创建成功");
    let started = host_rpc(&ctx, 4, "thread/start", json!({
        "projectId":project_id,"serviceTier":"priority","historyMode":"paginated",
        "dynamicTools":[{"type":"namespace","name":"execution_environment","description":"Inspect and explicitly select the execution environment for a task.","tools":[{"type":"function","name":"client_inventory","description":"Test a distinct client-owned tool in the same namespace.","inputSchema":{"type":"object","properties":{}}}]}]
    })).await?;
    assert!(started.get("result").is_some(), "{started}");
    assert_eq!(started["result"]["serviceTier"], "priority", "{started}");
    let thread = started["result"]["thread"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // 会话建立后删掉原目录：仍能发送，实际执行目标不得切到默认目录。
    turn_workspace.close()?;
    let prepared_thread = host_rpc(
        &ctx,
        29,
        "ext/executionEnvironment/prepare",
        json!({"type":"localThread","threadId":thread}),
    )
    .await?;
    assert_eq!(
        prepared_thread["result"],
        json!({"type":"ready","environmentId":"local","cwd":turn_cwd,"runtimeWorkspaceRoots":[turn_cwd]}),
    );
    // 首轮请求只带当前目录；项目的其他根必须来自新会话已暂存的项目归属。
    let workspace_roots = json!([turn_cwd, home.as_path()]);
    assert_eq!(started["result"]["thread"]["projectId"], project_id);
    assert!(!parts.config.features.enabled(codex_features::Feature::Apps));
    assert!(!parts.config.include_apps_instructions);
    assert!(!parts.config.features.plugin_recommendations_enabled());
    assert_eq!(parts.config.analytics_enabled, Some(false));
    let turn = host_rpc(
        &ctx,
        5,
        "turn/start",
        json!({"threadId":thread,"input":[{"type":"text","text":"Read the current execution environment and list connection targets"}],"environments":[{"environmentId":"local","cwd":turn_cwd,"runtimeWorkspaceRoots":[turn_cwd]}],"collaborationMode":{"mode":"plan","settings":{"model":"gpt-5.1","reasoning_effort":"medium","developer_instructions":null}}}),
    )
    .await?;
    assert!(turn.get("result").is_some(), "{turn}");
    let tool = event(&mut rx, "item/tool/call").await;
    assert_eq!(tool["params"]["namespace"], "execution_environment");
    assert_eq!(tool["params"]["tool"], "client_inventory");
    assert!(tool["id"].as_str().is_some());
    let live_thread = ctx
        .thread_manager
        .get_thread(ThreadId::from_string(&thread)?)
        .await?;
    let selections = live_thread
        .current_turn_environment_selections(tool["params"]["turnId"].as_str().unwrap())
        .await
        .expect("工具调用所在轮次仍在运行");
    let [selection] = selections.as_slice() else {
        panic!("该轮只使用一个执行环境")
    };
    let workspace_paths = selection
        .workspace_roots
        .iter()
        .map(codex_utils_path_uri::PathUri::inferred_native_path_string)
        .collect::<Vec<_>>();
    assert_eq!(json!(workspace_paths), workspace_roots);
    state.upstream.send(0, JSONRPCMessage::Response(serde_json::from_value(json!({"id":tool["id"],"result":{"contentItems":[{"type":"inputText","text":"ok"}],"success":true}}))?)).await.unwrap();
    let question = event(&mut rx, "item/tool/requestUserInput").await;
    let current = model_requests.requests()[1]
        .function_call_output_text("env-current")
        .expect("当前环境由宿主直接回给模型");
    let binding: Value = serde_json::from_str(&current)?;
    assert_eq!(binding["localRegistered"], true);
    assert_eq!(binding["currentTurn"][0]["environmentId"], "local");
    assert_eq!(
        binding["currentTurn"][0]["cwdUri"],
        json!(codex_utils_path_uri::PathUri::from_host_native_path(
            &turn_cwd
        )?),
    );
    assert_eq!(binding["currentTurn"], binding["configuredForFutureTurns"]);
    let inventory = model_requests.requests()[1]
        .function_call_output_text("env-list")
        .expect("目录由宿主直接回给模型");
    let inventory: Value = serde_json::from_str(&inventory)?;
    assert_eq!(inventory["savedSshProfiles"], json!([]));
    assert_eq!(
        inventory["bindTargets"],
        json!([{"environmentId": "local", "displayName": "Local", "kind": "localDevice"}])
    );
    #[cfg(target_os = "android")]
    assert_eq!(
        inventory["onDeviceExecutors"][0]["environmentId"],
        "local:termux"
    );
    let thread_id = codex_protocol::ThreadId::from_string(&thread)?;
    let stored = parts
        .thread_store
        .read_thread(codex_thread_store::ReadThreadParams {
            thread_id,
            include_history: false,
            include_archived: false,
        })
        .await?;
    assert_eq!(stored.creator_user_id, None);
    assert_eq!(stored.creator_account_id, None);
    assert_eq!(stored.project_id.as_deref(), Some(project_id));
    assert_eq!(state.pending_interactions(0, &[thread_id]).len(), 1);
    assert!(state.pending_interactions(7, &[thread_id]).is_empty());
    let selection = host_rpc(
        &ctx, 53, "ext/thread/selectModel",
        json!({"threadId":thread,"model":"gpt-5.1","modelProvider":"second_provider","serviceTier":"default","reasoningEffort":null}),
    ).await?;
    assert_eq!(
        selection["result"]["next"]["type"], "pending",
        "{selection}"
    );
    assert_ne!(selection["result"]["modelProvider"], "second_provider");
    let queued = rpc(
        &state, 0, 54, "thread/queue/add",
        json!({"threadId":thread,"clientUserMessageId":"next","input":[{"type":"text","text":"continue after switching"}]}),
    ).await;
    assert!(queued.get("result").is_some(), "{queued}");
    let blocked_queue = rpc(
        &state,
        0,
        57,
        "thread/queue/start",
        json!({"threadId":thread}),
    )
    .await;
    assert_eq!(blocked_queue["error"]["code"], -32600, "{blocked_queue}");
    assert!(
        blocked_queue["error"]["message"]
            .as_str()
            .unwrap()
            .contains("blocked by the host")
    );
    let premature = host_rpc(
        &ctx,
        55,
        "turn/start",
        json!({"threadId":thread,"input":[{"type":"text","text":"do not start"}]}),
    )
    .await?;
    assert!(premature.get("error").is_some(), "{premature}");
    state
        .upstream
        .send(
            0,
            JSONRPCMessage::Response(serde_json::from_value(
                json!({"id":question["id"],"result":{"answers":{"confirm":{"answers":["继续"]}}}}),
            )?),
        )
        .await
        .unwrap();
    let resolved = event(&mut rx, "serverRequest/resolved").await;
    assert_eq!(resolved["params"]["requestId"], question["id"]);
    assert!(state.pending_interactions(0, &[thread_id]).is_empty());
    let completed = event(&mut rx, "turn/completed").await;
    assert_eq!(completed["params"]["turn"]["status"], "completed");
    assert!(completed.get("emittedAtMs").is_some());
    assert!(
        model_requests.requests()[2]
            .inputs_of_type("reasoning")
            .iter()
            .any(|item| item["encrypted_content"] == foreign_encrypted)
    );
    let change = event(&mut rx, "ext/thread/modelSelection/changed").await;
    assert_eq!(change["params"]["threadId"], thread);
    let applied = host_rpc(
        &ctx,
        56,
        "ext/thread/modelContext",
        json!({"threadId":thread}),
    )
    .await?;
    assert_eq!(
        applied["result"]["modelProvider"], "second_provider",
        "{applied}"
    );
    assert_eq!(applied["result"]["serviceTier"], "default", "{applied}");
    assert!(applied["result"]["next"].is_null(), "{applied}");
    event(&mut rx, "turn/started").await;
    event(&mut rx, "turn/completed").await;
    let named = rpc(
        &state,
        0,
        6,
        "thread/name/set",
        json!({"threadId":thread,"name":"Upstream Host"}),
    )
    .await;
    assert!(named.get("result").is_some(), "{named}");
    let reconnected = rpc(&state, 7, 1, "initialize", init).await;
    assert!(reconnected.get("result").is_some(), "{reconnected}");
    let resumed = rpc(
        &state,
        7,
        7,
        "thread/resume",
        json!({"threadId":thread,"excludeTurns":true}),
    )
    .await;
    assert_eq!(
        resumed["result"]["thread"]["status"]["type"], "idle",
        "{resumed}"
    );
    let turns = rpc(
        &state,
        0,
        8,
        "thread/turns/list",
        json!({"threadId":thread}),
    )
    .await;
    assert!(turns.get("result").is_some(), "{turns}");

    assert!(
        model_requests.requests()[3]
            .body_json()
            .get("service_tier")
            .is_none(),
        "标准档不应将 Fast 的 service_tier 发给提供商"
    );
    assert!(
        model_requests.requests()[3]
            .inputs_of_type("reasoning")
            .is_empty(),
        "外部提供商私有历史不能进入新请求"
    );
    let visible_history = rpc(
        &state,
        0,
        31,
        "thread/turns/list",
        json!({"threadId":thread,"itemsView":"full"}),
    )
    .await;
    assert!(
        visible_history.to_string().contains("来源提供商推理"),
        "持久化展示历史不应被修改：{visible_history}"
    );
    let archived = rpc(&state, 0, 10, "thread/archive", json!({"threadId":thread})).await;
    assert!(archived.get("result").is_some(), "{archived}");
    let unarchived = rpc(
        &state,
        0,
        11,
        "thread/unarchive",
        json!({"threadId":thread}),
    )
    .await;
    assert!(unarchived.get("result").is_some(), "{unarchived}");
    let rejected = rpc(
        &state,
        0,
        14,
        "thread/resume",
        json!({"threadId":thread,"modelProvider":"test_provider","excludeTurns":true}),
    )
    .await;
    assert!(
        rejected.get("error").is_some(),
        "标准恢复不能更换提供商：{rejected}"
    );
    let cold = rpc(
        &state,
        0,
        12,
        "thread/resume",
        json!({"threadId":thread,"excludeTurns":true}),
    )
    .await;
    assert_eq!(cold["result"]["modelProvider"], "second_provider", "{cold}");
    let incompatible = rpc(
        &state,
        0,
        13,
        "thread/resume",
        json!({"threadId":thread,"modelProvider":"test_provider","excludeTurns":true}),
    )
    .await;
    // 普通恢复不能被宿主显式重载能力改变：已加载线程不切换提供商。
    assert_eq!(
        incompatible["result"]["modelProvider"], "second_provider",
        "{incompatible}"
    );
    let cold_turn = rpc(
        &state,
        0,
        32,
        "turn/start",
        json!({"threadId":thread,"input":[{"type":"text","text":"continue after cold resume"}]}),
    )
    .await;
    assert!(cold_turn.get("result").is_some(), "{cold_turn}");
    event(&mut rx, "turn/completed").await;
    let reasoning = model_requests.requests()[4].inputs_of_type("reasoning");
    assert!(
        !reasoning
            .iter()
            .any(|item| item["encrypted_content"] == foreign_encrypted)
    );
    assert!(
        reasoning
            .iter()
            .any(|item| item["encrypted_content"] == current_encrypted),
        "当前提供商自己的推理应保留：{reasoning:?}"
    );
    let fork = rpc(&state, 0, 60, "thread/fork", json!({"threadId":thread})).await;
    assert!(fork.get("result").is_some(), "{fork}");
    let fork_id =
        codex_protocol::ThreadId::from_string(fork["result"]["thread"]["id"].as_str().unwrap())?;
    for thread_id in [thread_id, fork_id] {
        let stored = ctx
            .thread_store
            .read_thread(codex_thread_store::ReadThreadParams {
                thread_id,
                include_history: false,
                include_archived: false,
            })
            .await?;
        assert_eq!(stored.creator_user_id, None);
        assert_eq!(stored.creator_account_id, None);
    }
    let archived = rpc(&state, 0, 33, "thread/archive", json!({"threadId":thread})).await;
    assert!(archived.get("result").is_some(), "{archived}");
    deepseek_search::assert_next_turn_uses_saved_preference(&ctx, &mut rx).await?;
    for connection in [0, 7] {
        state.upstream.disconnect(connection).await;
    }
    let unexpected: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .skip(cloud_probe_requests)
        .filter(|request| !matches!(request.url.path(), "/v1/responses" | "/v1/models"))
        .map(|request| format!("{} {}", request.method, request.url.path()))
        .collect();
    assert!(
        unexpected.is_empty(),
        "API 会话不应发出无关云服务请求：{unexpected:?}"
    );
    let requests = model_requests.requests();
    assert!(requests[0].body_contains_text("You are Eyo,"));
    assert!(requests[0].body_contains_text("The current app and its assistant are named Eyo."));
    assert!(!requests[0].body_contains_text("You are Codex,"));
    assert!(
        requests
            .iter()
            .all(|request| !request.body_contains_text("<git_attribution>")),
        "Eyo 不应贡献 Codex 提交／PR 署名策略"
    );
    Ok(())
}
