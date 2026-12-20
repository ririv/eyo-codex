use std::convert::Infallible;
use std::net::TcpListener;

use axum::Json;
use axum::Router;
use axum::response::Sse;
use axum::response::sse::Event;
use axum::routing::get;
use axum::routing::post;
use thiserror::Error;
use tokio::task::JoinHandle;
use tokio::time::Duration;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::IntervalStream;

use crate::app::global_state::GlobalCoreState;

#[derive(Debug)]
pub(crate) struct HttpServerHandle {
    shutdown: tokio::sync::oneshot::Sender<()>,
    join_handle: JoinHandle<()>,
}

#[derive(Debug, Error)]
pub enum HttpServerError {
    #[error("HTTP server already running")]
    AlreadyRunning,
    #[error("HTTP server not running")]
    NotRunning,
    #[error("Failed to bind HTTP server: {0}")]
    BindFailed(#[from] std::io::Error),
}

pub fn start_http_server(
    state: &mut GlobalCoreState,
    bind_addr: String,
) -> Result<(), HttpServerError> {
    if state.http_server.is_some() {
        return Err(HttpServerError::AlreadyRunning);
    }

    let std_listener = TcpListener::bind(bind_addr)?;
    std_listener
        .set_nonblocking(true)
        .map_err(HttpServerError::BindFailed)?;
    let listener =
        tokio::net::TcpListener::from_std(std_listener).map_err(HttpServerError::BindFailed)?;

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
    let app = build_router();
    let join_handle = state.rt.handle().spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    state.http_server = Some(HttpServerHandle {
        shutdown: shutdown_tx,
        join_handle,
    });
    Ok(())
}

pub fn stop_http_server(state: &mut GlobalCoreState) -> Result<(), HttpServerError> {
    let Some(handle) = state.http_server.take() else {
        return Err(HttpServerError::NotRunning);
    };

    let _ = handle.shutdown.send(());
    state.rt.handle().spawn(async move {
        let _ = handle.join_handle.await;
    });
    Ok(())
}

fn build_router() -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/echo", post(echo))
        .route("/stream", get(stream))
}

async fn health() -> &'static str {
    "ok"
}

async fn echo(Json(value): Json<serde_json::Value>) -> Json<serde_json::Value> {
    Json(value)
}

async fn stream() -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let interval = tokio::time::interval(Duration::from_secs(1));
    let mut idx: usize = 0;
    let stream = IntervalStream::new(interval).map(move |_| {
        let event = Event::default().data(format!("tick-{idx}"));
        idx += 1;
        Ok(event)
    });
    Sse::new(stream)
}
