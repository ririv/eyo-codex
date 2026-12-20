use super::GlobalContext;
use super::error::UiBridgeError;
use crate::app::global_state::with_global_state;
use crate::app::global_state::with_global_state_mut;
use crate::app::runtime_env;
use crate::domain::storage;
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) fn load_user_env(
    ctx: &GlobalContext,
) -> Result<BTreeMap<String, String>, UiBridgeError> {
    Ok(storage::read_env_vars(&ctx.codex_home)?.as_map().clone())
}

pub(crate) fn save_user_env(
    codex_home: &Path,
    env_vars: storage::PersistedEnvVars,
) -> Result<(), UiBridgeError> {
    let validation = with_global_state(|state| {
        runtime_env::validate_user_env(state, &env_vars.clone().into_hash_map())
    })
    .map_err(UiBridgeError::from)?;
    validation.map_err(|error| UiBridgeError::InvalidArgs {
        reason: error.to_string(),
    })?;
    storage::write_env_vars(codex_home, &env_vars)?;
    let applied = with_global_state_mut(|state| runtime_env::set_user_env(state, env_vars))
        .map_err(UiBridgeError::from)?;
    applied.map_err(|error| UiBridgeError::InvalidArgs {
        reason: error.to_string(),
    })?;
    Ok(())
}
