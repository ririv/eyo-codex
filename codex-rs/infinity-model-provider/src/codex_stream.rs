use codex_api::ResponseEvent;
use futures::StreamExt;
use futures::stream::BoxStream;
use thiserror::Error;

use crate::CodexResponseEventMapper;
use crate::CodexResponseEventMappingError;
use crate::CodexToolKinds;
use crate::ModelProviderClientError;
use crate::ModelProviderEventStream;

pub type CodexResponseEventStream =
    BoxStream<'static, Result<ResponseEvent, CodexResponseEventStreamError>>;

#[derive(Debug, Error)]
pub enum CodexResponseEventStreamError {
    #[error("模型服务商流读取失败：{0}")]
    Client(#[from] ModelProviderClientError),
    #[error("模型服务商事件映射到 Codex 事件失败：{0}")]
    Mapping(#[from] CodexResponseEventMappingError),
}

pub fn codex_response_event_stream_from_provider_stream(
    stream: ModelProviderEventStream,
    tool_kinds: CodexToolKinds,
) -> CodexResponseEventStream {
    let state = CodexStreamState {
        stream,
        mapper: CodexResponseEventMapper::new(tool_kinds),
        pending_events: Vec::new(),
    };

    Box::pin(futures::stream::unfold(state, |mut state| async move {
        loop {
            if let Some(event) = state.pending_events.pop() {
                return Some((Ok(event), state));
            }

            let provider_event = match state.stream.next().await {
                Some(Ok(event)) => event,
                Some(Err(error)) => {
                    return Some((Err(CodexResponseEventStreamError::Client(error)), state));
                }
                None => return None,
            };

            match state.mapper.map_event(provider_event) {
                Ok(events) => {
                    state.pending_events = events.into_iter().rev().collect();
                }
                Err(error) => {
                    return Some((Err(CodexResponseEventStreamError::Mapping(error)), state));
                }
            }
        }
    }))
}

struct CodexStreamState {
    stream: ModelProviderEventStream,
    mapper: CodexResponseEventMapper,
    pending_events: Vec<ResponseEvent>,
}

#[cfg(test)]
mod tests {
    use codex_protocol::models::ContentItem;
    use codex_protocol::models::ResponseItem;
    use futures::StreamExt;
    use futures::stream;

    use super::*;
    use crate::ModelWireStreamEvent;
    use crate::ModelWireUsage;

    #[tokio::test]
    async fn maps_provider_stream_to_ordered_codex_events() {
        let provider_stream: ModelProviderEventStream = Box::pin(stream::iter(vec![
            Ok(ModelWireStreamEvent::MessageStarted {
                id: "msg_1".to_string(),
                model: "claude-sonnet-4-20250514".to_string(),
            }),
            Ok(ModelWireStreamEvent::TextStarted {
                index: 0,
                text: String::new(),
            }),
            Ok(ModelWireStreamEvent::TextDelta {
                index: 0,
                text: "你好".to_string(),
            }),
            Ok(ModelWireStreamEvent::ContentBlockStopped { index: 0 }),
            Ok(ModelWireStreamEvent::MessageCompleted {
                stop_reason: Some("end_turn".to_string()),
                usage: Some(ModelWireUsage {
                    input_tokens: 1,
                    cached_input_tokens: 0,
                    cache_write_input_tokens: 0,
                    output_tokens: 2,
                    reasoning_output_tokens: None,
                }),
            }),
        ]));

        let events = codex_response_event_stream_from_provider_stream(
            provider_stream,
            CodexToolKinds::default(),
        )
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .expect("provider stream 应该完整映射");

        assert!(matches!(
            &events[..],
            [
                ResponseEvent::ServerModel(model),
                ResponseEvent::OutputItemAdded(ResponseItem::Message { id: Some(id), .. }),
                ResponseEvent::OutputTextDelta(delta),
                ResponseEvent::OutputItemDone(ResponseItem::Message { content, .. }),
                ResponseEvent::Completed { response_id, end_turn: Some(true), .. },
            ] if model == "claude-sonnet-4-20250514"
                && id.as_str() == "msg_1:text:0"
                && delta == "你好"
                && content == &vec![ContentItem::OutputText { text: "你好".to_string(), annotations: None, logprobs: None }]
                && response_id == "msg_1"
        ));
    }

    #[tokio::test]
    async fn surfaces_provider_stream_errors() {
        let provider_stream: ModelProviderEventStream = Box::pin(stream::iter(vec![Err(
            ModelProviderClientError::Sse("broken event".to_string()),
        )]));

        let mut stream = codex_response_event_stream_from_provider_stream(
            provider_stream,
            CodexToolKinds::default(),
        );
        let error = stream
            .next()
            .await
            .expect("应该收到错误事件")
            .expect_err("provider 错误必须透出");

        assert!(matches!(
            error,
            CodexResponseEventStreamError::Client(ModelProviderClientError::Sse(message))
                if message == "broken event"
        ));
    }
}
