//! Transitions between two worlds (design decision D13, section 5.4).
//!
//! The world slot keeps only the newest value, so a Working-to-Done change that happened between two reads is
//! invisible in it. This module holds the two pure pieces of the answer: finding the activity changes between two
//! worlds, and a bounded ordered queue that delivers them with a `Gap` marker when the consumer falls behind. The
//! watcher that feeds the queue arrives with the herdr adapter (milestone 2).

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::model::{Activity, PaneId, World};

/// One pane's change of activity, with the position of the world it was seen in.
// TEST:model_fixtures[working_to_done_is_delivered_through_the_change_queue]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivityChange<'a> {
    /// The pane that changed.
    pub pane: &'a PaneId,
    /// The activity in the older world.
    pub from: Activity,
    /// The activity in the newer world.
    pub to: Activity,
    /// The epoch of the newer world.
    pub epoch: u64,
    /// The sequence number of the newer world.
    pub seq: u64,
}

/// An owned form of [`ActivityChange`] that a queue can hold.
// TEST:model_fixtures[working_to_done_is_delivered_through_the_change_queue]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedActivityChange {
    /// The pane that changed.
    pub pane: PaneId,
    /// The activity in the older world.
    pub from: Activity,
    /// The activity in the newer world.
    pub to: Activity,
    /// The epoch of the newer world.
    pub epoch: u64,
    /// The sequence number of the newer world.
    pub seq: u64,
}

impl From<ActivityChange<'_>> for OwnedActivityChange {
    /// Copies the borrowed pane id.
    fn from(c: ActivityChange<'_>) -> Self {
        Self {
            pane: c.pane.clone(),
            from: c.from,
            to: c.to,
            epoch: c.epoch,
            seq: c.seq,
        }
    }
}

/// An item of the change channel.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Change {
    /// A pane's activity changed.
    Activity(OwnedActivityChange),
    /// Changes were lost because the consumer fell behind; read the world slot.
    Gap,
    /// A fresh snapshot replaced the world; everything held before may be stale.
    Resync,
}

/// Finds the panes whose activity differs between two worlds.
///
/// * `old` - the world the consumer already knows.
/// * `new` - the newer world.
///
/// Returns one change per pane that exists in both worlds and whose activity (state, failed flag or time) differs,
/// in the order of the newer world. A pane that appears or disappears is a structure change, not an activity change,
/// and is not listed. Worlds of different epochs are never compared: the result is empty, because a native id can
/// name another terminal after an epoch change.
pub fn activity_changes<'a>(old: &World, new: &'a World) -> Vec<ActivityChange<'a>> {
    if old.epoch != new.epoch {
        return Vec::new();
    }
    let before: HashMap<&PaneId, Activity> = old.panes().map(|p| (&p.id, p.activity)).collect();
    new.panes()
        .filter_map(|p| {
            let from = *before.get(&p.id)?;
            (from != p.activity).then_some(ActivityChange {
                pane: &p.id,
                from,
                to: p.activity,
                epoch: new.epoch,
                seq: new.seq,
            })
        })
        .collect()
}

/// A bounded, ordered queue of changes.
///
/// When it is full the queue keeps what it has, adds one `Gap` marker after it and refuses further changes until
/// the consumer has taken the marker. So the consumer sees every change up to the loss, then the marker, and then
/// reads the world slot, which already holds the newest state.
// TEST:model_fixtures[change_queue_is_bounded_and_marks_the_gap]
#[derive(Debug, Clone)]
pub struct ChangeQueue {
    /// The most changes (not counting a `Gap` marker) the queue holds.
    capacity: usize,
    /// The held items, oldest first.
    items: VecDeque<Change>,
    /// True while a `Gap` marker is in the queue and later changes are being refused.
    gap_pending: bool,
}

impl ChangeQueue {
    /// Makes an empty queue.
    ///
    /// * `capacity` - the most changes it holds; at least 1.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            items: VecDeque::new(),
            gap_pending: false,
        }
    }

    /// Adds a change at the end.
    ///
    /// * `change` - the change to add.
    ///
    /// Returns true when the change was kept. When the queue is full this adds the `Gap` marker once and returns
    /// false; while the marker waits to be taken every later change is refused with false.
    pub fn push(&mut self, change: Change) -> bool {
        if self.gap_pending {
            return false;
        }
        if self.items.len() >= self.capacity {
            self.items.push_back(Change::Gap);
            self.gap_pending = true;
            return false;
        }
        self.items.push_back(change);
        true
    }

    /// Takes the oldest item.
    ///
    /// Returns `None` when the queue is empty. Taking a `Gap` marker makes the queue accept changes again.
    pub fn pop(&mut self) -> Option<Change> {
        let item = self.items.pop_front()?;
        if item == Change::Gap {
            self.gap_pending = false;
        }
        Some(item)
    }

    /// Returns how many items, markers included, are waiting.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Returns true when nothing is waiting.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}
