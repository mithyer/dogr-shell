//! What the watches of the two backends have in common (design section 5.4).
//!
//! A watch keeps a [`crate::model::World`] current. The herdr-core watch and the Rex watch have different sources
//! but the same life cycle, so a client that holds either one reads its state the same way.

use crate::error::Error;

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
