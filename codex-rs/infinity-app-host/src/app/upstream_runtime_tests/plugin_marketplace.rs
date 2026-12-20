use super::{host_rpc, rpc, run_host_test, start_test_host, write_chatgpt_auth};
use serde_json::json;
use std::path::{Path, PathBuf};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn initialize(state: &super::JsonRpcState) {
    let response = rpc(
        state,
        0,
        1,
        "initialize",
        json!({"clientInfo": {"name": "infinity_test", "version": "1"}}),
    )
    .await;
    assert!(response.get("result").is_some(), "{response}");
}

#[test]
fn plugin_marketplace_uses_api_curated_snapshot() -> anyhow::Result<()> {
    run_host_test(check_api_curated_snapshot())
}

#[test]
fn plugin_marketplace_uses_local_curated_snapshot_after_login() -> anyhow::Result<()> {
    run_host_test(check_local_curated_snapshot_after_login())
}

#[test]
fn plugin_marketplace_rpc_reads_only_selected_source_and_preserves_cursor() -> anyhow::Result<()> {
    run_host_test(check_marketplace_rpc())
}

async fn check_marketplace_rpc() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path().join(".codex");
    let curated = write_curated_snapshot(&home, "api_marketplace.json", "openai-api-curated")?;
    let (_, ctx, _events) = start_test_host(home.clone()).await?;
    for method in [
        "ext/pluginMarketplace/syncStatus",
        "ext/pluginMarketplace/retrySync",
    ] {
        let reply = host_rpc(&ctx, 10, method, json!({})).await?;
        assert_eq!(reply["error"]["message"], "连接尚未初始化");
    }
    initialize(&ctx.jsonrpc_state).await;

    // 模拟登录或切换工作区后再次请求同步，宿主仍应保持空闲。
    let input = ctx.config.plugins_config_input();
    assert!(input.plugins_enabled);
    assert!(!input.remote_plugin_enabled);
    ctx.thread_manager
        .plugins_manager()
        .maybe_start_curated_repo_sync_for_config(&input, None);
    let status = host_rpc(&ctx, 12, "ext/pluginMarketplace/syncStatus", json!({})).await?;
    assert_eq!(status["result"], json!({"type": "idle"}));

    // 构建宿主以后添加第二个市场，验证 RPC 没有读取启动时的配置快照。
    let custom = root.path().join("team");
    let manifest = custom.join(".claude-plugin/marketplace.json");
    std::fs::create_dir_all(manifest.parent().unwrap())?;
    let entries = (1..=1000)
        .map(|index| {
            let name = format!("plugin-{index}");
            json!({"name": name, "source": format!("./{name}")})
        })
        .collect::<Vec<_>>();
    std::fs::write(
        &manifest,
        json!({"name":"team", "plugins": entries}).to_string(),
    )?;
    std::fs::write(
        home.join("config.toml"),
        format!("[marketplaces.team]\nsource_type = \"local\"\nsource = {custom:?}\n"),
    )?;
    let listing = host_rpc(&ctx, 2, "ext/pluginMarketplace/sources", json!({})).await?;
    // 查询与重试都不应发起首次网络下载。
    assert_eq!(listing["result"]["curatedSync"], json!({"type": "idle"}));
    for method in [
        "ext/pluginMarketplace/syncStatus",
        "ext/pluginMarketplace/retrySync",
    ] {
        let reply = host_rpc(&ctx, 11, method, json!({})).await?;
        assert_eq!(reply["result"], listing["result"]["curatedSync"]);
    }
    let sources = listing["result"]["sources"]
        .as_array()
        .expect("应返回市场来源");
    assert!(sources.iter().all(|source| source.get("plugins").is_none()));
    assert_eq!(sources[0]["id"], json!(curated.canonicalize()?));
    let team = sources
        .iter()
        .find(|source| source["name"] == "team")
        .unwrap();
    assert_eq!(team["managed"], "local");
    let market = &team["id"];
    let first = host_rpc(
        &ctx,
        3,
        "ext/pluginMarketplace/page",
        json!({"marketplaceId": market, "filter":"all", "limit":30, "cursor":null}),
    )
    .await?;
    let page = &first["result"];
    let items = page["items"].as_array().expect("应返回当前页摘要");
    assert_eq!(items.len(), 30, "{first}");
    assert_eq!(items[0]["id"], "plugin-1@team");
    assert!(items.iter().all(|item| item.get("keywords").is_none()));
    let cursor = &page["nextCursor"];
    let second = host_rpc(
        &ctx,
        4,
        "ext/pluginMarketplace/page",
        json!({"marketplaceId": market, "filter":"all", "limit":30, "cursor":cursor}),
    )
    .await?;
    assert_eq!(
        second["result"]["items"][0]["id"], "plugin-31@team",
        "{second}"
    );
    assert_eq!(second["result"]["items"].as_array().unwrap().len(), 30);

    let wrong_market = host_rpc(
        &ctx,
        5,
        "ext/pluginMarketplace/page",
        json!({"marketplaceId": sources[0]["id"], "filter":"all", "limit":30, "cursor":cursor}),
    )
    .await?;
    assert_eq!(wrong_market["error"]["code"], -32602);
    ctx.jsonrpc_state.upstream.disconnect(0).await;
    Ok(())
}

fn write_curated_snapshot(home: &Path, file: &str, name: &str) -> anyhow::Result<PathBuf> {
    let catalog = home.join(".tmp/plugins/.agents/plugins").join(file);
    let manifest = home.join(".tmp/plugins/plugins/sample/.codex-plugin/plugin.json");
    std::fs::create_dir_all(catalog.parent().unwrap())?;
    std::fs::create_dir_all(manifest.parent().unwrap())?;
    std::fs::write(&manifest, r#"{"name":"sample"}"#)?;
    std::fs::write(
        &catalog,
        json!({
            "name": name,
            "plugins": [{"name": "sample", "source": {"source": "local", "path": "./plugins/sample"}}]
        })
        .to_string(),
    )?;
    std::fs::write(
        home.join(".tmp/plugins.sha"),
        "0123456789abcdef0123456789abcdef01234567\n",
    )?;
    Ok(catalog)
}

async fn check_api_curated_snapshot() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path().join(".codex");
    let catalog = write_curated_snapshot(&home, "api_marketplace.json", "openai-api-curated")?;
    let (parts, _ctx, _events) = start_test_host(home).await?;
    let state = &parts.jsonrpc_state;
    initialize(state).await;
    let listing = rpc(state, 0, 2, "plugin/list", json!({})).await;
    assert_eq!(
        listing["result"]["marketplaces"][0]["plugins"][0]["id"], "sample@openai-api-curated",
        "{listing}"
    );
    let install = rpc(
        state,
        0,
        3,
        "plugin/install",
        json!({"marketplacePath": catalog, "pluginName": "sample"}),
    )
    .await;
    assert!(install.get("result").is_some(), "{install}");
    let installed = rpc(state, 0, 4, "plugin/installed", json!({})).await;
    assert_eq!(
        installed["result"]["marketplaces"][0]["plugins"][0]["installed"], true,
        "{installed}"
    );
    state.upstream.disconnect(0).await;
    Ok(())
}

async fn check_local_curated_snapshot_after_login() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path().join(".codex");
    let catalog = write_curated_snapshot(&home, "marketplace.json", "openai-curated")?;
    let server = MockServer::start().await;
    write_chatgpt_auth(&home, "prolite", 4_102_444_800)?;
    std::fs::write(
        home.join("config.toml"),
        format!(
            "chatgpt_base_url = \"{}/backend-api/\"\ncli_auth_credentials_store = \"file\"\n[features]\nremote_plugin = true\n",
            server.uri()
        ),
    )?;
    Mock::given(method("GET"))
        .and(path("/backend-api/ps/plugins/list"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/backend-api/plugins/featured"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    let (parts, _ctx, _events) = start_test_host(home).await?;
    let state = &parts.jsonrpc_state;
    initialize(state).await;
    let listing = rpc(state, 0, 2, "plugin/list", json!({"forceRefetch": true})).await;
    assert_eq!(
        listing["result"]["marketplaces"][0]["path"],
        json!(catalog.canonicalize()?),
        "{listing}"
    );
    assert_eq!(
        listing["result"]["marketplaces"][0]["plugins"][0]["id"], "sample@openai-curated",
        "{listing}"
    );
    state.upstream.disconnect(0).await;
    Ok(())
}
