use std::time::Duration;

use codex_app_server_protocol::JSONRPCErrorError;
use reqwest::Client;
use reqwest::header::ACCEPT;
use serde::Deserialize;
use serde_json::Value as JsonValue;
use url::Url;

use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_LIMIT: u32 = 30;
const MAX_LIMIT: u32 = 100;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Params {
    base_url: String,
    #[serde(default)]
    search: Option<String>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
}

/// Fetches the registry page as JSON without interpreting individual entries.
pub(super) async fn list(params: Params) -> Result<JsonValue, JSONRPCErrorError> {
    let url = servers_url(&params).map_err(invalid)?;
    let host = url
        .host_str()
        .ok_or_else(|| invalid("市场地址缺少主机名".to_owned()))?
        .to_owned();
    let client = Client::builder()
        .use_rustls_tls()
        .timeout(TIMEOUT)
        .build()
        .map_err(|error| internal(format!("无法创建访问 {host} 的网络客户端：{error}")))?;
    let mut response = client
        .get(url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| internal(format!("无法连接 {host}：{}", error.without_url())))?;
    let status = response.status();
    if !status.is_success() {
        return Err(internal(format!("{host} 返回 HTTP {}", status.as_u16())));
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        return Err(internal(format!("{host} 返回的数据过大")));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| internal(format!("读取 {host} 响应失败：{}", error.without_url())))?
    {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(internal(format!("{host} 返回的数据过大")));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body)
        .map_err(|_| internal(format!("{host} 返回的不是 MCP Registry 数据")))
}

fn servers_url(params: &Params) -> Result<Url, String> {
    let mut url = Url::parse(params.base_url.trim()).map_err(|_| "市场地址无效".to_owned())?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1"));
    if url.scheme() != "https" && !(local && url.scheme() == "http") {
        return Err("市场地址必须使用 https".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("市场地址不能包含账号信息".to_owned());
    }
    let base = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("{base}/v0.1/servers"));
    url.set_fragment(None);
    url.set_query(None);
    {
        let mut query = url.query_pairs_mut();
        query.append_pair(
            "limit",
            &params
                .limit
                .unwrap_or(DEFAULT_LIMIT)
                .clamp(1, MAX_LIMIT)
                .to_string(),
        );
        // 市场用服务名作为列表标识。由源选择最新版，不按返回顺序猜测版本。
        // 翻页也必须保留相同过滤条件，游标才对应同一份列表。
        query.append_pair("version", "latest");
        if let Some(search) = params
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            query.append_pair("search", search);
        }
        if let Some(cursor) = params.cursor.as_deref().filter(|s| !s.is_empty()) {
            query.append_pair("cursor", cursor);
        }
    }
    Ok(url)
}

fn invalid(message: String) -> JSONRPCErrorError {
    JSONRPCErrorError {
        code: INVALID_PARAMS_ERROR_CODE,
        message,
        data: None,
    }
}

fn internal(message: String) -> JSONRPCErrorError {
    JSONRPCErrorError {
        code: INTERNAL_ERROR_CODE,
        message,
        data: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::Mock;
    use wiremock::MockServer;
    use wiremock::ResponseTemplate;
    use wiremock::matchers::header;
    use wiremock::matchers::method;
    use wiremock::matchers::path;
    use wiremock::matchers::query_param;

    fn params(base_url: &str) -> Params {
        Params {
            base_url: base_url.to_owned(),
            search: None,
            cursor: None,
            limit: None,
        }
    }

    #[test]
    fn builds_the_servers_url_under_the_base_path() {
        let url = servers_url(&Params {
            search: Some(" github ".to_owned()),
            cursor: Some("abc".to_owned()),
            limit: Some(500),
            ..params("https://mirror.example.cn/mcp/?ignored=1#section")
        })
        .unwrap();
        assert_eq!(
            url.as_str(),
            "https://mirror.example.cn/mcp/v0.1/servers?limit=100&version=latest&search=github&cursor=abc"
        );
    }

    #[test]
    fn accepts_nullable_paging_fields_and_rejects_unknown_params() {
        let params: Params = crate::transport::jsonrpc_v2::parse_params(Some(json!({
            "baseUrl": "https://registry.example.com",
            "search": null,
            "cursor": null
        })))
        .unwrap();
        assert_eq!(
            servers_url(&params).unwrap().query(),
            Some("limit=30&version=latest")
        );
        let result = crate::transport::jsonrpc_v2::parse_params::<Params>(Some(json!({
            "baseUrl": "https://registry.example.com",
            "unknown": true
        })));
        assert_eq!(result.err().unwrap().code, INVALID_PARAMS_ERROR_CODE);
    }

    #[test]
    fn rejects_insecure_or_credentialed_addresses() {
        for input in [
            "http://registry.example.com",
            "https://user:pass@registry.example.com",
            "ftp://registry.example.com",
            "not a url",
        ] {
            assert!(servers_url(&params(input)).is_err(), "{input}");
        }
        assert!(servers_url(&params("http://localhost:8080")).is_ok());
    }

    #[tokio::test]
    async fn returns_the_registry_json() {
        let server = MockServer::start().await;
        let body = json!({"servers": [{"server": {"name": "io.github.example/demo"}}], "metadata": {"nextCursor": null}});
        Mock::given(method("GET"))
            .and(path("/v0.1/servers"))
            .and(header("Accept", "application/json"))
            .and(query_param("limit", "30"))
            .and(query_param("version", "latest"))
            .and(query_param("search", "demo"))
            .and(query_param("cursor", "next:1+2/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()))
            .mount(&server)
            .await;
        let result = list(Params {
            search: Some("demo".to_owned()),
            cursor: Some("next:1+2/".to_owned()),
            ..params(&server.uri())
        })
        .await
        .unwrap();
        assert_eq!(result, body);
    }

    #[tokio::test]
    async fn reports_http_and_format_errors() {
        let server = MockServer::start().await;
        Mock::given(path("/fail/v0.1/servers"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        Mock::given(path("/html/v0.1/servers"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html></html>"))
            .mount(&server)
            .await;
        let failed = list(params(&format!("{}/fail", server.uri())))
            .await
            .unwrap_err();
        assert_eq!(failed.code, INTERNAL_ERROR_CODE);
        assert!(failed.message.contains("HTTP 503"), "{}", failed.message);
        let html = list(params(&format!("{}/html", server.uri())))
            .await
            .unwrap_err();
        assert_eq!(html.code, INTERNAL_ERROR_CODE);
        assert!(
            html.message.contains("不是 MCP Registry"),
            "{}",
            html.message
        );
    }

    #[tokio::test]
    async fn rejects_an_oversized_page() {
        let server = MockServer::start().await;
        Mock::given(path("/v0.1/servers"))
            .respond_with(
                ResponseTemplate::new(200).set_body_bytes(vec![b' '; MAX_RESPONSE_BYTES + 1]),
            )
            .mount(&server)
            .await;
        let error = list(params(&server.uri())).await.unwrap_err();
        assert_eq!(error.code, INTERNAL_ERROR_CODE);
        assert_eq!(error.message, "127.0.0.1 返回的数据过大");
    }
}
