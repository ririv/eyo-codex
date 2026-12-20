use super::CatalogAdapter;
use super::CatalogError;
use super::CatalogModel;
use crate::connection_settings::OPENCODE_GO_CATALOG_BASE_URL;
use codex_client::ClientRouteClass;
use codex_client::HttpClientBuilder;
use codex_client::HttpClientFactory;
use codex_client::HttpTransport;
use codex_client::Request;
use codex_client::RequestCompression;
use codex_client::ReqwestTransport;
use codex_client::TransportError;
use http::HeaderMap;
use http::Method;
use std::time::Duration;

pub async fn fetch_model_catalog(
    factory: &HttpClientFactory,
    base_url: &str,
    headers: HeaderMap,
    adapter: CatalogAdapter,
) -> Result<Vec<CatalogModel>, CatalogError> {
    let mut url = reqwest::Url::parse(base_url).map_err(|_| CatalogError::InvalidEndpoint)?;
    if matches!(adapter, CatalogAdapter::OpencodeGo) && url.as_str() != OPENCODE_GO_CATALOG_BASE_URL
    {
        return Err(CatalogError::InvalidEndpoint);
    }
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(CatalogError::InvalidEndpoint);
    }
    url.set_path(&format!("{}/models", url.path().trim_end_matches('/')));
    // 目录地址由用户配置，禁止重定向和 URL 日志，避免认证信息流向另一个目标。
    let client = HttpClientBuilder::new()
        .without_redirects()
        .without_request_logging()
        // 真机 DNS、TCP 与 TLS 建连曾接近 5 秒，目录请求仍受下方 15 秒总时限约束。
        .connect_timeout(Duration::from_secs(10))
        .build_respecting_outbound_proxy_policy(factory, url.as_str(), ClientRouteClass::Other)
        .map_err(|_| CatalogError::Transport("cannot construct HTTP client".into()))?;
    let response = ReqwestTransport::from_http_client(client)
        .execute(Request {
            method: Method::GET,
            url: url.to_string(),
            headers,
            body: None,
            compression: RequestCompression::None,
            timeout: Some(Duration::from_secs(15)),
            response_body_limit_bytes: Some(1024 * 1024),
        })
        .await
        .map_err(|error| match error {
            TransportError::Http { status, .. } => CatalogError::Http(status.as_u16()),
            // 不把外部响应正文、请求地址或认证信息放进界面错误。
            TransportError::Timeout => CatalogError::Transport("timeout".into()),
            TransportError::ResponseTooLarge { .. } => {
                CatalogError::Transport("response exceeds 1 MiB".into())
            }
            _ => CatalogError::Transport("HTTP transport error".into()),
        })?;
    if !response.status.is_success() {
        return Err(CatalogError::Http(response.status.as_u16()));
    }
    super::parse_model_catalog(&response.body, adapter)
}
