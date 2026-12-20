use http::HeaderMap;
use thiserror::Error;

use crate::client::ANTHROPIC_API_KEY_HEADER;
use crate::client::AnthropicMessagesClientConfig;

#[derive(Debug, Clone)]
pub struct ResolvedModelProviderEndpoint {
    pub base_url: String,
    pub headers: HeaderMap,
}

impl ResolvedModelProviderEndpoint {
    pub fn new(base_url: impl Into<String>, headers: HeaderMap) -> Self {
        Self {
            base_url: base_url.into(),
            headers,
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ModelProviderConfigError {
    #[error("invalid model provider URL: {0}")]
    InvalidUrl(String),

    #[error("missing required model provider header: {header}")]
    MissingRequiredHeader { header: &'static str },

    #[error("model provider `{provider}` has unsupported query params")]
    UnsupportedQueryParams { provider: String },
}

pub fn anthropic_messages_config_from_endpoint(
    endpoint: ResolvedModelProviderEndpoint,
) -> Result<AnthropicMessagesClientConfig, ModelProviderConfigError> {
    validate_base_url(endpoint.base_url.as_str())?;
    if !endpoint.headers.contains_key(ANTHROPIC_API_KEY_HEADER) {
        return Err(ModelProviderConfigError::MissingRequiredHeader {
            header: ANTHROPIC_API_KEY_HEADER,
        });
    }

    Ok(AnthropicMessagesClientConfig::new(
        endpoint.base_url,
        endpoint.headers,
    ))
}

fn validate_base_url(base_url: &str) -> Result<(), ModelProviderConfigError> {
    reqwest::Url::parse(base_url)
        .map(|_| ())
        .map_err(|error| ModelProviderConfigError::InvalidUrl(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::ANTHROPIC_VERSION_HEADER;
    use http::HeaderValue;
    use pretty_assertions::assert_eq;

    #[test]
    fn builds_anthropic_messages_config_from_resolved_endpoint() {
        let mut headers = HeaderMap::new();
        headers.insert(
            ANTHROPIC_API_KEY_HEADER,
            HeaderValue::from_static("test-key"),
        );
        headers.insert(
            ANTHROPIC_VERSION_HEADER,
            HeaderValue::from_static("2099-01-01"),
        );
        let endpoint = ResolvedModelProviderEndpoint::new("https://api.example.com", headers);

        let config = anthropic_messages_config_from_endpoint(endpoint).expect("config is valid");

        assert_eq!(config.base_url, "https://api.example.com");
        assert_eq!(
            config
                .headers
                .get(ANTHROPIC_API_KEY_HEADER)
                .expect("api key exists")
                .to_str()
                .expect("api key is visible"),
            "test-key"
        );
        assert_eq!(
            config
                .headers
                .get(ANTHROPIC_VERSION_HEADER)
                .expect("version exists")
                .to_str()
                .expect("version is visible"),
            "2099-01-01"
        );
    }

    #[test]
    fn rejects_invalid_base_url() {
        let mut headers = HeaderMap::new();
        headers.insert(
            ANTHROPIC_API_KEY_HEADER,
            HeaderValue::from_static("test-key"),
        );
        let endpoint = ResolvedModelProviderEndpoint::new("not a url", headers);

        let err = anthropic_messages_config_from_endpoint(endpoint).expect_err("url is invalid");

        assert!(matches!(err, ModelProviderConfigError::InvalidUrl(_)));
    }

    #[test]
    fn rejects_missing_api_key_header() {
        let endpoint =
            ResolvedModelProviderEndpoint::new("https://api.example.com", HeaderMap::new());

        let err = anthropic_messages_config_from_endpoint(endpoint).expect_err("auth is required");

        assert_eq!(
            err,
            ModelProviderConfigError::MissingRequiredHeader {
                header: ANTHROPIC_API_KEY_HEADER,
            }
        );
    }
}
