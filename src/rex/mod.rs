//! The Rex adapter (design section 3): a WebSocket client for Rex's control stream and its data streams.
//!
//! Rex has no herdr-style framing: the control stream is JSON text over WebSocket, and every terminal has its own
//! binary data stream. The wire layer ([`ws`]) is shared by both.

mod control;
mod errors;
mod ws;

#[cfg(unix)]
pub use control::UnixDialer;
pub use control::{
    API_REVISION, CloseReason, ConnectionState, Dialer, EventScope, EventStream, OpenOptions,
    Reply, RexConnection, RexEvent, ServerFacts,
};
