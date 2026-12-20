use codex_api::Provider as CodexApiProvider;

use crate::ModelProviderConfigError;
use crate::ResolvedModelProviderEndpoint;

pub fn endpoint_from_codex_api_provider(
    provider: &CodexApiProvider,
) -> Result<ResolvedModelProviderEndpoint, ModelProviderConfigError> {
    if provider
        .query_params
        .as_ref()
        .is_some_and(|query_params| !query_params.is_empty())
    {
        return Err(ModelProviderConfigError::UnsupportedQueryParams {
            provider: provider.name.clone(),
        });
    }

    Ok(ResolvedModelProviderEndpoint::new(
        provider.base_url.clone(),
        provider.headers.clone(),
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use codex_api::RetryConfig;
    use http::HeaderMap;
    use http::HeaderValue;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::client::ANTHROPIC_API_KEY_HEADER;

    #[test]
    fn builds_endpoint_from_codex_api_provider() {
        let mut headers = HeaderMap::new();
        headers.insert(
            ANTHROPIC_API_KEY_HEADER,
            HeaderValue::from_static("test-key"),
        );
        let provider = test_provider("anthropic", "https://api.anthropic.com", headers, None);

        let endpoint = endpoint_from_codex_api_provider(&provider).expect("endpoint is valid");

        assert_eq!(endpoint.base_url, "https://api.anthropic.com");
        assert_eq!(
            endpoint
                .headers
                .get(ANTHROPIC_API_KEY_HEADER)
                .expect("api key exists")
                .to_str()
                .expect("api key is visible"),
            "test-key"
        );
    }

    #[test]
    fn rejects_query_params_explicitly() {
        let provider = test_provider(
            "anthropic",
            "https://api.anthropic.com",
            HeaderMap::new(),
            Some(HashMap::from([(
                "api-version".to_string(),
                "2026-01".to_string(),
            )])),
        );

        let err = endpoint_from_codex_api_provider(&provider).expect_err("query params rejected");

        assert_eq!(
            err,
            ModelProviderConfigError::UnsupportedQueryParams {
                provider: "anthropic".to_string(),
            }
        );
    }

    fn test_provider(
        name: &str,
        base_url: &str,
        headers: HeaderMap,
        query_params: Option<HashMap<String, String>>,
    ) -> CodexApiProvider {
        CodexApiProvider {
            name: name.to_string(),
            base_url: base_url.to_string(),
            query_params,
            headers,
            retry: RetryConfig {
                max_attempts: 1,
                base_delay: Duration::from_millis(1),
                retry_429: false,
                retry_5xx: false,
                retry_transport: false,
            },
            stream_idle_timeout: Duration::from_secs(30),
        }
    }
}
