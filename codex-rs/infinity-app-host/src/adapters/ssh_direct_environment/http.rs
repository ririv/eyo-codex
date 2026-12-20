//! Explicit unsupported HTTP capability for direct SSH environments.

use codex_exec_server::ExecServerError;
use codex_exec_server::HttpClient;
use codex_exec_server::HttpRequestParams;
use codex_exec_server::HttpRequestResponse;
use codex_exec_server::HttpResponseBodyStream;
use futures_util::future::BoxFuture;

use super::protocol_error;

pub(super) struct UnsupportedSshHttpClient;

impl HttpClient for UnsupportedSshHttpClient {
    fn http_request(
        &self,
        _params: HttpRequestParams,
    ) -> BoxFuture<'_, Result<HttpRequestResponse, ExecServerError>> {
        Box::pin(async { Err(protocol_error("直接 SSH 模式不提供远端 HTTP 客户端")) })
    }

    fn http_request_stream(
        &self,
        _params: HttpRequestParams,
    ) -> BoxFuture<'_, Result<(HttpRequestResponse, HttpResponseBodyStream), ExecServerError>> {
        Box::pin(async { Err(protocol_error("直接 SSH 模式不提供远端 HTTP 流")) })
    }
}
