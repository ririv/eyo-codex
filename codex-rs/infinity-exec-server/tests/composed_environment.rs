use codex_exec_server::ComposedRemoteEnvironment;
use codex_exec_server::Environment;
use codex_exec_server::EnvironmentManager;
use codex_exec_server::EnvironmentObservedStatus;
use codex_http_client::HttpClientFactory;
use codex_http_client::OutboundProxyPolicy;

#[tokio::test]
async fn environment_manager_upserts_composed_remote_environment() {
    let manager = EnvironmentManager::without_environments(HttpClientFactory::new(
        OutboundProxyPolicy::ReqwestDefault,
    ));
    let local = Environment::default_for_tests();
    let mut info = codex_exec_server::EnvironmentInfo::local();
    info.provider_id = Some("test-composed-provider".to_string());

    manager
        .upsert_composed_remote_environment(
            "composed-a".to_string(),
            ComposedRemoteEnvironment {
                info: info.clone(),
                exec_backend: local.get_exec_backend(),
                filesystem: local.get_filesystem(),
                http_client: local.get_http_client(),
            },
        )
        .expect("composed remote environment");

    let environment = manager
        .get_environment("composed-a")
        .expect("composed environment");
    assert!(environment.is_remote());
    assert!(environment.startup_finished());
    assert_eq!(environment.status().await, EnvironmentObservedStatus::Ready);
    assert_eq!(environment.info().await.expect("environment info"), info);
    assert_eq!(manager.default_environment_id(), None);
}
