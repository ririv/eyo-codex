//! 模型账号不拥有 Infinity 的本地历史，也不隐式启用 Codex 云托管。

use codex_app_server::host_hooks::CloudConfigAccount;
use codex_config::CloudConfigBundleLoader;
use codex_core::config::Config;
use codex_extension_api::ThreadLifecycleContributor;
use codex_http_client::HttpClientFactory;
use codex_login::AuthManager;
use codex_model_provider::ProviderAccount;
use codex_protocol::account::PlanType;
use serde::Serialize;
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum OpenAiCredentialStatus {
    Chatgpt {
        email: Option<String>,
        plan_type: PlanType,
    },
    ApiKey,
    Required,
}

/// Read the OpenAI provider's cached account state independently of the default provider.
pub(crate) fn openai_credential_status(
    config: &Config,
    auth: Arc<AuthManager>,
) -> anyhow::Result<OpenAiCredentialStatus> {
    let info = config
        .model_providers
        .get("openai")
        .ok_or_else(|| anyhow::anyhow!("缺少内置 OpenAI 提供商"))?;
    let state =
        codex_model_provider::create_model_provider(info.clone(), Some(auth)).account_state()?;
    Ok(match state.account {
        Some(ProviderAccount::Chatgpt { email, plan_type }) => {
            OpenAiCredentialStatus::Chatgpt { email, plan_type }
        }
        Some(ProviderAccount::ApiKey) => OpenAiCredentialStatus::ApiKey,
        None => OpenAiCredentialStatus::Required,
        Some(ProviderAccount::AmazonBedrock { .. } | ProviderAccount::Gcp) => {
            anyhow::bail!("内置 OpenAI 提供商返回了其它供应商的账号")
        }
    })
}

pub(crate) struct LocalHistoryPolicy;

impl ThreadLifecycleContributor<Config> for LocalHistoryPolicy {
    fn records_creator_identity(&self, _config: &Config) -> bool {
        false
    }
}

pub(crate) fn cloud_config_bundle_loader<'a>(
    account: CloudConfigAccount,
    config: &'a Config,
    discovery_url: Option<String>,
    factory: HttpClientFactory,
    previous: Option<&'a codex_config::ConfigServerResolution>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = CloudConfigBundleLoader> + Send + 'a>> {
    Box::pin(async move {
        let requirements = config.config_layer_stack.requirements_toml();
        if let CloudConfigAccount::Active(auth) = account
            && requirements.config_server.is_some()
        {
            // 显式管理服务独立于模型登录，不能把本地管理员配置静默忽略。
            codex_cloud_config::managed_config_bundle_loader(
                auth,
                discovery_url,
                config.codex_home.to_path_buf(),
                factory,
                requirements,
                previous,
            )
            .await
        } else {
            CloudConfigBundleLoader::default()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reads_openai_credentials_with_a_different_default_provider() -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let config = codex_core::config::ConfigBuilder::default()
            .codex_home(home.path().to_owned())
            .harness_overrides(codex_core::config::ConfigOverrides {
                model_provider: Some("ollama".to_owned()),
                ..Default::default()
            })
            .build()
            .await?;
        assert_eq!(config.model_provider_id, "ollama");
        let auth = AuthManager::from_auth_for_testing(codex_login::CodexAuth::from_api_key("fake"));
        assert_eq!(
            openai_credential_status(&config, auth)?,
            OpenAiCredentialStatus::ApiKey,
        );
        Ok(())
    }

    #[tokio::test]
    async fn preserves_explicit_config_server_without_inheriting_model_account()
    -> anyhow::Result<()> {
        let home = tempfile::tempdir()?;
        let requirements = home.path().join("requirements.toml");
        std::fs::write(
            &requirements,
            "[config_server]\nbase_url = \"https://127.0.0.1:1\"\n",
        )?;
        let config = codex_core::config::ConfigBuilder::default()
            .codex_home(home.path().to_owned())
            .loader_overrides(codex_config::LoaderOverrides {
                system_requirements_path: Some(requirements),
                ..Default::default()
            })
            .build()
            .await?;
        let auth = AuthManager::shared_from_config(&config, false).await?;
        let loader = cloud_config_bundle_loader(
            CloudConfigAccount::Active(auth),
            &config,
            /*discovery_url*/ None,
            config.http_client_factory(),
            /*previous*/ None,
        )
        .await;
        assert_eq!(
            loader.config_server().map(|server| server.base_url.clone()),
            Some("https://127.0.0.1:1".to_owned())
        );
        Ok(())
    }
}
