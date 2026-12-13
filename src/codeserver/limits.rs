//! VS Code's and the Android phone's limits are the apps' limits
//! ([`crate::resources`]): the worker applies them when a workspace starts,
//! and to the ones that run ([`super::Request::Resize`]): more memory and any
//! number of cores at once. Less memory waits until the workspace starts
//! again: the kernel would end programs of one that uses more than it may
//! have now.

pub use crate::resources::{Host, Limits, Settings, MIN_MEMORY_MB, SETTING};

use crate::{error::AppResult, state::AppState};

/// [`crate::resources::load`].
pub async fn load(state: &AppState, host: Host) -> AppResult<Settings> {
    crate::resources::load(&state.db, host).await
}

/// [`crate::resources::save`].
pub async fn save(state: &AppState, settings: Settings) -> AppResult<()> {
    crate::resources::save(&state.db, settings).await
}
