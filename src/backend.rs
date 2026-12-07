//! The backend trait. Milestone 1 holds only what the `info` and `world` commands need; watching,
//! attaching and the services of design section 9.1 are added with the real adapters.

use crate::error::Error;
use crate::model::{BackendInfo, World};

/// A source of backend information and world snapshots.
///
/// Implemented by the fixture backend now and by the herdr-core and Rex adapters later. The trait is
/// object safe, so a caller can hold a `Box<dyn Backend>` chosen at run time.
pub trait Backend {
    /// Reads what this backend is and what it can do.
    ///
    /// Returns the backend information as read from the backend itself, or an error when it cannot be read.
    fn info(&self) -> Result<BackendInfo, Error>;

    /// Reads one snapshot of the world.
    ///
    /// Returns the current world, or an error when the backend cannot be read.
    fn world(&self) -> Result<World, Error>;
}
