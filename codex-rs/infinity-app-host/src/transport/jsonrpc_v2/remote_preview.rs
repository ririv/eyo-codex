//! 只读远程文件预览。控制面签发单文件票据，数据面按浏览器的读取节奏传输。

use std::collections::HashMap;
use std::io;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use codex_exec_server::{ExecutorFileSystem, GetMetadataOptions};
use codex_utils_path_uri::{LegacyAppPathString, PathUri};
use futures_util::StreamExt;
use russh_sftp::client::SftpSession;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::net::TcpListener;
use tokio::sync::OnceCell;
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{INVALID_PARAMS_ERROR_CODE, JsonRpcContext, jsonrpc_error, jsonrpc_response};
use codex_app_server_protocol::{JSONRPCErrorError, JSONRPCMessage, RequestId};

const IDLE_LEASE: Duration = Duration::from_secs(30 * 60);
const BUFFER_SIZE: usize = 64 * 1024;
type Leases = Arc<Mutex<HashMap<Uuid, Lease>>>;
type SftpReaders = Vec<(Weak<dyn ExecutorFileSystem>, Weak<SftpSession>)>;

#[derive(Default)]
pub(crate) struct RemotePreviews {
    endpoint: OnceCell<Endpoint>,
    leases: Leases,
    sftp: Mutex<SftpReaders>,
}

struct Endpoint {
    port: u16,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[derive(Clone)]
enum Reader {
    Sftp {
        session: Arc<SftpSession>,
        path: String,
    },
    Sequential {
        filesystem: Arc<dyn ExecutorFileSystem>,
        path: PathUri,
    },
}

#[derive(Clone)]
struct Lease {
    owner: u64,
    reader: Reader,
    size: u64,
    mime: String,
    touched: Instant,
    closed: CancellationToken,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OpenParams {
    environment_id: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CloseParams {
    preview_id: Uuid,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Descriptor {
    preview_id: Uuid,
    url: String,
    display_name: String,
    mime_type: String,
    kind: &'static str,
    context_mode: &'static str,
    size: u64,
    charset: Option<&'static str>,
    etag: Option<String>,
    supports_range: bool,
}

fn error(message: &str) -> JSONRPCErrorError {
    JSONRPCErrorError {
        code: INVALID_PARAMS_ERROR_CODE,
        message: message.into(),
        data: None,
    }
}

impl RemotePreviews {
    pub(crate) fn register_sftp(
        &self,
        filesystem: &Arc<dyn ExecutorFileSystem>,
        session: &Arc<SftpSession>,
    ) {
        let mut sftp = self.sftp.lock().unwrap();
        sftp.retain(|(filesystem, _)| filesystem.strong_count() > 0);
        sftp.push((Arc::downgrade(filesystem), Arc::downgrade(session)));
    }

    pub(crate) fn close_connection(&self, owner: u64) {
        self.leases.lock().unwrap().retain(|_, lease| {
            if lease.owner != owner {
                return true;
            }
            lease.closed.cancel();
            false
        });
    }

    async fn listen(&self) -> io::Result<u16> {
        self.endpoint
            .get_or_try_init(|| async {
                let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
                let port = listener.local_addr()?.port();
                let router = Router::new()
                    .route("/preview/{id}/{name}", get(serve).options(cors_probe))
                    .with_state(Arc::clone(&self.leases));
                let leases = self.leases.clone();
                let server = tokio::spawn(async move {
                    let cleanup = async move {
                        let mut interval = tokio::time::interval(Duration::from_secs(60));
                        loop {
                            interval.tick().await;
                            leases.lock().unwrap().retain(|_, lease| {
                                if lease.touched.elapsed() < IDLE_LEASE {
                                    return true;
                                }
                                lease.closed.cancel();
                                false
                            });
                        }
                    };
                    tokio::select! {
                        _ = axum::serve(listener, router) => (),
                        _ = cleanup => (),
                    }
                });
                Ok(Endpoint { port, server })
            })
            .await
            .map(|endpoint| endpoint.port)
    }

    async fn open(
        &self,
        ctx: &JsonRpcContext,
        owner: u64,
        params: OpenParams,
    ) -> Result<Descriptor, JSONRPCErrorError> {
        let manager = ctx.thread_manager.environment_manager();
        let environment = manager
            .get_environment(&params.environment_id)
            .filter(|environment| environment.is_remote())
            .ok_or_else(|| error("远程执行环境尚未连接"))?;
        let path = LegacyAppPathString::from_string(params.path)
            .to_inferred_path_uri()
            .ok_or_else(|| error("远程文件路径必须是绝对路径"))?;
        let fs = environment.get_filesystem_without_reconnect();
        let metadata = fs
            .get_metadata(&path, GetMetadataOptions::default(), None)
            .await
            .map_err(|_| error("无法读取远程文件信息"))?;
        if !metadata.is_file {
            return Err(error("预览目标不是普通文件"));
        }
        let native_path = path.inferred_native_path_string();
        let name = native_path
            .rsplit(['/', '\\'])
            .next()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| error("远程文件没有文件名"))?
            .to_owned();
        let mime = mime_guess::from_path(&name)
            .first_or_octet_stream()
            .to_string();
        let (kind, charset) = preview_kind(&mime);
        let sftp = self
            .sftp
            .lock()
            .unwrap()
            .iter()
            .find_map(|(known, session)| {
                Arc::ptr_eq(&known.upgrade()?, environment.filesystem_ref())
                    .then(|| session.upgrade())
                    .flatten()
            });
        let reader = match sftp {
            Some(session) => Reader::Sftp {
                session,
                path: native_path,
            },
            None => Reader::Sequential {
                filesystem: fs,
                path,
            },
        };
        let supports_range = matches!(reader, Reader::Sftp { .. });
        let port = self
            .listen()
            .await
            .map_err(|_| error("无法启动远程文件预览服务"))?;
        let preview_id = Uuid::new_v4();
        let mut url = url::Url::parse(&format!("http://127.0.0.1:{port}/preview/"))
            .map_err(|_| error("无法创建文件预览地址"))?;
        url.path_segments_mut()
            .map_err(|_| error("无法创建文件预览地址"))?
            .pop_if_empty()
            .push(&preview_id.to_string())
            .push(&name);
        if !ctx.jsonrpc_state.initialized(owner) {
            return Err(error("预览请求的连接已关闭"));
        }
        self.leases.lock().unwrap().insert(
            preview_id,
            Lease {
                owner,
                reader,
                size: metadata.size,
                mime: mime.clone(),
                touched: Instant::now(),
                closed: CancellationToken::new(),
            },
        );
        Ok(Descriptor {
            preview_id,
            url: url.into(),
            display_name: name,
            mime_type: mime,
            kind,
            context_mode: "single-file",
            size: metadata.size,
            charset,
            etag: None,
            supports_range,
        })
    }
}

pub(crate) async fn open(
    ctx: &JsonRpcContext,
    id: RequestId,
    owner: u64,
    params: OpenParams,
) -> JSONRPCMessage {
    match ctx
        .jsonrpc_state
        .remote_previews
        .open(ctx, owner, params)
        .await
    {
        Ok(descriptor) => jsonrpc_response(id, descriptor),
        Err(err) => jsonrpc_error(id, err),
    }
}

pub(crate) fn close(
    ctx: &JsonRpcContext,
    id: RequestId,
    owner: u64,
    params: CloseParams,
) -> JSONRPCMessage {
    let mut leases = ctx.jsonrpc_state.remote_previews.leases.lock().unwrap();
    if leases
        .get(&params.preview_id)
        .is_some_and(|lease| lease.owner == owner)
        && let Some(lease) = leases.remove(&params.preview_id)
    {
        lease.closed.cancel();
    }
    jsonrpc_response(id, ())
}

fn preview_kind(mime: &str) -> (&'static str, Option<&'static str>) {
    match mime {
        "application/pdf" => ("pdf", None),
        "image/svg+xml" => ("svg", None),
        "application/json" | "application/xml" | "application/javascript" => {
            ("text", Some("utf-8"))
        }
        mime if mime.starts_with("image/") => ("image", None),
        mime if mime.starts_with("video/") => ("video", None),
        mime if mime.starts_with("audio/") => ("audio", None),
        mime if mime.starts_with("text/") => ("text", Some("utf-8")),
        _ => ("binary", None),
    }
}

fn range(header: &str, size: u64) -> Option<std::ops::RangeInclusive<u64>> {
    let (first, last) = header.strip_prefix("bytes=")?.split_once('-')?;
    let limit = size.checked_sub(1)?;
    let (start, end) = match (first.is_empty(), last.is_empty()) {
        (true, false) => (size.saturating_sub(last.parse::<u64>().ok()?), limit),
        (false, true) => (first.parse().ok()?, limit),
        (false, false) => (first.parse().ok()?, last.parse::<u64>().ok()?.min(limit)),
        (true, true) => return None,
    };
    (start <= end).then_some(start..=end)
}

fn cors(response: &mut Response) {
    let headers = response.headers_mut();
    // 地址只绑定回环；随机票据是单文件授权，不能用它查看目录或替换路径。
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        "Accept-Ranges, Content-Length, Content-Range"
            .parse()
            .unwrap(),
    );
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        "sandbox; default-src 'none'".parse().unwrap(),
    );
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
}

async fn cors_probe() -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    cors(&mut response);
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        "GET, HEAD, OPTIONS".parse().unwrap(),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        "Range".parse().unwrap(),
    );
    response
}

async fn serve(
    State(leases): State<Leases>,
    Path((id, _name)): Path<(Uuid, String)>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let lease = leases
        .lock()
        .unwrap()
        .get_mut(&id)
        .filter(|lease| !lease.closed.is_cancelled() && lease.touched.elapsed() < IDLE_LEASE)
        .map(|lease| {
            lease.touched = Instant::now();
            lease.clone()
        });
    let Some(lease) = lease else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let seekable = matches!(lease.reader, Reader::Sftp { .. });
    let requested = match (seekable, headers.get(header::RANGE)) {
        (true, Some(value)) => match value
            .to_str()
            .ok()
            .and_then(|value| range(value, lease.size))
        {
            Some(range) => Some(range),
            None => {
                let mut response = (
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    [(header::CONTENT_RANGE, format!("bytes */{}", lease.size))],
                )
                    .into_response();
                cors(&mut response);
                return response;
            }
        },
        _ => None,
    };
    let (start, len) = match &requested {
        Some(range) => (*range.start(), range.end() - range.start() + 1),
        None => (0, lease.size),
    };
    let mut response = Response::builder()
        .status(if requested.is_some() {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header(header::CONTENT_TYPE, &lease.mime)
        .header(header::CONTENT_LENGTH, len)
        .header(
            header::ACCEPT_RANGES,
            if seekable { "bytes" } else { "none" },
        );
    if let Some(range) = requested {
        response = response.header(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", range.start(), range.end(), lease.size),
        );
    }
    let body = if method == Method::HEAD || len == 0 {
        Body::empty()
    } else {
        let stream = tokio::select! {
            _ = lease.closed.cancelled() => return StatusCode::NOT_FOUND.into_response(),
            stream = read(lease.reader, start, len) => stream,
        };
        match stream {
            Ok(stream) => Body::from_stream(stream.take_until(lease.closed.cancelled_owned())),
            Err(_) => {
                let mut response = StatusCode::BAD_GATEWAY.into_response();
                cors(&mut response);
                return response;
            }
        }
    };
    let mut response = response.body(body).unwrap();
    cors(&mut response);
    response
}

async fn read(
    reader: Reader,
    start: u64,
    len: u64,
) -> io::Result<futures_util::stream::BoxStream<'static, io::Result<bytes::Bytes>>> {
    match reader {
        Reader::Sftp { session, path } => {
            let mut file = session.open(path).await.map_err(io::Error::other)?;
            if start > 0 {
                file.seek(io::SeekFrom::Start(start)).await?;
            }
            Ok(ReaderStream::with_capacity(file.take(len), BUFFER_SIZE).boxed())
        }
        Reader::Sequential { filesystem, path } => {
            // 公共 ExecutorFileSystem 目前只提供从起点读取的流，不宣称支持 Range。
            let stream = filesystem.read_file_stream(&path, None).await?;
            Ok(futures_util::stream::try_unfold(
                (stream, len),
                |(mut stream, remaining)| async move {
                    if remaining == 0 {
                        return Ok(None);
                    }
                    let chunk = stream
                        .next()
                        .await
                        .transpose()?
                        .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
                    let count = (chunk.len() as u64).min(remaining) as usize;
                    Ok(Some((
                        chunk.slice(..count),
                        (stream, remaining - count as u64),
                    )))
                },
            )
            .boxed())
        }
    }
}

#[cfg(test)]
mod tests;
