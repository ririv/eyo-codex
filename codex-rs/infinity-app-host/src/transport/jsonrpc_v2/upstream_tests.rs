use super::*;
use codex_app_server_protocol::JSONRPCResponse;
use codex_app_server_protocol::{
    ServerNotification, ServerNotificationEnvelope, ServerRequestPayload,
    ServerRequestResolvedNotification, ToolRequestUserInputParams,
};
use codex_app_server_transport::{OutgoingError, QueuedOutgoingMessage};
use serde_json::json;

#[tokio::test]
async fn embedded_connection_drains_a_full_queue_without_disconnecting() {
    let (state, mut rx) = transport();
    let lease = state.upstream.connect(UNIFFI_CONNECTION_ID).await.unwrap();
    let Some(TransportEvent::ConnectionOpened {
        writer,
        disconnect_sender,
        ..
    }) = rx.try_recv().ok()
    else {
        panic!("预期建立内嵌连接");
    };
    assert!(disconnect_sender.is_none());
    let message = || {
        OutgoingMessage::Error(OutgoingError {
            id: RequestId::Integer(7),
            error: JSONRPCErrorError {
                code: -32602,
                message: "test".into(),
                data: None,
            },
        })
    };
    for _ in 0..CHANNEL_CAPACITY {
        writer
            .try_send(QueuedOutgoingMessage::new(message()))
            .unwrap();
    }
    let (written, drained) = oneshot::channel();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        writer
            .send(QueuedOutgoingMessage {
                message: message(),
                write_complete_tx: Some(written),
            })
            .await
            .unwrap();
        drained.await.unwrap();
    })
    .await
    .unwrap();
    assert!(!lease.is_cancelled());
}

#[tokio::test]
async fn embedded_event_stream_closure_is_reported_to_the_host_listener() {
    struct Listener(mpsc::UnboundedSender<String>);
    impl super::super::JsonRpcEventListener for Listener {
        fn on_event(&self, message: String) {
            self.0.send(message).unwrap();
        }
    }
    let (state, mut rx) = transport();
    let (notify, mut received) = mpsc::unbounded_channel();
    state
        .hub()
        .set_listener_for_connection(UNIFFI_CONNECTION_ID, Arc::new(Listener(notify)));
    state.upstream.connect(UNIFFI_CONNECTION_ID).await.unwrap();
    let (_, writer) = opened(&mut rx).await;
    drop(writer);
    let notification = tokio::time::timeout(std::time::Duration::from_secs(2), received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&notification).unwrap()["method"],
        "host/appServerDisconnected"
    );
    assert!(matches!(
        rx.try_recv(),
        Ok(TransportEvent::ConnectionClosed {
            connection_id: ConnectionId(UNIFFI_CONNECTION_ID)
        })
    ));
}

fn transport() -> (Arc<JsonRpcState>, mpsc::Receiver<TransportEvent>) {
    let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
    let home = tempfile::tempdir().unwrap();
    let state = Arc::new(JsonRpcState::new(
        UpstreamTransport::new(tx),
        crate::storage::ModelConnections::open(home.path()).unwrap(),
    ));
    state.upstream.bind(&state);
    (state, rx)
}

async fn opened(
    rx: &mut mpsc::Receiver<TransportEvent>,
) -> (u64, mpsc::Sender<QueuedOutgoingMessage>) {
    match rx.recv().await.unwrap() {
        TransportEvent::ConnectionOpened {
            connection_id,
            writer,
            ..
        } => (connection_id.0, writer),
        other => panic!("预期建立连接：{other:?}"),
    }
}

fn request(id: i64) -> JSONRPCRequest {
    JSONRPCRequest {
        id: RequestId::Integer(id),
        method: "account/read".into(),
        params: Some(json!({})),
        trace: None,
    }
}

#[tokio::test]
async fn upstream_cancellation_closes_the_transport_lease_and_pending_requests() {
    let (state, mut rx) = transport();
    let lease = state.upstream.connect(5).await.unwrap();
    let (_, _writer) = opened(&mut rx).await;
    let pending = {
        let state = Arc::clone(&state);
        tokio::spawn(async move { state.upstream.request(5, request(7)).await })
    };
    assert!(matches!(
        rx.recv().await,
        Some(TransportEvent::IncomingMessage { .. })
    ));
    lease.cancel();
    let response = tokio::time::timeout(std::time::Duration::from_secs(2), pending)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(response, JSONRPCMessage::Error(_)));
    assert!(matches!(
        rx.recv().await,
        Some(TransportEvent::ConnectionClosed {
            connection_id: ConnectionId(5)
        })
    ));
    assert!(!state.upstream.connections.lock().await.contains_key(&5));
}

#[tokio::test]
async fn same_request_id_is_isolated_between_connections() {
    let (state, mut rx) = transport();
    let first = {
        let state = state.clone();
        tokio::spawn(async move { state.upstream.request(1, request(7)).await })
    };
    let (id, writer1) = opened(&mut rx).await;
    assert_eq!(id, 1);
    assert!(matches!(
        rx.recv().await,
        Some(TransportEvent::IncomingMessage {
            connection_id: ConnectionId(1),
            ..
        })
    ));
    let second = {
        let state = state.clone();
        tokio::spawn(async move { state.upstream.request(2, request(7)).await })
    };
    let (id, writer2) = opened(&mut rx).await;
    assert_eq!(id, 2);
    assert!(matches!(
        rx.recv().await,
        Some(TransportEvent::IncomingMessage {
            connection_id: ConnectionId(2),
            ..
        })
    ));
    for (writer, message) in [(writer2, "second"), (writer1, "first")] {
        writer
            .send(QueuedOutgoingMessage::new(OutgoingMessage::Error(
                OutgoingError {
                    id: RequestId::Integer(7),
                    error: JSONRPCErrorError {
                        code: -32602,
                        message: message.into(),
                        data: None,
                    },
                },
            )))
            .await
            .unwrap();
    }
    assert_eq!(
        serde_json::to_value(first.await.unwrap()).unwrap()["error"]["message"],
        "first"
    );
    assert_eq!(
        serde_json::to_value(second.await.unwrap()).unwrap()["error"]["message"],
        "second"
    );
    state.upstream.disconnect(1).await;
    state.upstream.disconnect(2).await;
}

#[test]
fn permission_approval_is_restorable_until_resolved() {
    let (state, _rx) = transport();
    let thread = codex_protocol::ThreadId::new();
    let raw = json!({
        "id": 37,
        "method": "item/permissions/requestApproval",
        "params": {
            "threadId": thread.to_string(),
            "turnId": "turn",
            "itemId": "permission",
            "startedAtMs": 123,
            "environmentId": "ssh:test",
            "cwd": "/workspace",
            "reason": "test",
            "permissions": { "network": { "enabled": true }, "fileSystem": null }
        }
    });
    state.observe(5, &serde_json::from_value(raw.clone()).unwrap());

    let pending = state.pending_interactions(5, &[thread]);
    assert_eq!(pending.len(), 1);
    assert_eq!(serde_json::to_value(&pending[0]).unwrap(), raw);
    assert!(state.pending_interactions(6, &[thread]).is_empty());
    assert!(
        state
            .pending_interactions(5, &[codex_protocol::ThreadId::new()])
            .is_empty()
    );

    let resolved = serde_json::from_value(json!({
        "method": "serverRequest/resolved",
        "params": { "threadId": thread.to_string(), "requestId": 37 }
    }))
    .unwrap();
    state.observe(5, &resolved);
    assert!(state.pending_interactions(5, &[thread]).is_empty());
}

#[test]
fn mcp_recovery_only_indexes_modes_the_page_can_display() {
    let (state, _rx) = transport();
    let thread = codex_protocol::ThreadId::new();
    let request = |id, mut params: serde_json::Value| {
        params["threadId"] = json!(thread.to_string());
        params["serverName"] = json!("test-server");
        params["_meta"] = serde_json::Value::Null;
        serde_json::from_value(json!({
            "id": id,
            "method": "mcpServer/elicitation/request",
            "params": params
        }))
        .unwrap()
    };
    state.observe(
        5,
        &request(
            1,
            json!({
                "mode": "form", "message": "test",
                "requestedSchema": { "type": "object", "properties": {} }
            }),
        ),
    );
    state.observe(5, &request(2, json!({
        "mode": "url", "message": "test", "url": "https://example.test", "elicitationId": "test"
    })));
    state.observe(
        5,
        &request(
            3,
            json!({
                "mode": "openai/form", "message": "test", "requestedSchema": {}
            }),
        ),
    );
    state.observe(5, &request(4, json!({
        "mode": "openai/userVerification", "title": "test", "description": "test", "challenge": "opaque"
    })));
    state.observe(
        5,
        &request(
            5,
            json!({
                "mode": "openaiForm", "message": "test", "requestedSchema": {}
            }),
        ),
    );
    assert_eq!(
        state
            .pending_interactions(5, &[thread])
            .iter()
            .map(|request| request.id().clone())
            .collect::<Vec<_>>(),
        vec![
            RequestId::Integer(1),
            RequestId::Integer(2),
            RequestId::Integer(3)
        ],
    );
}

#[tokio::test]
async fn server_request_replies_are_translated_and_resolution_clears_sidecar() {
    let (state, mut rx) = transport();
    state.upstream.connect(5).await.unwrap();
    let (_, writer) = opened(&mut rx).await;
    let thread = codex_protocol::ThreadId::new();
    let request = ServerRequestPayload::ToolRequestUserInput(ToolRequestUserInputParams {
        thread_id: thread.to_string(),
        turn_id: "turn".into(),
        item_id: "question".into(),
        questions: vec![],
        is_blocking: true,
        auto_resolution_ms: None,
    })
    .request_with_id(RequestId::Integer(9));
    writer
        .send(QueuedOutgoingMessage::new(OutgoingMessage::Request(
            request,
        )))
        .await
        .unwrap();
    let pending = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let pending = state.pending_interactions(5, &[thread]);
            if !pending.is_empty() {
                break pending;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(state.pending_interactions(6, &[thread]).is_empty());
    let public_id = pending[0].id().clone();
    assert_ne!(public_id, RequestId::Integer(9));
    state
        .upstream
        .send(
            5,
            JSONRPCMessage::Response(JSONRPCResponse {
                id: public_id.clone(),
                result: json!({"answers":{}}),
            }),
        )
        .await
        .unwrap();
    let Some(TransportEvent::IncomingMessage {
        message: JSONRPCMessage::Response(reply),
        ..
    }) = rx.recv().await
    else {
        panic!("预期转发回复")
    };
    assert_eq!(reply.id, RequestId::Integer(9));
    writer
        .send(QueuedOutgoingMessage::new(
            OutgoingMessage::AppServerNotification(ServerNotificationEnvelope {
                notification: ServerNotification::ServerRequestResolved(
                    ServerRequestResolvedNotification {
                        thread_id: thread.to_string(),
                        request_id: RequestId::Integer(9),
                    },
                ),
                emitted_at_ms: Some(123),
            }),
        ))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !state.pending_interactions(5, &[thread]).is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        state
            .resolved_interactions(
                5,
                vec![super::super::state::InteractionReference {
                    thread_id: thread,
                    request_id: public_id
                }]
            )
            .len()
            == 1
    );
    state.upstream.disconnect(5).await;
}

#[tokio::test]
async fn previous_runtime_request_ids_are_not_accepted() {
    let (first, _) = transport();
    let (second, _) = transport();
    let id = first.upstream.external_id(&RequestId::Integer(1));
    assert_eq!(
        first.upstream.internal_id(&id).unwrap(),
        RequestId::Integer(1)
    );
    assert!(second.upstream.internal_id(&id).is_err());
}

#[tokio::test]
async fn closing_an_old_lease_does_not_close_replacement_connection() {
    let (state, mut rx) = transport();
    state.upstream.connect(0).await.unwrap();
    let _first = opened(&mut rx).await;
    let old = state.upstream.connections.lock().await[&0].clone();
    state.upstream.disconnect(0).await;
    assert!(matches!(
        rx.recv().await,
        Some(TransportEvent::ConnectionClosed { .. })
    ));
    state.upstream.connect(0).await.unwrap();
    let _second = opened(&mut rx).await;
    state.upstream.disconnect_current(0, &old).await;
    assert!(state.upstream.connections.lock().await.contains_key(&0));
    state.upstream.disconnect(0).await;
}
