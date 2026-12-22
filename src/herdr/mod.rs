//! The herdr-core adapter (design section 3): the wire layer (frames, connection, channels), the event lines and the
//! mapping into the unified model, the watch that keeps a world current, and the services of [`crate::services`]
//! (documents, machines, exec, terminals, files) as calls on the connection.
//!
//! DOGR: derived from herdr-app `src/hc.rs` at 2d1464e (Apache-2.0); see NOTICE.

mod access;
mod attachment;
pub mod channel;
pub mod connection;
#[cfg(unix)]
pub mod endpoint;
pub mod errors;
pub(crate) mod events;
pub mod frame;
mod history;
mod live;
pub(crate) mod mapping;
mod resume;
mod services;
mod terminals;
pub mod watch;

pub use channel::{AckMode, Channel, ChannelConfig, ChannelEnd, ChannelHandle, ChannelItem};
pub use connection::{CloseReason, CloseReport, Connection, ConnectionState, OpenOptions};
pub use live::HerdrLive;
pub use watch::{
    DocumentSnapshot, SourceKind, SourceStatus, Watch, WatchConfig, WatchState, WatchStatus,
    WatchedDocument,
};
