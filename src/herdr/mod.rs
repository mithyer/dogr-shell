//! The herdr-core adapter (design section 3): the wire layer (frames, connection, channels), the event lines and the
//! mapping into the unified model, and the watch that keeps a world current. Services come after.
//!
//! DOGR: derived from herdr-app `src/hc.rs` at 2d1464e (Apache-2.0); see NOTICE.

mod attachment;
pub mod channel;
pub mod connection;
pub mod errors;
pub(crate) mod events;
pub mod frame;
pub(crate) mod mapping;
pub mod watch;

pub use channel::{AckMode, Channel, ChannelConfig, ChannelEnd, ChannelHandle, ChannelItem};
pub use connection::{CloseReason, CloseReport, Connection, ConnectionState, OpenOptions};
pub use watch::{SourceKind, SourceStatus, Watch, WatchConfig, WatchState, WatchStatus};
