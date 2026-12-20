//! Exposes the stored connection tool format to Codex for each turn.

use crate::domain::storage::ModelConnections;
use codex_core::config::Config;
use codex_extension_api::{
    ExtensionFuture, ThreadLifecycleContributor, ThreadStartInput, TurnLifecycleContributor,
    TurnStartInput,
};
use infinity_model_provider::responses_code_mode::{CodeModeTransport, responses_endpoint};
use std::sync::Arc;

pub(crate) struct ModelConnectionPolicy(pub Arc<ModelConnections>);

impl ThreadLifecycleContributor<Config> for ModelConnectionPolicy {
    fn on_thread_start<'a>(
        &'a self,
        input: ThreadStartInput<'a, Config>,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            input.thread_store.insert(self.0.code_mode_transport(
                &input.config.model_provider_id,
                responses_endpoint(&input.config.model_provider),
            ));
        })
    }
}

impl TurnLifecycleContributor for ModelConnectionPolicy {
    fn on_turn_start<'a>(&'a self, input: TurnStartInput<'a>) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            if let Some(transport) = input.thread_store.get::<CodeModeTransport>() {
                input.turn_store.insert_arc(transport);
            }
        })
    }
}
