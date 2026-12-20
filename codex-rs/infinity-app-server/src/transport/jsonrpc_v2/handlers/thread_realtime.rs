use crate::transport::jsonrpc_v2::INTERNAL_ERROR_CODE;
use crate::transport::jsonrpc_v2::INVALID_PARAMS_ERROR_CODE;
use crate::transport::jsonrpc_v2::JsonRpcContext;
use codex_app_server_protocol as v2;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_features::Feature;
use codex_protocol::ThreadId;
use codex_protocol::protocol::ConversationAudioParams;
use codex_protocol::protocol::ConversationStartParams;
use codex_protocol::protocol::ConversationStartTransport;
use codex_protocol::protocol::ConversationTextParams;
use codex_protocol::protocol::Op;

fn parse_thread_id(thread_id: &str) -> Result<ThreadId, JSONRPCErrorError> {
    ThreadId::from_string(thread_id).map_err(|err| JSONRPCErrorError {
        code: INVALID_PARAMS_ERROR_CODE,
        message: format!("Invalid thread id: {err}"),
        data: None,
    })
}

async fn load_realtime_thread(
    ctx: &JsonRpcContext,
    thread_id: &str,
) -> Result<std::sync::Arc<codex_core::CodexThread>, JSONRPCErrorError> {
    let thread_id = parse_thread_id(thread_id)?;
    let thread = ctx
        .thread_manager
        .get_thread(thread_id)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("Thread not loaded: {err}"),
            data: None,
        })?;
    if !thread.enabled(Feature::RealtimeConversation) {
        return Err(JSONRPCErrorError {
            code: INVALID_PARAMS_ERROR_CODE,
            message: format!("thread {thread_id} does not support realtime conversation"),
            data: None,
        });
    }
    Ok(thread)
}

pub async fn handle_thread_realtime_start(
    ctx: &JsonRpcContext,
    params: v2::ThreadRealtimeStartParams,
) -> Result<v2::ThreadRealtimeStartResponse, JSONRPCErrorError> {
    let thread = load_realtime_thread(ctx, params.thread_id.as_str()).await?;
    thread
        .submit(Op::RealtimeConversationStart(ConversationStartParams {
            backend_reasoning_status: params.backend_reasoning_status,
            client_managed_handoffs: params.client_managed_handoffs.unwrap_or(false),
            delegation_ack_filler: params.delegation_ack_filler,
            flush_transcript_tail_on_session_end: params
                .flush_transcript_tail_on_session_end
                .unwrap_or(false),
            codex_responses_as_items: params.codex_responses_as_items.unwrap_or(false),
            codex_response_item_prefix: params.codex_response_item_prefix,
            codex_response_handoff_mode: params.codex_response_handoff_mode.unwrap_or_default(),
            codex_response_handoff_channel_prefixes: params.codex_response_handoff_channel_prefixes,
            model: params.model,
            output_modality: params.output_modality,
            include_startup_context: params.include_startup_context.unwrap_or(true),
            initial_items: params
                .initial_items
                .unwrap_or_default()
                .into_iter()
                .map(|item| ConversationTextParams {
                    text: item.text,
                    role: item.role,
                })
                .collect(),
            realtime_start_instructions: params.realtime_start_instructions,
            realtime_end_instructions: params.realtime_end_instructions,
            prompt: params.prompt,
            realtime_session_id: params.realtime_session_id,
            voice_session_id: params.voice_session_id,
            transport: params.transport.map(|transport| match transport {
                v2::ThreadRealtimeStartTransport::Websocket => {
                    ConversationStartTransport::Websocket
                }
                v2::ThreadRealtimeStartTransport::Webrtc { sdp } => {
                    ConversationStartTransport::Webrtc { sdp }
                }
                v2::ThreadRealtimeStartTransport::ExistingCall { call_id } => {
                    ConversationStartTransport::ExistingCall {
                        call_id,
                        sideband_base_url: None,
                    }
                }
            }),
            version: params.version,
            voice: params.voice,
        }))
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("failed to start realtime conversation: {err}"),
            data: None,
        })?;
    Ok(v2::ThreadRealtimeStartResponse {})
}

pub async fn handle_thread_realtime_append_audio(
    ctx: &JsonRpcContext,
    params: v2::ThreadRealtimeAppendAudioParams,
) -> Result<v2::ThreadRealtimeAppendAudioResponse, JSONRPCErrorError> {
    let thread = load_realtime_thread(ctx, params.thread_id.as_str()).await?;
    thread
        .submit(Op::RealtimeConversationAudio(ConversationAudioParams {
            frame: params.audio.into(),
        }))
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("failed to append realtime conversation audio: {err}"),
            data: None,
        })?;
    Ok(v2::ThreadRealtimeAppendAudioResponse {})
}

pub async fn handle_thread_realtime_append_text(
    ctx: &JsonRpcContext,
    params: v2::ThreadRealtimeAppendTextParams,
) -> Result<v2::ThreadRealtimeAppendTextResponse, JSONRPCErrorError> {
    let thread = load_realtime_thread(ctx, params.thread_id.as_str()).await?;
    thread
        .submit(Op::RealtimeConversationText(ConversationTextParams {
            text: params.text,
            role: params.role,
        }))
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("failed to append realtime conversation text: {err}"),
            data: None,
        })?;
    Ok(v2::ThreadRealtimeAppendTextResponse {})
}

pub async fn handle_thread_realtime_stop(
    ctx: &JsonRpcContext,
    params: v2::ThreadRealtimeStopParams,
) -> Result<v2::ThreadRealtimeStopResponse, JSONRPCErrorError> {
    let thread = load_realtime_thread(ctx, params.thread_id.as_str()).await?;
    thread
        .submit(Op::RealtimeConversationClose)
        .await
        .map_err(|err| JSONRPCErrorError {
            code: INTERNAL_ERROR_CODE,
            message: format!("failed to stop realtime conversation: {err}"),
            data: None,
        })?;
    Ok(v2::ThreadRealtimeStopResponse {})
}
