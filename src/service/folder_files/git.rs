//! Git status markers for the file browser.
//!
//! Stub from card 1: card 2 replaces both bodies and owns the status cache,
//! keyed by `(folder_id, tree)`. Git runs only for trees discovery listed as
//! `inside` checkouts ([`ValidatedTree::git_eligible`]); for anything else
//! `status_for` must answer `Unavailable` without starting git.

use super::GitStatusView;
use super::jail::ValidatedTree;
use crate::state::AppState;

/// Status markers for `tree`, keyed by tree-relative path. `listing` waits
/// for this at most 3 s.
pub async fn status_for(
    _state: &AppState,
    _folder_id: &str,
    tree: &ValidatedTree,
) -> GitStatusView {
    let reason = if tree.git_eligible() {
        "Git status is not available yet"
    } else {
        "Not a git checkout"
    };
    GitStatusView::Unavailable {
        reason: reason.to_string(),
    }
}

/// Drop cached status for `(folder_id, tree)`. No-op until card 2.
pub fn invalidate(_folder_id: &str, _tree: &str) {}
