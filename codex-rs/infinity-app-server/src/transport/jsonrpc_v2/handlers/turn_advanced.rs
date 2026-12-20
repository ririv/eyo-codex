use super::turn::additional_context_to_core;
use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_REQUEST_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::TurnItemsView;
use codex_app_server_protocol::TurnStartedNotification;
use codex_app_server_protocol::TurnStatus;
use codex_protocol::ThreadId;
use codex_protocol::protocol::Op;
use codex_protocol::turn_input::NotSubmittedReason;
use codex_protocol::turn_input::SteerSubmission;
use codex_protocol::turn_input::TurnInput;
use codex_protocol::turn_input::TurnInputRequest;
use codex_protocol::user_input::UserInput as CoreUserInput;

pub async fn handle_turn_steer(
    ctx: &JsonRpcContext,
    params: v2::TurnSteerParams,
) -> Result<v2::TurnSteerResponse, JSONRPCErrorError> {
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;
    let thread = ctx
        .thread_manager
        .get_thread(thread_id)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: err.to_string(),
            data: None,
        })?;
    let items: Vec<CoreUserInput> = params
        .input
        .into_iter()
        .map(v2::UserInput::into_core)
        .collect();
    let turn_id = thread
        .steer_turn(
            TurnInputRequest::new(TurnInput::UserInput {
                content: items,
                client_id: params.client_user_message_id,
            })
            .with_additional_context(additional_context_to_core(params.additional_context))
            .with_responses_metadata(params.responsesapi_client_metadata)
            .with_responses_metadata_patch(params.responsesapi_client_metadata_patch),
            params.expected_turn_id,
        )
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("failed to steer turn: {err}"),
            data: None,
        })?;
    let turn_id = match turn_id {
        SteerSubmission::Steered { turn_id } => turn_id,
        SteerSubmission::NotSubmitted { reason } => {
            return Err(match reason {
                NotSubmittedReason::ServerDraining => JSONRPCErrorError {
                    code: INVALID_REQUEST_ERROR_CODE,
                    message: "Server is draining; retry after reconnecting".to_string(),
                    data: None,
                },
                NotSubmittedReason::Superseded
                | NotSubmittedReason::NoActiveTurn
                | NotSubmittedReason::NotIdle
                | NotSubmittedReason::PendingTriggerTurn
                | NotSubmittedReason::PlanMode => JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: "no active turn to steer".to_string(),
                    data: None,
                },
                NotSubmittedReason::ExpectedTurnMismatch { expected, actual } => {
                    JSONRPCErrorError {
                        code: INVALID_PARAMS_ERROR_CODE,
                        message: format!(
                            "expected active turn id `{expected}` but found `{actual}`"
                        ),
                        data: None,
                    }
                }
                NotSubmittedReason::EmptyInput => JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: "input must not be empty".to_string(),
                    data: None,
                },
                NotSubmittedReason::ActiveTurnNotSteerable { turn_kind } => JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: format!("active turn `{turn_kind:?}` cannot be steered"),
                    data: None,
                },
                NotSubmittedReason::ActiveTurnOutputSchemaMismatch => JSONRPCErrorError {
                    code: INVALID_PARAMS_ERROR_CODE,
                    message: "active turn uses a different output schema".to_string(),
                    data: None,
                },
            });
        }
    };
    Ok(v2::TurnSteerResponse { turn_id })
}
pub async fn handle_review_start(
    ctx: &JsonRpcContext,
    params: v2::ReviewStartParams,
) -> Result<v2::ReviewStartResponse, JSONRPCErrorError> {
    let thread_id =
        ThreadId::from_string(params.thread_id.as_str()).map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Invalid thread id: {err}"),
            data: None,
        })?;
    let thread = ctx
        .thread_manager
        .get_thread(thread_id)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: err.to_string(),
            data: None,
        })?;

    let review_request = codex_protocol::protocol::ReviewRequest {
        target: match params.target {
            v2::ReviewTarget::UncommittedChanges => {
                codex_protocol::protocol::ReviewTarget::UncommittedChanges
            }
            v2::ReviewTarget::BaseBranch { branch } => {
                codex_protocol::protocol::ReviewTarget::BaseBranch { branch }
            }
            v2::ReviewTarget::Commit { sha, title } => {
                codex_protocol::protocol::ReviewTarget::Commit { sha, title }
            }
            v2::ReviewTarget::Custom { instructions } => {
                codex_protocol::protocol::ReviewTarget::Custom { instructions }
            }
        },
        user_facing_hint: None,
    };
    let turn_id = thread
        .submit(Op::Review { review_request })
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("failed to start review: {err}"),
            data: None,
        })?;

    let turn = Turn {
        id: turn_id,
        root_turn_id: None,
        items: Vec::new(),
        items_view: TurnItemsView::NotLoaded,
        status: TurnStatus::InProgress,
        error: None,
        started_at: None,
        completed_at: None,
        duration_ms: None,
    };
    ctx.jsonrpc_state
        .send_notification(ServerNotification::TurnStarted(TurnStartedNotification {
            thread_id: params.thread_id.clone(),
            turn: turn.clone(),
        }));
    Ok(v2::ReviewStartResponse {
        turn,
        review_thread_id: params.thread_id,
    })
}
