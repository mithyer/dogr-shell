//! The Rex adapter (design section 3): a WebSocket client for Rex's control stream and its data streams.
//!
//! Rex has no herdr-style framing: the control stream is JSON text over WebSocket, and every terminal has its own
//! binary data stream. The wire layer (the private `ws` module) is shared by both.

mod apc;
mod attachment;
mod control;
mod errors;
mod handshake;
mod hosts;
mod layout;
mod live;
#[cfg(unix)]
pub mod local;
mod mapping;
mod snapshot;
mod terminal;
mod terminals;
#[cfg(unix)]
mod tunnel;
pub mod watch;
mod ws;

#[cfg(unix)]
pub use control::UnixDialer;
pub use control::{
    API_REVISION, CloseReason, ConnectionState, Dialer, EventScope, EventStream, OpenOptions,
    Reply, RexConnection, RexEvent, ServerFacts,
};
pub use layout::{NewWindow, Placement, Side};
pub use live::RexLive;
pub use snapshot::{SnapshotShape, snapshot_shape};
#[cfg(unix)]
pub use tunnel::{OverSsh, RemoteSocket, SshTunnel, TunnelOptions, open_over_ssh, percent_decode};
pub use watch::{SourceKind, SourceStatus, Watch, WatchConfig, WatchState, WatchStatus};
