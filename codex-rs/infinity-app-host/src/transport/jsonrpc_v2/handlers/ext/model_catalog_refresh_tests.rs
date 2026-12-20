use super::refresh_chatgpt_catalog;
use codex_http_client::HttpClientFactory;
use codex_http_client::OutboundProxyPolicy;
use codex_login::AuthManager;
use codex_login::CodexAuth;
use codex_models_manager::manager::ModelsEndpointClient;
use codex_models_manager::manager::ModelsEndpointFuture;
use codex_models_manager::manager::ModelsEndpointResponse;
use codex_models_manager::manager::OpenAiModelsManager;
use codex_models_manager::model_info::model_info_from_slug;
use codex_protocol::error::CodexErr;
use codex_protocol::openai_models::ModelVisibility;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;

#[derive(Debug)]
struct CatalogEndpoint(Mutex<VecDeque<Option<Vec<&'static str>>>>);

impl ModelsEndpointClient for CatalogEndpoint {
    fn identity(&self) -> Option<String> {
        Some("test-account".to_owned())
    }

    fn has_command_auth(&self) -> bool {
        false
    }

    fn uses_codex_backend(&self) -> ModelsEndpointFuture<'_, bool> {
        Box::pin(async { true })
    }

    fn list_models<'a>(
        &'a self,
        _client_version: &'a str,
        _factory: HttpClientFactory,
    ) -> ModelsEndpointFuture<'a, codex_protocol::error::Result<ModelsEndpointResponse>> {
        Box::pin(async {
            let slugs = self.0.lock().unwrap().pop_front().expect("预置网络响应");
            let models = slugs
                .ok_or(CodexErr::InternalServerError)?
                .into_iter()
                .map(|slug| {
                    let mut model = model_info_from_slug(slug);
                    model.visibility = ModelVisibility::List;
                    model
                })
                .collect();
            Ok(ModelsEndpointResponse {
                models,
                etag: None,
                identity: "test-account".to_owned(),
            })
        })
    }
}

#[tokio::test]
async fn explicit_refresh_rejects_stale_results_and_preserves_a_successful_empty_catalog() {
    let home = tempfile::tempdir().unwrap();
    let endpoint = Arc::new(CatalogEndpoint(Mutex::new(VecDeque::from([
        Some(vec!["catalog-first"]),
        None,
        Some(vec![]),
        Some(vec!["catalog-new"]),
    ]))));
    let auth =
        AuthManager::from_auth_for_testing(CodexAuth::create_dummy_chatgpt_auth_for_testing());
    let manager = OpenAiModelsManager::new(home.path().to_path_buf(), endpoint, Some(auth));
    let factory = HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault);

    let first = refresh_chatgpt_catalog(&manager, factory.clone())
        .await
        .unwrap();
    assert_eq!(first[0].model, "catalog-first");
    assert!(
        refresh_chatgpt_catalog(&manager, factory.clone())
            .await
            .is_none()
    );
    assert!(
        refresh_chatgpt_catalog(&manager, factory.clone())
            .await
            .unwrap()
            .is_empty()
    );
    let latest = refresh_chatgpt_catalog(&manager, factory).await.unwrap();
    assert_eq!(latest.len(), 1);
    assert_eq!(latest[0].model, "catalog-new");
}
