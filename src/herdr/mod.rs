//! The herdr-core adapter (design section 3): the wire layer first (frames, connection, channels), then the
//! services and the unified model on top of it.
//!
//! DOGR: derived from herdr-app `src/hc.rs` at 2d1464e (Apache-2.0); see NOTICE.

pub mod channel;
pub mod connection;
pub mod errors;
pub mod frame;

pub use channel::{AckMode, Channel, ChannelConfig, ChannelEnd, ChannelHandle, ChannelItem};
pub use connection::{CloseReason, CloseReport, Connection, ConnectionState, OpenOptions};
