use super::*;
use crate::transport::jsonrpc_v2::JsonRpcEventListener;
use tokio::sync::mpsc;

struct Events(mpsc::UnboundedSender<Value>);

impl JsonRpcEventListener for Events {
    fn on_event(&self, message: String) {
        self.0
            .send(serde_json::from_str(&message).unwrap())
            .unwrap();
    }
}

fn setup() -> (
    Arc<AppUiTools>,
    ClientTools,
    Arc<JsonRpcEventHub>,
    mpsc::UnboundedReceiver<Value>,
    Binding,
) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let hub = Arc::new(JsonRpcEventHub::new());
    hub.set_listener_for_connection(3, Arc::new(Events(sender)));
    let tools = Arc::new(AppUiTools::default());
    let shared = ClientTools::default();
    let binding = Binding::new(3);
    attach_fixture(&tools, &shared, binding);
    (tools, shared, hub, receiver, binding)
}

fn attach_fixture(tools: &AppUiTools, shared: &ClientTools, binding: Binding) {
    let registration = shared
        .register(
            Vec::new(),
            |_| true,
            Arc::new(WebCallback {
                state: Weak::new(),
                binding,
            }),
        )
        .unwrap();
    tools.0.lock().unwrap().attach(
        shared,
        Attachment {
            binding,
            registration,
        },
    );
}

#[tokio::test]
async fn only_the_connection_that_received_the_call_can_reply() {
    let (tools, _shared, hub, mut messages, binding) = setup();
    let call = tokio::spawn({
        let tools = tools.clone();
        async move {
            tools
                .execute(&hub, binding, json!({"tool": "get_client_info"}))
                .await
        }
    });
    let request = messages.recv().await.unwrap();
    assert_eq!(request["method"], CALL_METHOD);
    let reply = serde_json::from_value(json!({
        "id": request["id"],
        "result": {"success": true, "contentItems": []},
    }))
    .unwrap();
    assert!(tools.accept_reply(8, &reply));
    assert_eq!(tools.0.lock().unwrap().pending.len(), 1);
    assert!(tools.accept_reply(3, &reply));
    assert!(call.await.unwrap().unwrap().success);
    assert!(tools.0.lock().unwrap().pending.is_empty());
}

#[tokio::test]
async fn disconnect_releases_pending_calls_and_removes_catalog() {
    let (tools, shared, hub, mut messages, binding) = setup();
    let call = tokio::spawn({
        let tools = tools.clone();
        let hub = hub.clone();
        async move { tools.execute(&hub, binding, json!({})).await }
    });
    messages.recv().await.unwrap();
    tools.remove_connection(&shared, binding.connection);
    assert_eq!(call.await.unwrap().unwrap_err(), "Web 工具所属连接已断开");
    assert!(tools.0.lock().unwrap().attached.is_empty());
    assert!(tools.execute(&hub, binding, json!({})).await.is_err());
}

#[tokio::test]
async fn replacing_a_registration_does_not_dispatch_old_calls_to_its_replacement() {
    let (tools, shared, hub, mut messages, binding) = setup();
    let call = tokio::spawn({
        let tools = tools.clone();
        let hub = hub.clone();
        async move { tools.execute(&hub, binding, json!({})).await }
    });
    messages.recv().await.unwrap();
    let replacement = Binding::new(binding.connection);
    attach_fixture(&tools, &shared, replacement);
    assert!(call.await.unwrap().is_err());
    assert!(tools.execute(&hub, binding, json!({})).await.is_err());
    assert!(messages.try_recv().is_err());
    assert!(tools.0.lock().unwrap().is_current(replacement));
}
