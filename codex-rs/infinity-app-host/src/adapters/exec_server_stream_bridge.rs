use axum::Router;
use axum::extract::State;
use axum::extract::ws::Message;
use axum::extract::ws::WebSocket;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use futures_util::SinkExt;
use futures_util::StreamExt;
use log::warn;
use std::net::TcpListener;
#[cfg(unix)]
use std::os::fd::FromRawFd;
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream as StdUnixStream;
use std::sync::Arc;
use thiserror::Error;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncRead;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWrite;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_JSONRPC_MESSAGE_LEN: usize = 64 * 1024 * 1024;

trait ExecServerByteStream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T> ExecServerByteStream for T where T: AsyncRead + AsyncWrite + Unpin + Send {}

type BoxedExecServerByteStream = Box<dyn ExecServerByteStream>;

#[derive(Debug, Error)]
pub enum ExecServerStreamBridgeError {
    #[error("invalid exec-server stream file descriptor `{0}`")]
    InvalidFileDescriptor(i32),
    #[cfg(not(unix))]
    #[error("exec-server stream bridges require a Unix platform")]
    UnsupportedPlatform,
    #[error("failed to configure exec-server stream: {0}")]
    ConfigureStream(#[source] std::io::Error),
    #[error("failed to bind exec-server stream bridge: {0}")]
    Bind(#[source] std::io::Error),
}

pub struct ExecServerStreamBridge {
    websocket_url: String,
    shutdown: CancellationToken,
    server_task: JoinHandle<()>,
    ssh_session: Option<Arc<super::ssh_execution_provider::AuthenticatedSshSession>>,
}

impl ExecServerStreamBridge {
    pub fn start_owned_file_descriptor(
        runtime_handle: &tokio::runtime::Handle,
        raw_file_descriptor: i32,
    ) -> Result<Self, ExecServerStreamBridgeError> {
        if raw_file_descriptor < 0 {
            return Err(ExecServerStreamBridgeError::InvalidFileDescriptor(
                raw_file_descriptor,
            ));
        }
        #[cfg(unix)]
        {
            let stream = stream_from_owned_file_descriptor(raw_file_descriptor)?;
            Self::start_stream(runtime_handle, stream)
        }
        #[cfg(not(unix))]
        {
            let _ = runtime_handle;
            Err(ExecServerStreamBridgeError::UnsupportedPlatform)
        }
    }

    pub fn start_stream<S>(
        runtime_handle: &tokio::runtime::Handle,
        stream: S,
    ) -> Result<Self, ExecServerStreamBridgeError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .map_err(ExecServerStreamBridgeError::Bind)?;
        let address = listener
            .local_addr()
            .map_err(ExecServerStreamBridgeError::Bind)?;
        listener
            .set_nonblocking(true)
            .map_err(ExecServerStreamBridgeError::Bind)?;

        let token = Uuid::new_v4().simple().to_string();
        let route = format!("/{token}");
        let websocket_url = format!("ws://127.0.0.1:{}/{token}", address.port());
        let shutdown = CancellationToken::new();
        let state = Arc::new(BridgeState {
            stream: Mutex::new(Some(Box::new(stream))),
            shutdown: shutdown.clone(),
        });
        let router = Router::new()
            .route(route.as_str(), get(upgrade_stream))
            .with_state(state);
        let server_shutdown = shutdown.clone();
        let server_task = {
            let _runtime_guard = runtime_handle.enter();
            let listener = tokio::net::TcpListener::from_std(listener)
                .map_err(ExecServerStreamBridgeError::Bind)?;
            runtime_handle.spawn(async move {
                if let Err(error) = axum::serve(listener, router)
                    .with_graceful_shutdown(server_shutdown.clone().cancelled_owned())
                    .await
                {
                    warn!("exec-server stream bridge stopped with an error: {error}");
                }
            })
        };

        Ok(Self {
            websocket_url,
            shutdown,
            server_task,
            ssh_session: None,
        })
    }

    pub(crate) fn with_ssh_session(
        mut self,
        session: Arc<super::ssh_execution_provider::AuthenticatedSshSession>,
    ) -> Self {
        self.ssh_session = Some(session);
        self
    }

    pub fn websocket_url(&self) -> &str {
        &self.websocket_url
    }
}

impl Drop for ExecServerStreamBridge {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.server_task.abort();
    }
}

pub fn close_owned_file_descriptor(raw_file_descriptor: i32) {
    if raw_file_descriptor < 0 {
        return;
    }
    #[cfg(unix)]
    {
        // SAFETY: 调用方声明该描述符的唯一所有权已经转移给 Rust。
        drop(unsafe { OwnedFd::from_raw_fd(raw_file_descriptor) });
    }
    #[cfg(not(unix))]
    {
        let _ = raw_file_descriptor;
    }
}

#[cfg(unix)]
fn stream_from_owned_file_descriptor(
    raw_file_descriptor: i32,
) -> Result<UnixStream, ExecServerStreamBridgeError> {
    // SAFETY: 调用方通过 Android ParcelFileDescriptor.detachFd 转移唯一所有权。
    let owned_file_descriptor = unsafe { OwnedFd::from_raw_fd(raw_file_descriptor) };
    let stream = StdUnixStream::from(owned_file_descriptor);
    stream
        .set_nonblocking(true)
        .map_err(ExecServerStreamBridgeError::ConfigureStream)?;
    UnixStream::from_std(stream).map_err(ExecServerStreamBridgeError::ConfigureStream)
}

struct BridgeState {
    stream: Mutex<Option<BoxedExecServerByteStream>>,
    shutdown: CancellationToken,
}

async fn upgrade_stream(
    State(state): State<Arc<BridgeState>>,
    websocket: WebSocketUpgrade,
) -> impl IntoResponse {
    let stream = state.stream.lock().await.take();
    match stream {
        Some(stream) => websocket
            .on_upgrade(move |socket| bridge_stream(socket, stream, state.shutdown.clone()))
            .into_response(),
        None => (StatusCode::CONFLICT, "exec-server stream already attached").into_response(),
    }
}

async fn bridge_stream(
    websocket: WebSocket,
    stream: BoxedExecServerByteStream,
    shutdown: CancellationToken,
) {
    if let Err(error) = copy_messages(websocket, stream, &shutdown).await {
        warn!("exec-server stream bridge connection ended: {error}");
    }
    shutdown.cancel();
}

async fn copy_messages(
    websocket: WebSocket,
    stream: BoxedExecServerByteStream,
    shutdown: &CancellationToken,
) -> Result<(), std::io::Error> {
    let (mut websocket_writer, mut websocket_reader) = websocket.split();
    let (stream_reader, mut stream_writer) = tokio::io::split(stream);
    let mut stream_reader = BufReader::new(stream_reader);
    let mut line = String::new();

    loop {
        tokio::select! {
            () = shutdown.cancelled() => break,
            read = read_line_with_limit(&mut stream_reader, &mut line) => {
                if read? == 0 {
                    break;
                }
                websocket_writer
                    .send(Message::Text(line.clone().into()))
                    .await
                    .map_err(std::io::Error::other)?;
                line.clear();
            }
            message = websocket_reader.next() => {
                match message {
                    Some(Ok(Message::Text(text))) => {
                        write_message(&mut stream_writer, text.as_bytes()).await?;
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        write_message(&mut stream_writer, bytes.as_ref()).await?;
                    }
                    Some(Ok(Message::Ping(bytes))) => {
                        websocket_writer
                            .send(Message::Pong(bytes))
                            .await
                            .map_err(std::io::Error::other)?;
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(error)) => return Err(std::io::Error::other(error)),
                }
            }
        }
    }
    let _ = stream_writer.shutdown().await;
    Ok(())
}

async fn read_line_with_limit<R>(
    reader: &mut BufReader<R>,
    line: &mut String,
) -> Result<usize, std::io::Error>
where
    R: tokio::io::AsyncRead + Unpin,
{
    line.clear();
    let limit = u64::try_from(MAX_JSONRPC_MESSAGE_LEN + 1).unwrap_or(u64::MAX);
    let count = reader.take(limit).read_line(line).await?;
    if line.len() > MAX_JSONRPC_MESSAGE_LEN {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "exec-server JSON-RPC message exceeds 64 MiB",
        ));
    }
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    Ok(count)
}

async fn write_message<W>(writer: &mut W, message: &[u8]) -> Result<(), std::io::Error>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    if message.len() > MAX_JSONRPC_MESSAGE_LEN {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "exec-server JSON-RPC message exceeds 64 MiB",
        ));
    }
    writer.write_all(message).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::SinkExt;
    use futures_util::StreamExt;
    use tokio::io::AsyncBufReadExt;
    use tokio::io::AsyncWriteExt;
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message as TungsteniteMessage;

    #[tokio::test]
    async fn forwards_messages_in_both_directions_without_interpreting_json() {
        let (host_stream, provider_stream) = tokio::io::duplex(4096);
        let bridge =
            ExecServerStreamBridge::start_stream(&tokio::runtime::Handle::current(), host_stream)
                .expect("start bridge");
        let (mut websocket, _) = connect_async(bridge.websocket_url())
            .await
            .expect("connect websocket");
        let (provider_reader, mut provider_writer) = tokio::io::split(provider_stream);
        let mut provider_reader = BufReader::new(provider_reader);

        let request = r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#;
        websocket
            .send(TungsteniteMessage::Text(request.into()))
            .await
            .expect("send request");
        let mut request_line = String::new();
        provider_reader
            .read_line(&mut request_line)
            .await
            .expect("read request");
        assert_eq!(request_line, format!("{request}\n"));

        let response = r#"{"jsonrpc":"2.0","id":1,"result":{"opaque":true}}"#;
        provider_writer
            .write_all(format!("{response}\n").as_bytes())
            .await
            .expect("write response");
        let message = websocket
            .next()
            .await
            .expect("response frame")
            .expect("valid response frame");
        assert_eq!(message, TungsteniteMessage::Text(response.into()));
    }
}
