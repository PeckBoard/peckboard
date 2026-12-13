//! Cancellation of host operations.
//!
//! Every host call receives a [`CancelToken`]. It fires when the plugin call
//! passes its deadline, when the caller stops waiting (its future is
//! dropped) and when the plugin is unloaded. Host operations that can be
//! interrupted (program runs, HTTP requests, SSH operations) must watch it
//! and kill their child processes when it fires; the runtime additionally
//! drops the host operation's future.

use std::future::Future;
use std::pin::Pin;

use tokio_util::sync::CancellationToken;

/// What a host operation can ask about its cancellation.
pub trait Cancel: Send + Sync {
    /// Whether the token has fired.
    fn is_cancelled(&self) -> bool;
    /// Resolves once the token fires.
    fn cancelled(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// A cancellation token (cheap to clone; clones share state).
#[derive(Clone, Debug, Default)]
pub struct CancelToken(CancellationToken);

impl CancelToken {
    /// A new token that has not fired.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fire the token (and every child).
    pub fn cancel(&self) {
        self.0.cancel();
    }

    /// A token that fires when this one fires, and can also fire alone.
    pub fn child(&self) -> CancelToken {
        CancelToken(self.0.child_token())
    }

    /// The underlying `tokio_util` token.
    pub fn as_tokio(&self) -> &CancellationToken {
        &self.0
    }
}

impl Cancel for CancelToken {
    fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    fn cancelled(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.0.cancelled())
    }
}
