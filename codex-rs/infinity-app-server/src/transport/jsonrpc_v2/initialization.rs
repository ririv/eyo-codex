use super::INVALID_REQUEST_ERROR_CODE;
use super::state::ConnectionState;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::JSONRPCErrorError;

pub(super) fn validate(
    request: &ClientRequest,
    state: &ConnectionState,
) -> Result<(), JSONRPCErrorError> {
    let message = match (request, state.initialized) {
        (ClientRequest::Initialize { .. }, true) => "Already initialized",
        (ClientRequest::Initialize { .. }, false) => return Ok(()),
        (_, true) => return Ok(()),
        (_, false) => "Not initialized",
    };
    Err(JSONRPCErrorError {
        code: INVALID_REQUEST_ERROR_CODE,
        message: message.into(),
        data: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::JsonRpcState;
    use serde_json::json;

    fn request(method: &str) -> ClientRequest {
        let params = if method == "initialize" {
            json!({"clientInfo":{"name":"legacy-test","version":"1"}})
        } else {
            json!({})
        };
        serde_json::from_value(json!({"id":1,"method":method,"params":params})).unwrap()
    }

    #[test]
    fn a_new_connection_accepts_initialize_but_not_standard_requests() {
        let state = JsonRpcState::new();
        let connection = state.connection_state(1);
        assert!(validate(&request("initialize"), &connection).is_ok());
        let error = validate(&request("thread/loaded/list"), &connection).unwrap_err();
        assert_eq!(error.code, INVALID_REQUEST_ERROR_CODE);
        assert_eq!(error.message, "Not initialized");
    }

    #[test]
    fn an_initialized_connection_rejects_reinitialization_without_changing_capabilities() {
        let state = JsonRpcState::new();
        state
            .initialize_connection(1, true, Default::default())
            .unwrap();
        state.ensure_connection_thread_subscription(1, "thread");
        let error = validate(&request("initialize"), &state.connection_state(1)).unwrap_err();
        assert_eq!(error.code, INVALID_REQUEST_ERROR_CODE);
        assert_eq!(error.message, "Already initialized");
        assert!(state.connection_state(1).experimental_api_enabled);
        assert!(
            state
                .initialize_connection(1, false, Default::default())
                .is_err()
        );
        assert!(state.connection_state(1).experimental_api_enabled);
        assert!(state.connection_subscribed_to(1, "thread"));
        assert!(validate(&request("thread/loaded/list"), &state.connection_state(1)).is_ok());
    }

    #[test]
    fn concurrent_initialize_requests_have_only_one_winner() {
        let state = JsonRpcState::new();
        let ready = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let initialize = || {
                ready.wait();
                state.initialize_connection(1, true, Default::default())
            };
            let first = scope.spawn(initialize);
            let second = scope.spawn(initialize);
            let results = [first.join().unwrap(), second.join().unwrap()];
            assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
            let error = results.into_iter().find_map(Result::err).unwrap();
            assert_eq!(error.code, INVALID_REQUEST_ERROR_CODE);
            assert_eq!(error.message, "Already initialized");
        });
    }
}
