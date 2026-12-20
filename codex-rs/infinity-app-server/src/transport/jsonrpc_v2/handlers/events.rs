use crate::domain::session::SessionCallback;
use crate::domain::session::turns_cache::ThreadTurnsCache;
use crate::transport::jsonrpc_v2::JsonRpcState;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::CommandExecutionRequestApprovalParams;
use codex_app_server_protocol::DynamicToolCallParams;
use codex_app_server_protocol::DynamicToolCallStatus;
use codex_app_server_protocol::EnvironmentConnectionNotification;
use codex_app_server_protocol::FileChangeRequestApprovalParams;
use codex_app_server_protocol::HookCompletedNotification;
use codex_app_server_protocol::HookStartedNotification;
use codex_app_server_protocol::ItemStartedNotification;
use codex_app_server_protocol::McpServerElicitationRequestParams;
use codex_app_server_protocol::McpServerStartupState;
use codex_app_server_protocol::McpServerStatusUpdatedNotification;
use codex_app_server_protocol::RawResponseCompletedNotification;
use codex_app_server_protocol::RawResponseItemCompletedNotification;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::ServerRequestPayload;
use codex_app_server_protocol::TerminalInteractionNotification;
use codex_app_server_protocol::ThreadItem;
use codex_app_server_protocol::ThreadQueueChangedNotification;
use codex_app_server_protocol::ThreadTokenUsageUpdatedNotification;
use codex_app_server_protocol::Turn;
use codex_app_server_protocol::TurnCompletedNotification;
use codex_app_server_protocol::TurnDiffUpdatedNotification;
use codex_app_server_protocol::TurnItemsView;
use codex_app_server_protocol::TurnPlanUpdatedNotification;
use codex_app_server_protocol::TurnStartedNotification;
use codex_app_server_protocol::TurnStatus;
use codex_core::ThreadManager;
use codex_protocol::ThreadId;
use codex_protocol::protocol::Event;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::RealtimeEvent;
use codex_protocol::protocol::TurnDiffEvent;
use codex_shell_command::parse_command::shlex_join;
use std::sync::Arc;
use tokio::runtime::Handle;

pub struct JsonRpcSessionCallback {
    state: Arc<JsonRpcState>,
    thread_manager: Arc<ThreadManager>,
    rt_handle: Handle,
}

impl JsonRpcSessionCallback {
    pub fn new(
        state: Arc<JsonRpcState>,
        thread_manager: Arc<ThreadManager>,
        rt_handle: Handle,
    ) -> Self {
        Self {
            state,
            thread_manager,
            rt_handle,
        }
    }

    fn submit_mcp_server_elicitation_response(
        &self,
        thread_id: ThreadId,
        server_name: String,
        request_id: codex_protocol::mcp::RequestId,
        response: v2::McpServerElicitationRequestResponse,
    ) {
        let thread_manager = self.thread_manager.clone();
        self.rt_handle.spawn(async move {
            if let Ok(thread) = thread_manager.get_thread(thread_id).await {
                let _ = thread
                    .submit(codex_protocol::protocol::Op::ResolveElicitation {
                        server_name,
                        request_id,
                        decision: response.action.to_core(),
                        content: response.content,
                        meta: response.meta,
                    })
                    .await;
            }
        });
    }
}

fn mcp_startup_update_notification(
    thread_id: Option<String>,
    name: String,
    status: codex_protocol::protocol::McpStartupStatus,
) -> McpServerStatusUpdatedNotification {
    let (status, error, failure_reason) = match status {
        codex_protocol::protocol::McpStartupStatus::Starting => {
            (McpServerStartupState::Starting, None, None)
        }
        codex_protocol::protocol::McpStartupStatus::Ready => {
            (McpServerStartupState::Ready, None, None)
        }
        codex_protocol::protocol::McpStartupStatus::Failed { error, reason } => (
            McpServerStartupState::Failed,
            Some(error),
            reason.map(Into::into),
        ),
        codex_protocol::protocol::McpStartupStatus::Cancelled => {
            (McpServerStartupState::Cancelled, None, None)
        }
    };
    McpServerStatusUpdatedNotification {
        thread_id,
        name,
        status,
        error,
        failure_reason,
    }
}

fn turn_aborted_notification(
    thread_id: String,
    turn_id: String,
    aborted: codex_protocol::protocol::TurnAbortedEvent,
) -> ServerNotification {
    ServerNotification::TurnCompleted(TurnCompletedNotification {
        thread_id,
        turn: Turn {
            id: turn_id,
            root_turn_id: aborted.root_turn_id,
            items: Vec::new(),
            items_view: TurnItemsView::NotLoaded,
            status: TurnStatus::Interrupted,
            error: None,
            started_at: aborted.started_at,
            completed_at: aborted.completed_at,
            duration_ms: aborted.duration_ms,
        },
    })
}

fn turn_completed_notification(
    thread_id: String,
    turn_id: String,
    completed: codex_protocol::protocol::TurnCompleteEvent,
) -> ServerNotification {
    // 轮次终态使用完成事件自身的信息；命令失败不能替代轮次错误来推断任务失败。
    ServerNotification::TurnCompleted(TurnCompletedNotification {
        thread_id,
        turn: Turn {
            id: turn_id,
            root_turn_id: completed.root_turn_id,
            items: Vec::new(),
            items_view: TurnItemsView::NotLoaded,
            status: if completed.error.is_some() {
                TurnStatus::Failed
            } else {
                TurnStatus::Completed
            },
            error: completed.error.map(|error| v2::TurnError {
                misalignment: error.misalignment.map(Into::into),
                message: error.message,
                codex_error_info: error.codex_error_info.map(Into::into),
                additional_details: None,
            }),
            started_at: completed.started_at,
            completed_at: completed.completed_at,
            duration_ms: completed.duration_ms,
        },
    })
}

pub struct CombinedSessionCallback {
    jsonrpc: JsonRpcSessionCallback,
    turns_cache: Arc<ThreadTurnsCache>,
}

impl CombinedSessionCallback {
    pub(crate) fn new(
        state: Arc<JsonRpcState>,
        thread_manager: Arc<ThreadManager>,
        rt_handle: Handle,
        turns_cache: Arc<ThreadTurnsCache>,
    ) -> Self {
        Self {
            jsonrpc: JsonRpcSessionCallback::new(state, thread_manager, rt_handle),
            turns_cache,
        }
    }
}

impl SessionCallback for CombinedSessionCallback {
    fn on_event(&self, thread_id: ThreadId, event: Event, from_replay: bool) {
        // 历史快照不能跨实时事件复用，否则断线重连会把旧正文和旧运行状态读回来。
        if !from_replay {
            self.turns_cache.remove(&thread_id.to_string());
        }
        self.jsonrpc.on_event(thread_id, event, from_replay);
    }

    fn on_replay_snapshot(
        &self,
        thread_id: ThreadId,
        snapshot: &crate::domain::session::replay::ThreadEventSnapshot,
    ) {
        self.jsonrpc.on_replay_snapshot(thread_id, snapshot);
        self.turns_cache
            .put(thread_id.to_string(), snapshot.turns.clone());
    }
}

impl SessionCallback for JsonRpcSessionCallback {
    fn on_event(&self, thread_id: ThreadId, event: Event, _from_replay: bool) {
        // UI 正文和工具生命周期统一走 app-server v2 notification。
        let thread_id_str = thread_id.to_string();
        match event.msg {
            EventMsg::AuthRecoveryStarted(recovery) => {
                self.state.send_notification_for_thread(
                    ServerNotification::AuthRecoveryStarted(v2::AuthRecoveryNotification {
                        thread_id: thread_id_str.clone(),
                        turn_id: event.id,
                        provider: recovery.provider,
                        message: recovery.message,
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::AuthRecoveryCompleted(recovery) => {
                self.state.send_notification_for_thread(
                    ServerNotification::AuthRecoveryCompleted(v2::AuthRecoveryNotification {
                        thread_id: thread_id_str.clone(),
                        turn_id: event.id,
                        provider: recovery.provider,
                        message: recovery.message,
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::TurnStarted(started) => {
                self.state.update_turn_id(&thread_id_str, event.id.clone());
                let turn = Turn {
                    id: event.id,
                    root_turn_id: started.root_turn_id,
                    items: Vec::new(),
                    items_view: TurnItemsView::NotLoaded,
                    status: TurnStatus::InProgress,
                    error: None,
                    started_at: started.started_at,
                    completed_at: None,
                    duration_ms: None,
                };
                self.state.send_notification_for_thread(
                    ServerNotification::TurnStarted(TurnStartedNotification {
                        thread_id: thread_id_str.clone(),
                        turn,
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::TurnComplete(completed) => {
                self.state.resolve_turn_interactions(&thread_id, &event.id);
                self.state.send_notification_for_thread(
                    turn_completed_notification(thread_id_str.clone(), event.id, completed),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::TurnAborted(aborted) => {
                self.state.resolve_turn_interactions(&thread_id, &event.id);
                self.state.send_notification_for_thread(
                    turn_aborted_notification(thread_id_str.clone(), event.id, aborted),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::HookStarted(hook) => {
                self.state.send_notification_for_thread(
                    ServerNotification::HookStarted(HookStartedNotification {
                        thread_id: thread_id_str.clone(),
                        turn_id: hook.turn_id,
                        run: hook.run.into(),
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::HookCompleted(hook) => {
                self.state.send_notification_for_thread(
                    ServerNotification::HookCompleted(HookCompletedNotification {
                        thread_id: thread_id_str.clone(),
                        turn_id: hook.turn_id,
                        run: hook.run.into(),
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::Error(err) => {
                let turn_error = v2::TurnError {
                    misalignment: err.misalignment.map(Into::into),
                    message: err.message,
                    codex_error_info: err.codex_error_info.map(v2::CodexErrorInfo::from),
                    additional_details: None,
                };
                self.state.send_notification_for_thread(
                    ServerNotification::Error(v2::ErrorNotification {
                        error: turn_error,
                        will_retry: false,
                        thread_id: thread_id_str.clone(),
                        turn_id: event.id,
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::StreamError(err) => {
                let turn_error = v2::TurnError {
                    misalignment: None,
                    message: err.message,
                    codex_error_info: err.codex_error_info.map(v2::CodexErrorInfo::from),
                    additional_details: err.additional_details,
                };
                let turn_id = self.state.last_turn_id(&thread_id_str).unwrap_or_default();
                self.state.send_notification_for_thread(
                    ServerNotification::Error(v2::ErrorNotification {
                        error: turn_error,
                        will_retry: true,
                        thread_id: thread_id_str.clone(),
                        turn_id,
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::ItemStarted(item) => {
                self.state
                    .update_turn_id(&thread_id_str, item.turn_id.clone());
                let payload = v2::ThreadItemPayload::from(item.item);
                if let v2::ThreadItemPayload::FileChange { id, .. } = &payload {
                    self.state.mark_file_change_item(&thread_id_str, id);
                }
                self.state.send_notification_for_thread(
                    ServerNotification::ItemStarted(v2::ItemStartedNotification::new(
                        thread_id_str.clone(),
                        item.turn_id,
                        payload,
                        item.started_at_ms,
                    )),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::ItemCompleted(item) => {
                self.state
                    .update_turn_id(&thread_id_str, item.turn_id.clone());
                let thread_item = ThreadItem::from(&item);
                self.state.send_notification_for_thread(
                    ServerNotification::ItemCompleted(v2::ItemCompletedNotification {
                        item: thread_item,
                        thread_id: thread_id_str.clone(),
                        turn_id: item.turn_id,
                        content_token_count: item.content_token_count,
                        completed_at_ms: item.completed_at_ms,
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::RawResponseItem(raw) => {
                if !self.state.is_thread_raw_events_enabled(&thread_id_str) {
                    return;
                }
                // RawResponseItem 只作为 raw/debug 通知转发，不能作为主转录来源。
                let turn_id = self.state.last_turn_id(&thread_id_str).unwrap_or_default();
                self.state.send_notification_for_thread(
                    ServerNotification::RawResponseItemCompleted(
                        RawResponseItemCompletedNotification {
                            thread_id: thread_id_str.clone(),
                            turn_id,
                            item: raw.item,
                        },
                    ),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::RawResponseCompleted(raw) => {
                if !self.state.is_thread_raw_events_enabled(&thread_id_str) {
                    return;
                }
                let turn_id = self.state.last_turn_id(&thread_id_str).unwrap_or_default();
                self.state.send_notification_for_thread(
                    ServerNotification::RawResponseCompleted(RawResponseCompletedNotification {
                        thread_id: thread_id_str.clone(),
                        turn_id,
                        response_id: raw.response_id,
                        usage: raw.token_usage.map(Into::into),
                        usage_metadata: raw.usage_metadata.map(Into::into),
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::PlanUpdate(update) => {
                let turn_id = self.state.last_turn_id(&thread_id_str).unwrap_or_default();
                self.state.send_notification_for_thread(
                    ServerNotification::TurnPlanUpdated(TurnPlanUpdatedNotification {
                        thread_id: thread_id_str.clone(),
                        turn_id,
                        explanation: update.explanation,
                        plan: update
                            .plan
                            .into_iter()
                            .map(v2::TurnPlanStep::from)
                            .collect(),
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::ThreadQueueChanged(queue) => {
                let queue_thread_id = queue.thread_id.to_string();
                self.state.send_notification_for_thread(
                    ServerNotification::ThreadQueueChanged(ThreadQueueChangedNotification {
                        thread_id: queue_thread_id.clone(),
                    }),
                    queue_thread_id.as_str(),
                );
            }
            EventMsg::PlanDelta(delta) => {
                let delta_thread_id = delta.thread_id.clone();
                self.state.send_notification_for_thread(
                    ServerNotification::PlanDelta(v2::PlanDeltaNotification {
                        thread_id: delta.thread_id,
                        turn_id: delta.turn_id,
                        item_id: delta.item_id,
                        delta: delta.delta,
                    }),
                    delta_thread_id.as_str(),
                );
            }
            msg @ (EventMsg::AgentMessageContentDelta(_)
            | EventMsg::ReasoningContentDelta(_)
            | EventMsg::ReasoningRawContentDelta(_)
            | EventMsg::AgentReasoningSectionBreak(_)) => {
                let notification = codex_app_server_protocol::item_event_to_server_notification(
                    msg,
                    thread_id_str.as_str(),
                    event.id.as_str(),
                );
                self.state
                    .send_notification_for_thread(notification, thread_id_str.as_str());
            }
            EventMsg::TerminalInteraction(ev) => {
                let turn_id = self.state.last_turn_id(&thread_id_str).unwrap_or_default();
                self.state.send_notification_for_thread(
                    ServerNotification::TerminalInteraction(TerminalInteractionNotification {
                        thread_id: thread_id_str.clone(),
                        turn_id,
                        item_id: ev.call_id,
                        process_id: ev.process_id,
                        stdin: ev.stdin,
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::ExecApprovalRequest(ev) => {
                let item_id = ev.effective_approval_id();
                let command_cwd = ev.cwd.clone();
                let command = shlex_join(&ev.command);
                let command_actions =
                    match codex_utils_absolute_path::AbsolutePathBuf::try_from(command_cwd) {
                        Ok(command_cwd) => ev
                            .parsed_cmd
                            .into_iter()
                            .map(|action| {
                                v2::CommandAction::from_core_with_cwd(action, &command_cwd)
                            })
                            .collect(),
                        Err(_) => vec![v2::CommandAction::Unknown {
                            command: command.clone(),
                        }],
                    };
                let params = CommandExecutionRequestApprovalParams {
                    kind: ev.kind.into(),
                    thread_id: thread_id_str.clone(),
                    turn_id: ev.turn_id,
                    item_id: ev.call_id.clone(),
                    started_at_ms: ev.started_at_ms,
                    approval_id: ev.approval_id.clone(),
                    environment_id: ev.environment_id.clone(),
                    reason: ev.reason,
                    network_approval_context: ev.network_approval_context.map(Into::into),
                    command: Some(command),
                    cwd: Some(ev.cwd),
                    command_actions: Some(command_actions),
                    additional_permissions: ev.additional_permissions.map(Into::into),
                    proposed_execpolicy_amendment: ev
                        .proposed_execpolicy_amendment
                        .map(v2::ExecPolicyAmendment::from),
                    proposed_network_policy_amendments: ev.proposed_network_policy_amendments.map(
                        |items| {
                            items
                                .into_iter()
                                .map(v2::NetworkPolicyAmendment::from)
                                .collect()
                        },
                    ),
                    available_decisions: ev.available_decisions.map(|items| {
                        items
                            .into_iter()
                            .map(v2::CommandExecutionApprovalDecision::from)
                            .collect()
                    }),
                };
                let request_id = self.state.next_request_id();
                self.state.remember_pending(
                    request_id.clone(),
                    crate::transport::jsonrpc_v2::PendingRequest::CommandApproval {
                        thread_id,
                        params: Box::new(params.clone()),
                        item_id,
                    },
                );
                self.state.send_request_for_thread(
                    ServerRequestPayload::CommandExecutionRequestApproval(params)
                        .request_with_id(request_id),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::NetworkApprovalResolved { approval_id } => {
                self.state.resolve_network_approval(thread_id, &approval_id);
            }
            // 私有审查会话不是 UI 可订阅线程，不把内部消息归入父会话。
            EventMsg::PrivateSessionEvent(_) => {}
            EventMsg::ApplyPatchApprovalRequest(ev) => {
                let params = FileChangeRequestApprovalParams {
                    thread_id: thread_id_str.clone(),
                    turn_id: ev.turn_id,
                    item_id: ev.call_id.clone(),
                    started_at_ms: ev.started_at_ms,
                    reason: ev.reason,
                    grant_root: ev.grant_root,
                };
                let request_id = self.state.next_request_id();
                self.state.remember_pending(
                    request_id.clone(),
                    crate::transport::jsonrpc_v2::PendingRequest::FileChangeApproval {
                        thread_id,
                        params: Box::new(params.clone()),
                        item_id: ev.call_id,
                    },
                );
                self.state.send_request_for_thread(
                    ServerRequestPayload::FileChangeRequestApproval(params)
                        .request_with_id(request_id),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::RequestUserInput(ev) => {
                let params = v2::ToolRequestUserInputParams {
                    thread_id: thread_id_str.clone(),
                    turn_id: ev.turn_id,
                    item_id: ev.call_id.clone(),
                    questions: ev
                        .questions
                        .into_iter()
                        .map(|question| v2::ToolRequestUserInputQuestion {
                            id: question.id,
                            header: question.header,
                            question: question.question,
                            is_other: question.is_other,
                            is_secret: question.is_secret,
                            options: question.options.map(|options| {
                                options
                                    .into_iter()
                                    .map(|opt| v2::ToolRequestUserInputOption {
                                        label: opt.label,
                                        description: opt.description,
                                    })
                                    .collect()
                            }),
                        })
                        .collect(),
                    is_blocking: ev.is_blocking,
                    auto_resolution_ms: None,
                };
                let request_id = self.state.next_request_id();
                self.state.remember_pending(
                    request_id.clone(),
                    crate::transport::jsonrpc_v2::PendingRequest::ToolUserInput {
                        thread_id,
                        params: Box::new(params.clone()),
                    },
                );
                self.state.send_request_for_thread(
                    ServerRequestPayload::ToolRequestUserInput(params).request_with_id(request_id),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::DynamicToolCallRequest(ev) => {
                self.state.send_notification_for_thread(
                    ServerNotification::ItemStarted(ItemStartedNotification::new(
                        thread_id_str.clone(),
                        ev.turn_id.clone(),
                        v2::ThreadItemPayload::DynamicToolCall {
                            id: ev.call_id.clone(),
                            namespace: ev.namespace.clone(),
                            tool: ev.tool.clone(),
                            arguments: ev.arguments.clone(),
                            status: DynamicToolCallStatus::InProgress,
                            content_items: None,
                            success: None,
                            duration_ms: None,
                        },
                        ev.started_at_ms,
                    )),
                    thread_id_str.as_str(),
                );
                let params = DynamicToolCallParams {
                    thread_id: thread_id_str.clone(),
                    turn_id: ev.turn_id.clone(),
                    call_id: ev.call_id.clone(),
                    namespace: ev.namespace,
                    tool: ev.tool,
                    arguments: ev.arguments,
                };
                let request_id = self.state.next_request_id();
                let dispatch = self.state.dispatch_dynamic_tool_request_for_thread(
                    request_id.clone(),
                    ServerRequestPayload::DynamicToolCall(params).request_with_id(request_id),
                    thread_id_str.as_str(),
                    crate::transport::jsonrpc_v2::state::DynamicToolCallRequest {
                        thread_id,
                        call_id: ev.call_id,
                    },
                );
                if let crate::transport::jsonrpc_v2::state::DynamicToolRequestDispatch::NotDelivered(
                    request,
                ) = dispatch
                {
                    crate::transport::jsonrpc_v2::dynamic_tool_requests::submit_dynamic_tool_call_failure(
                        self.thread_manager.clone(),
                        self.rt_handle.clone(),
                        request,
                        crate::transport::jsonrpc_v2::dynamic_tool_requests::DynamicToolCallFailure::NoRecipient,
                    );
                }
            }
            EventMsg::DynamicToolCallResponse(response) => {
                let notification = codex_app_server_protocol::item_event_to_server_notification(
                    EventMsg::DynamicToolCallResponse(response),
                    thread_id_str.as_str(),
                    event.id.as_str(),
                );
                self.state
                    .send_notification_for_thread(notification, thread_id_str.as_str());
            }
            EventMsg::ExecCommandBegin(exec) => {
                if matches!(
                    exec.source,
                    codex_protocol::protocol::ExecCommandSource::UnifiedExecInteraction
                ) {
                    return;
                }
                if self
                    .state
                    .mark_command_execution_item(thread_id_str.as_str(), exec.call_id.as_str())
                {
                    let notification = codex_app_server_protocol::item_event_to_server_notification(
                        EventMsg::ExecCommandBegin(exec),
                        thread_id_str.as_str(),
                        event.id.as_str(),
                    );
                    self.state
                        .send_notification_for_thread(notification, thread_id_str.as_str());
                }
            }
            EventMsg::ExecCommandOutputDelta(output) => {
                if self
                    .state
                    .is_command_execution_item(thread_id_str.as_str(), output.call_id.as_str())
                {
                    let notification = codex_app_server_protocol::item_event_to_server_notification(
                        EventMsg::ExecCommandOutputDelta(output),
                        thread_id_str.as_str(),
                        event.id.as_str(),
                    );
                    self.state
                        .send_notification_for_thread(notification, thread_id_str.as_str());
                }
            }
            EventMsg::ExecCommandEnd(exec) => {
                if matches!(
                    exec.source,
                    codex_protocol::protocol::ExecCommandSource::UnifiedExecInteraction
                ) {
                    return;
                }
                if self
                    .state
                    .unmark_command_execution_item(thread_id_str.as_str(), exec.call_id.as_str())
                {
                    let notification = codex_app_server_protocol::item_event_to_server_notification(
                        EventMsg::ExecCommandEnd(exec),
                        thread_id_str.as_str(),
                        event.id.as_str(),
                    );
                    self.state
                        .send_notification_for_thread(notification, thread_id_str.as_str());
                }
            }
            msg @ (EventMsg::CollabAgentSpawnBegin(_)
            | EventMsg::CollabAgentSpawnEnd(_)
            | EventMsg::CollabAgentInteractionBegin(_)
            | EventMsg::CollabAgentInteractionEnd(_)
            | EventMsg::CollabWaitingBegin(_)
            | EventMsg::CollabWaitingEnd(_)
            | EventMsg::CollabCloseBegin(_)
            | EventMsg::CollabCloseEnd(_)
            | EventMsg::CollabResumeBegin(_)
            | EventMsg::CollabResumeEnd(_)) => {
                let notification = codex_app_server_protocol::item_event_to_server_notification(
                    msg,
                    thread_id_str.as_str(),
                    event.id.as_str(),
                );
                self.state
                    .send_notification_for_thread(notification, thread_id_str.as_str());
            }
            EventMsg::ElicitationRequest(ev) => {
                let request_body = match v2::McpServerElicitationRequest::try_from(ev.request) {
                    Ok(request_body) => request_body,
                    Err(_err) => {
                        // 无效 schema 的错误正文可能包含外部 MCP 内容；只记关联标识。
                        log::error!(
                            "failed to parse MCP elicitation schema server_name={} request_id={:?}",
                            ev.server_name,
                            ev.id
                        );
                        self.submit_mcp_server_elicitation_response(
                            thread_id,
                            ev.server_name,
                            ev.id,
                            v2::McpServerElicitationRequestResponse {
                                action: v2::McpServerElicitationAction::Cancel,
                                content: None,
                                meta: None,
                            },
                        );
                        return;
                    }
                };
                let params = McpServerElicitationRequestParams {
                    thread_id: thread_id_str.clone(),
                    turn_id: ev.turn_id,
                    server_name: ev.server_name.clone(),
                    request: request_body,
                };
                let request_id = self.state.next_request_id();
                self.state.remember_pending(
                    request_id.clone(),
                    crate::transport::jsonrpc_v2::PendingRequest::McpServerElicitation {
                        thread_id,
                        params: Box::new(params.clone()),
                        server_name: ev.server_name,
                        request_id: ev.id,
                    },
                );
                self.state.send_request_for_thread(
                    ServerRequestPayload::McpServerElicitationRequest(params)
                        .request_with_id(request_id),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::ElicitationAbandoned(ev) => {
                self.state
                    .resolve_mcp_elicitation(&thread_id, &ev.server_name, &ev.id);
            }
            EventMsg::TokenCount(token) => {
                let turn_id = self.state.last_turn_id(&thread_id_str).unwrap_or_default();
                if let Some(info) = token.info {
                    self.state.send_notification_for_thread(
                        ServerNotification::ThreadTokenUsageUpdated(
                            ThreadTokenUsageUpdatedNotification {
                                thread_id: thread_id_str.clone(),
                                turn_id,
                                token_usage: v2::ThreadTokenUsage::from(info),
                            },
                        ),
                        thread_id_str.as_str(),
                    );
                }
                if let Some(rate_limits) = token.rate_limits {
                    self.state
                        .send_notification(ServerNotification::AccountRateLimitsUpdated(
                            v2::AccountRateLimitsUpdatedNotification {
                                rate_limits: v2::RateLimitSnapshot::from(rate_limits),
                            },
                        ));
                }
            }
            EventMsg::McpStartupUpdate(update) => {
                self.state
                    .send_notification(ServerNotification::McpServerStatusUpdated(
                        mcp_startup_update_notification(
                            Some(thread_id_str),
                            update.server,
                            update.status,
                        ),
                    ));
            }
            EventMsg::McpStartupComplete(complete) => {
                for server in complete.ready {
                    self.state
                        .send_notification(ServerNotification::McpServerStatusUpdated(
                            McpServerStatusUpdatedNotification {
                                thread_id: Some(thread_id_str.clone()),
                                name: server,
                                status: McpServerStartupState::Ready,
                                error: None,
                                failure_reason: None,
                            },
                        ));
                }
                for failure in complete.failed {
                    self.state
                        .send_notification(ServerNotification::McpServerStatusUpdated(
                            McpServerStatusUpdatedNotification {
                                thread_id: Some(thread_id_str.clone()),
                                name: failure.server,
                                status: McpServerStartupState::Failed,
                                error: Some(failure.error),
                                failure_reason: None,
                            },
                        ));
                }
                for server in complete.cancelled {
                    self.state
                        .send_notification(ServerNotification::McpServerStatusUpdated(
                            McpServerStatusUpdatedNotification {
                                thread_id: Some(thread_id_str.clone()),
                                name: server,
                                status: McpServerStartupState::Cancelled,
                                error: None,
                                failure_reason: None,
                            },
                        ));
                }
            }
            EventMsg::EnvironmentConnected(event) => {
                self.state.send_notification_for_thread(
                    ServerNotification::EnvironmentConnected(EnvironmentConnectionNotification {
                        thread_id: thread_id_str.clone(),
                        environment_id: event.environment_id,
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::EnvironmentDisconnected(event) => {
                self.state.send_notification_for_thread(
                    ServerNotification::EnvironmentDisconnected(
                        EnvironmentConnectionNotification {
                            thread_id: thread_id_str.clone(),
                            environment_id: event.environment_id,
                        },
                    ),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::TurnDiff(TurnDiffEvent { unified_diff }) => {
                let turn_id = self.state.last_turn_id(&thread_id_str).unwrap_or_default();
                self.state.send_notification_for_thread(
                    ServerNotification::TurnDiffUpdated(TurnDiffUpdatedNotification {
                        thread_id: thread_id_str.clone(),
                        turn_id,
                        diff: unified_diff,
                    }),
                    thread_id_str.as_str(),
                );
            }
            msg @ EventMsg::PatchApplyUpdated(_) => {
                // 流式补丁是结构化快照，复用上游映射，不再生成废弃的文本输出通知。
                self.state.send_notification_for_thread(
                    v2::item_event_to_server_notification(msg, &thread_id_str, &event.id),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::ContextCompacted(_) => {
                // core 仍会为旧客户端发出该 deprecated 事件。
                // v2 UI 使用标准 item 生命周期：
                // ItemStarted/ItemCompleted(TurnItem::ContextCompaction) -> item/started / item/completed。
            }
            EventMsg::ThreadRolledBack(_) => {}
            EventMsg::RealtimeConversationStarted(ev) => {
                self.state.send_notification_for_thread(
                    ServerNotification::ThreadRealtimeStarted(
                        v2::ThreadRealtimeStartedNotification {
                            thread_id: thread_id_str.clone(),
                            realtime_session_id: ev.realtime_session_id,
                            version: ev.version,
                        },
                    ),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::RealtimeConversationSdp(ev) => {
                self.state.send_notification_for_thread(
                    ServerNotification::ThreadRealtimeSdp(v2::ThreadRealtimeSdpNotification {
                        thread_id: thread_id_str.clone(),
                        sdp: ev.sdp,
                    }),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::RealtimeConversationRealtime(ev) => match ev.payload {
                RealtimeEvent::HistoryItemStarted(item) => {
                    self.state.send_notification_for_thread(
                        ServerNotification::ThreadRealtimeItemStarted(
                            v2::ThreadRealtimeItemStartedNotification {
                                thread_id: thread_id_str.clone(),
                                item: item.into(),
                            },
                        ),
                        thread_id_str.as_str(),
                    );
                }
                RealtimeEvent::HistoryTranscriptDelta { item_id, delta } => {
                    self.state.send_notification_for_thread(
                        ServerNotification::ThreadRealtimeItemTranscriptDelta(
                            v2::ThreadRealtimeItemTranscriptDeltaNotification {
                                thread_id: thread_id_str.clone(),
                                item_id,
                                delta,
                            },
                        ),
                        thread_id_str.as_str(),
                    );
                }
                RealtimeEvent::HistoryItemCompleted(item) => {
                    self.state.send_notification_for_thread(
                        ServerNotification::ThreadRealtimeItemCompleted(
                            v2::ThreadRealtimeItemCompletedNotification {
                                thread_id: thread_id_str.clone(),
                                item: item.into(),
                            },
                        ),
                        thread_id_str.as_str(),
                    );
                }
                RealtimeEvent::SessionUpdated { .. } => {}
                RealtimeEvent::InputAudioSpeechStarted(event) => {
                    self.state.send_notification_for_thread(
                        ServerNotification::ThreadRealtimeItemAdded(
                            v2::ThreadRealtimeItemAddedNotification {
                                thread_id: thread_id_str.clone(),
                                item: serde_json::json!({
                                    "type": "input_audio_buffer.speech_started",
                                    "item_id": event.item_id,
                                }),
                            },
                        ),
                        thread_id_str.as_str(),
                    );
                }
                RealtimeEvent::InputTranscriptDelta(event) => {
                    self.state.send_notification_for_thread(
                        ServerNotification::ThreadRealtimeTranscriptDelta(
                            v2::ThreadRealtimeTranscriptDeltaNotification {
                                thread_id: thread_id_str.clone(),
                                role: "user".to_string(),
                                delta: event.delta,
                            },
                        ),
                        thread_id_str.as_str(),
                    );
                }
                RealtimeEvent::InputTranscriptDone(event) => {
                    self.state.send_notification_for_thread(
                        ServerNotification::ThreadRealtimeTranscriptDone(
                            v2::ThreadRealtimeTranscriptDoneNotification {
                                thread_id: thread_id_str.clone(),
                                role: "user".to_string(),
                                text: event.text,
                            },
                        ),
                        thread_id_str.as_str(),
                    );
                }
                RealtimeEvent::OutputTranscriptDelta(event) => {
                    self.state.send_notification_for_thread(
                        ServerNotification::ThreadRealtimeTranscriptDelta(
                            v2::ThreadRealtimeTranscriptDeltaNotification {
                                thread_id: thread_id_str.clone(),
                                role: "assistant".to_string(),
                                delta: event.delta,
                            },
                        ),
                        thread_id_str.as_str(),
                    );
                }
                RealtimeEvent::OutputTranscriptDone(event) => {
                    self.state.send_notification_for_thread(
                        ServerNotification::ThreadRealtimeTranscriptDone(
                            v2::ThreadRealtimeTranscriptDoneNotification {
                                thread_id: thread_id_str.clone(),
                                role: "assistant".to_string(),
                                text: event.text,
                            },
                        ),
                        thread_id_str.as_str(),
                    );
                }
                RealtimeEvent::AudioOut(frame) => self.state.send_notification_for_thread(
                    ServerNotification::ThreadRealtimeOutputAudioDelta(
                        v2::ThreadRealtimeOutputAudioDeltaNotification {
                            thread_id: thread_id_str.clone(),
                            audio: frame.into(),
                        },
                    ),
                    thread_id_str.as_str(),
                ),
                RealtimeEvent::ConversationItemAdded(item) => {
                    self.state.send_notification_for_thread(
                        ServerNotification::ThreadRealtimeItemAdded(
                            v2::ThreadRealtimeItemAddedNotification {
                                thread_id: thread_id_str.clone(),
                                item,
                            },
                        ),
                        thread_id_str.as_str(),
                    )
                }
                RealtimeEvent::ResponseCreated(_) => {}
                RealtimeEvent::ResponseCancelled(event) => {
                    self.state.send_notification_for_thread(
                        ServerNotification::ThreadRealtimeItemAdded(
                            v2::ThreadRealtimeItemAddedNotification {
                                thread_id: thread_id_str.clone(),
                                item: serde_json::json!({
                                    "type": "response.cancelled",
                                    "response_id": event.response_id,
                                }),
                            },
                        ),
                        thread_id_str.as_str(),
                    );
                }
                RealtimeEvent::ResponseDone(_) => {}
                RealtimeEvent::ConversationItemDone { .. } | RealtimeEvent::NoopRequested(_) => {}
                RealtimeEvent::HandoffRequested(handoff) => {
                    self.state.send_notification_for_thread(
                        ServerNotification::ThreadRealtimeItemAdded(
                            v2::ThreadRealtimeItemAddedNotification {
                                thread_id: thread_id_str.clone(),
                                item: serde_json::json!({
                                    "type": "handoff_request",
                                    "handoff_id": handoff.handoff_id,
                                    "item_id": handoff.item_id,
                                    "input_transcript": handoff.input_transcript,
                                    "active_transcript": handoff.active_transcript,
                                }),
                            },
                        ),
                        thread_id_str.as_str(),
                    );
                }
                RealtimeEvent::Error(message) => self.state.send_notification_for_thread(
                    ServerNotification::ThreadRealtimeError(v2::ThreadRealtimeErrorNotification {
                        thread_id: thread_id_str.clone(),
                        message,
                    }),
                    thread_id_str.as_str(),
                ),
            },
            EventMsg::RealtimeConversationClosed(ev) => {
                self.state.send_notification_for_thread(
                    ServerNotification::ThreadRealtimeClosed(
                        v2::ThreadRealtimeClosedNotification {
                            thread_id: thread_id_str.clone(),
                            reason: ev.reason,
                        },
                    ),
                    thread_id_str.as_str(),
                );
            }
            EventMsg::UserMessage(_)
            | EventMsg::AgentMessage(_)
            | EventMsg::AgentReasoning(_)
            | EventMsg::Warning(_)
            | EventMsg::GuardianWarning(_)
            | EventMsg::RealtimeConversationListVoicesResponse(_)
            | EventMsg::ModelReroute(_)
            | EventMsg::ModelVerification(_)
            | EventMsg::AgentReasoningRawContent(_)
            | EventMsg::SessionConfigured(_)
            | EventMsg::ThreadSettingsApplied(_)
            | EventMsg::TurnModerationMetadata(_)
            | EventMsg::SubAgentActivity(_)
            | EventMsg::ThreadGoalUpdated(_)
            | EventMsg::McpToolCallBegin(_)
            | EventMsg::McpToolCallEnd(_)
            | EventMsg::WebSearchBegin(_)
            | EventMsg::WebSearchEnd(_)
            | EventMsg::ImageGenerationBegin(_)
            | EventMsg::ImageGenerationEnd(_)
            | EventMsg::ViewImageToolCall(_)
            | EventMsg::RequestPermissions(_)
            | EventMsg::GuardianAssessment(_)
            | EventMsg::DeprecationNotice(_)
            | EventMsg::SafetyBuffering(_)
            | EventMsg::PatchApplyBegin(_)
            | EventMsg::PatchApplyEnd(_)
            | EventMsg::ShutdownComplete
            | EventMsg::EnteredReviewMode(_)
            | EventMsg::ExitedReviewMode(_) => {}
        }
    }

    fn on_replay_snapshot(
        &self,
        _thread_id: ThreadId,
        _snapshot: &crate::domain::session::replay::ThreadEventSnapshot,
    ) {
        // 回放历史由 thread/turns/list 读取；实时正文由 v2 item/turn 通知驱动。
    }
}

#[cfg(test)]
mod tests {
    use super::turn_aborted_notification;
    use super::turn_completed_notification;
    use codex_app_server_protocol::ServerNotification;
    use codex_app_server_protocol::TurnStatus;
    use codex_protocol::protocol::TurnAbortReason;
    use codex_protocol::protocol::TurnAbortedEvent;

    #[test]
    fn turn_completion_preserves_failure_lineage_and_timing() {
        let completed = serde_json::from_value(serde_json::json!({
            "turn_id": "turn-1", "root_turn_id": "root-1", "last_agent_message": null,
            "error": {"message": "model request failed", "codex_error_info": null},
            "started_at": 10, "completed_at": 12, "duration_ms": 2000
        }))
        .expect("有效轮次结束事件");
        let ServerNotification::TurnCompleted(notification) =
            turn_completed_notification("thread".to_owned(), "turn-1".to_owned(), completed)
        else {
            panic!("结束事件必须映射为 turn/completed");
        };
        assert_eq!(notification.turn.status, TurnStatus::Failed);
        assert_eq!(notification.turn.root_turn_id.as_deref(), Some("root-1"));
        assert_eq!(
            notification.turn.error.expect("保留轮次错误").message,
            "model request failed"
        );
        assert_eq!(notification.turn.duration_ms, Some(2000));
        assert_eq!(notification.turn.completed_at, Some(12));
    }

    #[test]
    fn turn_aborted_maps_to_interrupted_turn_completed() {
        let notification = turn_aborted_notification(
            "thread-1".to_string(),
            "turn-1".to_string(),
            TurnAbortedEvent {
                turn_id: Some("turn-1".to_string()),
                root_turn_id: Some("root-turn".to_string()),
                reason: TurnAbortReason::Interrupted,
                error: None,
                started_at: Some(10),
                completed_at: Some(12),
                duration_ms: Some(2_000),
            },
        );

        let ServerNotification::TurnCompleted(notification) = notification else {
            panic!("停止 Turn 必须映射为 turn/completed");
        };
        assert_eq!(notification.thread_id, "thread-1");
        assert_eq!(notification.turn.id, "turn-1");
        assert_eq!(notification.turn.root_turn_id.as_deref(), Some("root-turn"));
        assert_eq!(notification.turn.status, TurnStatus::Interrupted);
        assert_eq!(notification.turn.started_at, Some(10));
        assert_eq!(notification.turn.completed_at, Some(12));
        assert_eq!(notification.turn.duration_ms, Some(2_000));
    }
}
