//! Live updates for the file browser (inotify on jailed directory handles,
//! polling fallback, per-tab leases).
//!
//! Stub from card 1: card 3 replaces the body. `FolderWatch` lives in
//! `AppState::folder_watch` and `start` is called once from `server.rs` at
//! boot regardless of `PECKBOARD_NO_RESUME`. No shutdown hook: tasks end
//! with the runtime, like the existing loops.

use std::sync::Arc;

use crate::state::AppState;

#[derive(Debug, Default)]
pub struct FolderWatch {}

impl FolderWatch {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Start the watcher's background tasks. Does nothing until card 3.
    pub fn start(self: &Arc<Self>, _state: Arc<AppState>) {}
}
