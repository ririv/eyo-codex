//! Wires the native platform discovery callback into the execution catalog.

use infinity_execution_environments::{PlatformDiscovery, ProviderCandidate};

#[derive(Debug, uniffi::Record)]
pub struct NativeExecutionProviderCandidate {
    pub id: String,
    pub environment_id: String,
    pub display_name: String,
}

#[derive(Debug, uniffi::Enum)]
pub enum NativeExecutionDiscoveryResult {
    Available {
        providers: Vec<NativeExecutionProviderCandidate>,
    },
    Failed {
        message: String,
    },
}

#[uniffi::export(callback_interface)]
pub trait NativeExecutionDiscoveryCallback: Send + Sync {
    fn discover(&self) -> NativeExecutionDiscoveryResult;
}

pub(super) struct UniFfiExecutionDiscovery(pub Box<dyn NativeExecutionDiscoveryCallback>);

impl PlatformDiscovery for UniFfiExecutionDiscovery {
    fn discover(&self) -> Result<Vec<ProviderCandidate>, String> {
        match self.0.discover() {
            NativeExecutionDiscoveryResult::Available { providers } => Ok(providers
                .into_iter()
                .map(|provider| ProviderCandidate {
                    id: provider.id,
                    environment_id: provider.environment_id,
                    display_name: provider.display_name,
                })
                .collect()),
            NativeExecutionDiscoveryResult::Failed { message } => Err(message),
        }
    }
}
