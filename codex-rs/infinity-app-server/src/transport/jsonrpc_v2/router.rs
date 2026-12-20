use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use crate::transport::jsonrpc_v2::METHOD_NOT_FOUND_ERROR_CODE;
use crate::transport::jsonrpc_v2::PARSE_ERROR_CODE;
use crate::transport::jsonrpc_v2::handlers;
use crate::transport::jsonrpc_v2::jsonrpc_error;
use crate::transport::jsonrpc_v2::jsonrpc_response;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ExperimentalApi;
use codex_app_server_protocol::JSONRPCError;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::JSONRPCMessage;
use codex_app_server_protocol::JSONRPCNotification;
use codex_app_server_protocol::JSONRPCRequest;
use codex_app_server_protocol::JSONRPCResponse;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::ThreadStartedNotification;
use serde_json::Value as JsonValue;
use std::collections::HashSet;
use tokio::runtime::Handle;

#[allow(dead_code)]
async fn handle_jsonrpc(
    ctx: &JsonRpcContext,
    payload: &str,
) -> Result<Option<JSONRPCMessage>, JSONRPCMessage> {
    handle_jsonrpc_for_connection(ctx, payload, 0).await
}

async fn handle_jsonrpc_for_connection(
    ctx: &JsonRpcContext,
    payload: &str,
    connection_id: u64,
) -> Result<Option<JSONRPCMessage>, JSONRPCMessage> {
    let message = match serde_json::from_str::<JSONRPCMessage>(payload) {
        Ok(message) => message,
        Err(err) => {
            let error = JSONRPCError {
                error: JSONRPCErrorError {
                    code: PARSE_ERROR_CODE,
                    message: format!("Parse error: {err}"),
                    data: None,
                },
                id: RequestId::Integer(0),
            };
            return Err(JSONRPCMessage::Error(error));
        }
    };

    match message {
        JSONRPCMessage::Request(request) => {
            Ok(Some(handle_request(ctx, request, connection_id).await))
        }
        JSONRPCMessage::Notification(notification) => {
            handle_notification(ctx, notification).await;
            Ok(None)
        }
        JSONRPCMessage::Response(response) => {
            handlers::approvals::handle_response(ctx, response, connection_id).await;
            Ok(None)
        }
        JSONRPCMessage::Error(error) => {
            super::client_errors::handle_client_error(ctx, error, connection_id).await;
            Ok(None)
        }
    }
}

pub async fn handle_jsonrpc_to_payload(
    ctx: &JsonRpcContext,
    payload: &str,
) -> Result<Option<String>, crate::transport::error::RpcBridgeError> {
    handle_jsonrpc_to_payload_for_connection(ctx, payload, 0).await
}

pub async fn handle_jsonrpc_to_payload_for_connection(
    ctx: &JsonRpcContext,
    payload: &str,
    connection_id: u64,
) -> Result<Option<String>, crate::transport::error::RpcBridgeError> {
    match handle_jsonrpc_for_connection(ctx, payload, connection_id).await {
        Ok(Some(message)) | Err(message) => serde_json::to_string(&message)
            .map(Some)
            .map_err(crate::transport::error::RpcBridgeError::from),
        Ok(None) => Ok(None),
    }
}

async fn handle_request(
    ctx: &JsonRpcContext,
    request: JSONRPCRequest,
    connection_id: u64,
) -> JSONRPCMessage {
    let request_id = request.id.clone();
    let request_json = match serde_json::to_value(&request) {
        Ok(value) => value,
        Err(err) => {
            return jsonrpc_error(
                request_id,
                JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: format!("Invalid request: {err}"),
                    data: None,
                },
            );
        }
    };
    let codex_request = match serde_json::from_value::<ClientRequest>(request_json) {
        Ok(value) => value,
        Err(err) => {
            return jsonrpc_error(
                request_id,
                JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: format!("Invalid request: {err}"),
                    data: None,
                },
            );
        }
    };
    let connection_state = ctx.jsonrpc_state.connection_state(connection_id);
    if let Err(error) = super::initialization::validate(&codex_request, &connection_state) {
        return jsonrpc_error(request_id, error);
    }
    if let Some(reason) = codex_request.experimental_reason()
        && !connection_state.experimental_api_enabled
    {
        return jsonrpc_error(
            request_id,
            JSONRPCErrorError {
                code: INVALID_PARAMS_ERROR_CODE,
                message: codex_app_server_protocol::experimental_required_message(reason),
                data: None,
            },
        );
    }
    match codex_request {
        ClientRequest::Initialize { request_id, params } => {
            let (experimental_api_enabled, opted_out_notification_methods) =
                match params.capabilities {
                    Some(capabilities) => (
                        capabilities.experimental_api,
                        capabilities
                            .opt_out_notification_methods
                            .unwrap_or_default()
                            .into_iter()
                            .collect(),
                    ),
                    None => (false, HashSet::new()),
                };
            let codex_home = match codex_utils_absolute_path::AbsolutePathBuf::from_absolute_path(
                ctx.codex_home.clone(),
            ) {
                Ok(path) => path,
                Err(err) => {
                    return jsonrpc_error(
                        request_id,
                        JSONRPCErrorError {
                            code: INTERNAL_ERROR_CODE,
                            message: format!("failed to resolve codex home: {err}"),
                            data: None,
                        },
                    );
                }
            };
            let result = serde_json::to_value(codex_app_server_protocol::InitializeResponse {
                user_agent: "infinity-app-server".to_string(),
                platform_family: std::env::consts::FAMILY.to_string(),
                platform_os: std::env::consts::OS.to_string(),
                codex_home,
            })
            .unwrap_or(JsonValue::Null);
            if let Err(error) = ctx.jsonrpc_state.initialize_connection(
                connection_id,
                experimental_api_enabled,
                opted_out_notification_methods,
            ) {
                return jsonrpc_error(request_id, error);
            }
            JSONRPCMessage::Response(JSONRPCResponse {
                id: request_id,
                result,
            })
        }
        ClientRequest::ThreadStart { request_id, params } => {
            match handlers::thread::handle_thread_start(ctx, params).await {
                Ok(response) => {
                    let thread_id = response.thread.id.clone();
                    ctx.jsonrpc_state
                        .ensure_connection_thread_subscription(connection_id, thread_id.as_str());
                    ctx.jsonrpc_state.send_notification_for_thread(
                        ServerNotification::ThreadStarted(ThreadStartedNotification {
                            thread: response.thread.clone(),
                        }),
                        thread_id.as_str(),
                    );
                    jsonrpc_response(request_id, response)
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadResume { request_id, params } => {
            let thread_id = params.thread_id.clone();
            match handlers::thread::handle_thread_resume(ctx, params).await {
                Ok(response) => {
                    ctx.jsonrpc_state
                        .ensure_connection_thread_subscription(connection_id, thread_id.as_str());
                    ctx.jsonrpc_state.send_notification_for_thread(
                        ServerNotification::ThreadStarted(ThreadStartedNotification {
                            thread: response.thread.clone(),
                        }),
                        thread_id.as_str(),
                    );
                    jsonrpc_response(request_id, response)
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadList { request_id, params } => {
            match handlers::thread::handle_thread_list(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadLoadedList { request_id, params } => {
            match handlers::thread::handle_thread_loaded_list(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadRead { request_id, params } => {
            match handlers::thread::handle_thread_read(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadTurnsList { request_id, params } => {
            match handlers::thread::handle_thread_turns_list(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadUnsubscribe { request_id, params } => {
            match handlers::thread::handle_thread_unsubscribe(ctx, connection_id, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadFork { request_id, params } => {
            match handlers::thread_admin::handle_thread_fork(ctx, params).await {
                Ok(response) => {
                    let thread_id = response.thread.id.clone();
                    ctx.jsonrpc_state
                        .ensure_connection_thread_subscription(connection_id, thread_id.as_str());
                    ctx.jsonrpc_state.send_notification_for_thread(
                        ServerNotification::ThreadStarted(ThreadStartedNotification {
                            thread: response.thread.clone(),
                        }),
                        thread_id.as_str(),
                    );
                    jsonrpc_response(request_id, response)
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadArchive { request_id, params } => {
            match handlers::thread_admin::handle_thread_archive(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadDelete { request_id, params } => {
            match handlers::thread_admin::handle_thread_delete(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadSetName { request_id, params } => {
            match handlers::thread_admin::handle_thread_set_name(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadUnarchive { request_id, params } => {
            match handlers::thread_admin::handle_thread_unarchive(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadCompactStart { request_id, params } => {
            match handlers::thread_admin::handle_thread_compact_start(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadBackgroundTerminalsClean { request_id, params } => {
            match handlers::thread_admin::handle_thread_background_terminals_clean(ctx, params)
                .await
            {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadBackgroundTerminalsList { request_id, params } => {
            match handlers::background_terminals::list(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadBackgroundTerminalsTerminate { request_id, params } => {
            match handlers::background_terminals::terminate(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadRevert { request_id, params } => {
            let thread_id = params.thread_id.clone();
            match handlers::thread::handle_thread_revert(ctx, params).await {
                Ok(response) => {
                    ctx.jsonrpc_state
                        .ensure_connection_thread_subscription(connection_id, thread_id.as_str());
                    jsonrpc_response(request_id, response)
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::TurnStart { request_id, params } => {
            let thread_id = params.thread_id.clone();
            match handlers::turn::handle_turn_start(ctx, params).await {
                Ok(response) => {
                    ctx.jsonrpc_state
                        .ensure_connection_thread_subscription(connection_id, thread_id.as_str());
                    jsonrpc_response(request_id, response)
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::TurnSteer { request_id, params } => {
            let thread_id = params.thread_id.clone();
            match handlers::turn_advanced::handle_turn_steer(ctx, params).await {
                Ok(response) => {
                    ctx.jsonrpc_state
                        .ensure_connection_thread_subscription(connection_id, thread_id.as_str());
                    jsonrpc_response(request_id, response)
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ModelList { request_id, params } => {
            match handlers::capabilities::handle_model_list(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::CollaborationModeList { request_id, params } => {
            match handlers::capabilities::handle_collaboration_mode_list(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::SkillsList { request_id, params } => {
            match handlers::capabilities::handle_skills_list(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::SkillsConfigWrite { request_id, params } => {
            match handlers::skills::handle_skills_config_write(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::FsReadFile { request_id, params } => {
            match handlers::fs::handle_fs_read_file(params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::FsWriteFile { request_id, params } => {
            match handlers::fs::handle_fs_write_file(params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::FsReadDirectory { request_id, params } => {
            match handlers::fs::handle_fs_read_directory(params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::AppsList { request_id, params } => {
            match handlers::apps::handle_apps_list(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ExperimentalFeatureList { request_id, params } => {
            match handlers::experimental::handle_experimental_feature_list(params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::MockExperimentalMethod { request_id, params } => {
            match handlers::experimental::handle_mock_experimental_method(params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ReviewStart { request_id, params } => {
            match handlers::turn_advanced::handle_review_start(ctx, params).await {
                Ok(response) => {
                    ctx.jsonrpc_state.ensure_connection_thread_subscription(
                        connection_id,
                        response.review_thread_id.as_str(),
                    );
                    jsonrpc_response(request_id, response)
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::LoginAccount { request_id, params } => {
            match handlers::account::handle_account_login_start(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::CancelLoginAccount { request_id, params } => {
            match handlers::account::handle_account_login_cancel(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::LogoutAccount { request_id, params } => {
            match handlers::account::handle_account_logout(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::GetAccount { request_id, params } => {
            match handlers::account::handle_account_read(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::GetAccountRateLimits { request_id, params } => {
            match handlers::account::handle_account_rate_limits_read(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::FeedbackUpload { request_id, params } => {
            match handlers::system_ops::handle_feedback_upload(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::EnvironmentInfo { request_id, params } => {
            match handlers::environment::handle_environment_info(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::EnvironmentStatus { request_id, params } => {
            match handlers::environment::handle_environment_status(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::OneOffCommandExec { request_id, params } => {
            match handlers::system_ops::handle_command_exec(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ConfigRead { request_id, params } => {
            match handlers::config::handle_config_read(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ConfigValueWrite { request_id, params } => {
            match handlers::config::handle_config_value_write(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ConfigBatchWrite { request_id, params } => {
            match handlers::config::handle_config_batch_write(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ConfigRequirementsRead { request_id, params } => {
            match handlers::config::handle_config_requirements_read(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::McpServerStatusList { request_id, params } => {
            match handlers::capabilities::handle_mcp_server_status_list(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::McpServerOauthLogin { request_id, params } => {
            match handlers::capabilities::handle_mcp_server_oauth_login(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::McpServerRefresh { request_id, params } => {
            match handlers::capabilities::handle_mcp_server_refresh(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::TurnInterrupt { request_id, params } => {
            match handlers::turn::handle_turn_interrupt(ctx, params).await {
                Ok(response) => jsonrpc_response(request_id, response),
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadRealtimeStart { request_id, params } => {
            let thread_id = params.thread_id.clone();
            match handlers::thread_realtime::handle_thread_realtime_start(ctx, params).await {
                Ok(response) => {
                    ctx.jsonrpc_state
                        .ensure_connection_thread_subscription(connection_id, thread_id.as_str());
                    jsonrpc_response(request_id, response)
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadRealtimeAppendAudio { request_id, params } => {
            let thread_id = params.thread_id.clone();
            match handlers::thread_realtime::handle_thread_realtime_append_audio(ctx, params).await
            {
                Ok(response) => {
                    ctx.jsonrpc_state
                        .ensure_connection_thread_subscription(connection_id, thread_id.as_str());
                    jsonrpc_response(request_id, response)
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadRealtimeAppendText { request_id, params } => {
            let thread_id = params.thread_id.clone();
            match handlers::thread_realtime::handle_thread_realtime_append_text(ctx, params).await {
                Ok(response) => {
                    ctx.jsonrpc_state
                        .ensure_connection_thread_subscription(connection_id, thread_id.as_str());
                    jsonrpc_response(request_id, response)
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        ClientRequest::ThreadRealtimeStop { request_id, params } => {
            let thread_id = params.thread_id.clone();
            match handlers::thread_realtime::handle_thread_realtime_stop(ctx, params).await {
                Ok(response) => {
                    ctx.jsonrpc_state
                        .ensure_connection_thread_subscription(connection_id, thread_id.as_str());
                    jsonrpc_response(request_id, response)
                }
                Err(error) => jsonrpc_error(request_id, error),
            }
        }
        _ => jsonrpc_error(
            request_id,
            JSONRPCErrorError {
                code: METHOD_NOT_FOUND_ERROR_CODE,
                message: format!("Method not supported: {}", request.method),
                data: None,
            },
        ),
    }
}

async fn handle_notification(_ctx: &JsonRpcContext, _notification: JSONRPCNotification) {}

pub(crate) async fn run_on_runtime<T, F, E>(handle: &Handle, fut: F) -> Result<T, String>
where
    T: Send + 'static,
    F: std::future::Future<Output = Result<T, E>> + Send + 'static,
    E: ToString + Send + 'static,
{
    handle
        .spawn(fut)
        .await
        .map_err(|err| err.to_string())?
        .map_err(|err| err.to_string())
}
