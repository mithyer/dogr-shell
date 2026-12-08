//! Per-call options: a deadline and a way to cancel (design section 9.1).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// A flag a caller sets to stop a call or a connect that is waiting. Clones share the flag.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// Makes a token that is not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels every call that waits on this token (or a clone of it). Cancelling twice does nothing more.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether [`CancelToken::cancel`] was called.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Options of one call.
///
/// A call that changes something on the backend should say so with [`CallOptions::mutating`]: when its reply is
/// lost, the call then fails with `OutcomeUnknown` (the request may have been applied) and never with a plain
/// timeout or `Closed`, and the library never repeats it.
#[derive(Debug, Clone, Default)]
pub struct CallOptions {
    /// How long to wait for the reply; `None` means the connection's default (`Limits::call_timeout`).
    pub timeout: Option<Duration>,
    /// Stops the wait when cancelled; the call fails with `Cancelled`.
    pub cancel: Option<CancelToken>,
    /// Whether the call changes something on the backend (see above).
    pub mutating: bool,
}

impl CallOptions {
    /// Options with a timeout and nothing else.
    ///
    /// # Parameters
    /// - `timeout`: how long to wait for the reply.
    pub fn with_timeout(timeout: Duration) -> Self {
        CallOptions {
            timeout: Some(timeout),
            ..Default::default()
        }
    }

    /// Marks the call as one that changes something on the backend.
    pub fn mutating(mut self) -> Self {
        self.mutating = true;
        self
    }

    /// Adds a token that stops the wait.
    ///
    /// # Parameters
    /// - `token`: the token the caller will cancel.
    pub fn with_cancel(mut self, token: CancelToken) -> Self {
        self.cancel = Some(token);
        self
    }

    /// Whether the call was cancelled.
    // Only the backend adapters ask; a build without any adapter feature has no caller.
    #[cfg_attr(not(any(feature = "herdr", feature = "rex")), allow(dead_code))]
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(CancelToken::is_cancelled)
    }
}
