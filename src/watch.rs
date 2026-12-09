//! What the watches of the two backends have in common (design section 5.4).
//!
//! A watch keeps a [`crate::model::World`] current. The herdr-core watch and the Rex watch have different sources
//! but the same life cycle, so a client that holds either one reads its state the same way.

use std::time::Duration;

use crate::error::Error;
use crate::model::World;

/// Whether a watch still follows its backend.
// TEST:herdr_watch[a_lost_core_ends_the_watch_and_keeps_the_last_world]
// TEST:rex_watch[a_lost_server_ends_the_watch_and_keeps_the_last_world]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchState {
    /// Events arrive; the world is current.
    Live,
    /// The watch is over (the backend is gone, the stream broke, or the watch was dropped). The last world stays
    /// readable; a caller starts a new watch with a higher epoch.
    Ended(Error),
}

/// What a client needs from a watch whatever the backend: the newest world, a wait for a newer one, and whether the
/// watch still follows its backend. The herdr-core [`crate::herdr::Watch`] and the Rex [`crate::rex::Watch`] both
/// implement it, so a program that only shows or measures a world does not have to know which one it holds.
// TEST:herdr_watch[a_lost_core_ends_the_watch_and_keeps_the_last_world]
// TEST:rex_watch[a_lost_server_ends_the_watch_and_keeps_the_last_world]
pub trait WorldWatch: Send + Sync {
    /// The newest world.
    fn world(&self) -> World;

    /// Waits for a world newer than the one the caller holds.
    ///
    /// * `seen` - `(epoch, seq)` of the world the caller already has; `None` asks for the first one.
    /// * `timeout` - the longest wait.
    ///
    /// Returns the newest world when it is newer than `seen`, and `None` after the timeout or when the watch has
    /// ended with nothing newer.
    fn wait_newer(&self, seen: Option<(u64, u64)>, timeout: Duration) -> Option<World>;

    /// Whether the watch is live or over (the reason is kept).
    fn state(&self) -> WatchState;

    /// Reads everything again at once.
    fn refresh(&self);
}
