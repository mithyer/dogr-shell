//! Keeps a [`World`] up to date from a core (design section 5.4).
//!
//! DOGR: derived from `watch.rs` of the desktop's `dogr-hc` crate (Apache-2.0, see NOTICE). The event stream says
//! when a terminal or a layout document changed, and a slow tick asks `machine.list` again (machines come and go
//! without an event). One worker thread does the work; callers read the newest world from a slot, wait for a newer
//! one, or take ordered activity changes from a bounded queue (decision D13).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::channel::{AckMode, ChannelConfig, ChannelEnd, ChannelItem};
use super::connection::Connection;
use super::events::EventLines;
use super::mapping::{self, LAYOUT_DOC, MapInput};
use super::services;
use crate::cancel::{CallOptions, CancelToken};
use crate::change::{Change, ChangeQueue, OwnedActivityChange, activity_changes};
use crate::error::{Error, ErrorKind};
use crate::model::{ConnectionId, ScopedMachineId, World};
use crate::services::Document;

/// How often the worker looks at its flags when nothing arrives.
const POLL: Duration = Duration::from_millis(50);
/// The credit given on top of the core's own, so that a burst of events does not wait in the core.
const EVENT_CREDIT: usize = 1 << 20;

/// How a watch is set up.
#[derive(Debug, Clone)]
pub struct WatchConfig {
    /// The connection the machines are read from; part of every id in the world.
    pub connection: ConnectionId,
    /// The incarnation of the source. A caller that rebuilds the connection starts a new watch with a higher epoch,
    /// so that a late world of the old one is recognised and dropped.
    pub epoch: u64,
    /// A label key: a terminal with a non-empty value of it is listed in `Machine::unplaced`, in no workspace.
    pub unplaced_label: Option<String>,
    /// How often `machine.list` is asked again when no event came.
    pub tick: Duration,
    /// How long one read (`machine.list`, `doc.get`) may take before the old value is kept and marked stale.
    pub read_timeout: Duration,
    /// The most activity changes held for the consumer (more than one `Gap` marker is never held).
    pub change_capacity: usize,
    /// Names of the caller's own documents (opaque to the library). Each is read from this machine and from every
    /// connected machine next to the layout document, at the same moments, and published as a
    /// [`DocumentSnapshot`]. Empty reads none.
    pub documents: Vec<String>,
}

impl WatchConfig {
    /// A configuration with the defaults of the desktop: a tick of 3 s, reads of 3 s, 256 changes.
    ///
    /// * `connection` - the id of the connection to read.
    /// * `epoch` - the incarnation of the source.
    pub fn new(connection: ConnectionId, epoch: u64) -> Self {
        Self {
            connection,
            epoch,
            unplaced_label: None,
            tick: Duration::from_secs(3),
            read_timeout: Duration::from_secs(3),
            change_capacity: 256,
            documents: Vec::new(),
        }
    }
}

// The state is shared with the Rex watch: both watches have the same life cycle.
pub use crate::watch::WatchState;

/// A thing the world is read from.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceKind {
    /// The list of machines.
    MachineList,
    /// The `herdr-app` layout document of a machine.
    Document(ScopedMachineId),
    /// One of the caller's own documents (`WatchConfig::documents`) on a machine.
    NamedDocument(ScopedMachineId, String),
}

/// How one source is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceStatus {
    /// What is read.
    pub source: SourceKind,
    /// Milliseconds since the Unix epoch of the last successful read, `None` when it never worked.
    pub last_good_ms: Option<u64>,
    /// Whether the last read worked. A source that failed is shown stale with the time above, never as healthy.
    pub healthy: bool,
}

/// The state of a watch and of what it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchStatus {
    /// Whether the watch is live.
    pub state: WatchState,
    /// The sources, in no fixed order.
    pub sources: Vec<SourceStatus>,
}

/// One of the caller's own documents on one machine, as the watch last read it.
// TEST:herdr_watch[named_documents_are_read_and_follow_changes]
#[derive(Debug, Clone, PartialEq)]
pub struct WatchedDocument {
    /// The machine that holds the document.
    pub machine: ScopedMachineId,
    /// The document's name (one of `WatchConfig::documents`).
    pub name: String,
    /// What the last read found; `None` when it could not be read (the machine is not connected, or the read
    /// failed). `None` never means an empty document: a caller must not write on top of it.
    pub document: Option<Document>,
}

/// The caller's own documents on every machine, with a counter of their own: it moves only when a document
/// changes, so a caller that watches documents is not woken by terminal activity.
// TEST:herdr_watch[named_documents_are_read_and_follow_changes]
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentSnapshot {
    /// The incarnation of the source (as in the world).
    pub epoch: u64,
    /// Rises with every change of `entries`; 0 before the first read.
    pub seq: u64,
    /// One entry for every machine (this one first, then the added ones, connected or not) and every name, in the
    /// order of `WatchConfig::documents`.
    pub entries: Vec<WatchedDocument>,
}

impl DocumentSnapshot {
    /// The document read for a machine and a name.
    ///
    /// * `machine` - the machine.
    /// * `name` - the document's name.
    ///
    /// Returns `None` when the machine or name is not in the snapshot, or the document could not be read.
    pub fn get(&self, machine: &ScopedMachineId, name: &str) -> Option<&Document> {
        self.entries
            .iter()
            .find(|e| e.machine == *machine && e.name == name)
            .and_then(|e| e.document.as_ref())
    }
}

/// What the worker and the readers share.
struct Slot {
    /// The newest world.
    world: World,
    /// The caller's own documents.
    documents: DocumentSnapshot,
    /// Activity changes not yet taken.
    changes: ChangeQueue,
    /// The status.
    status: WatchStatus,
}

/// The shared part of a watch.
struct Shared {
    /// The slot, under one lock.
    slot: Mutex<Slot>,
    /// Signalled when the world, the changes or the state changed.
    changed: Condvar,
    /// Set by the owner's `Drop`.
    stop: AtomicBool,
    /// Set by `refresh`: read everything again now.
    refresh: AtomicBool,
    /// Cancels the reads in flight when the watch stops.
    cancel: CancelToken,
}

impl Shared {
    /// Locks the slot; a worker that panicked leaves a usable value behind.
    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A running watch of one core. Dropping it stops the worker and detaches the event stream.
// TEST:herdr_watch[the_first_world_is_ready_at_once, a_status_event_makes_a_newer_world]
pub struct Watch {
    /// The shared slot.
    shared: Arc<Shared>,
    /// The worker's handle. It is dropped, not joined, when the watch is dropped: the worker ends within one poll
    /// after the stop flag is set, and a slow core cannot hold the owner's thread.
    worker: Option<JoinHandle<()>>,
}

impl Watch {
    /// Starts following a core.
    ///
    /// * `connection` - the connection; the watch keeps its own clone.
    /// * `config` - how to watch.
    ///
    /// Returns the watch with the first world already in its slot, or why the event stream could not start
    /// (`Unsupported` when the core has no `events.subscribe`).
    pub fn start(connection: &Connection, config: WatchConfig) -> Result<Watch, Error> {
        if !connection.has_method("events.subscribe") {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "the core has no event stream",
            ));
        }
        let channel = connection.open_channel(
            "events.subscribe",
            json!({}),
            CallOptions::with_timeout(config.read_timeout),
            ChannelConfig {
                extra_credit: EVENT_CREDIT,
                ack: AckMode::OnTake,
            },
        )?;
        let limits = connection.limits().clone();
        let lines = EventLines::new(channel.reply(), limits.line_bytes, limits.records)?;
        let shared = Arc::new(Shared {
            slot: Mutex::new(Slot {
                world: World::new(config.epoch, 0, connection.info(), Vec::new()),
                documents: DocumentSnapshot {
                    epoch: config.epoch,
                    seq: 0,
                    entries: Vec::new(),
                },
                changes: ChangeQueue::new(config.change_capacity),
                status: WatchStatus {
                    state: WatchState::Live,
                    sources: Vec::new(),
                },
            }),
            changed: Condvar::new(),
            stop: AtomicBool::new(false),
            refresh: AtomicBool::new(false),
            cancel: CancelToken::new(),
        });
        let mut worker = Worker {
            connection: connection.clone(),
            config,
            shared: shared.clone(),
            lines,
            docs: HashMap::new(),
            extra: Vec::new(),
            machines: json!({"machines": []}),
            sources: HashMap::new(),
            seq: 0,
            published: false,
        };
        // The first world is built here, so that a caller can read it at once.
        worker.step(true);
        let handle = std::thread::Builder::new()
            .name("dogr-shell-watch".to_owned())
            .spawn(move || worker.run(channel))
            .map_err(|e| {
                Error::new(ErrorKind::Transport, format!("cannot start the watch: {e}"))
            })?;
        Ok(Watch {
            shared,
            worker: Some(handle),
        })
    }

    /// The newest world.
    pub fn world(&self) -> World {
        self.shared.lock().world.clone()
    }

    /// Waits for a world newer than the one the caller holds.
    ///
    /// * `seen` - `(epoch, seq)` of the world the caller already has; `None` asks for the first one.
    /// * `timeout` - the longest wait.
    ///
    /// Returns the newest world when it is newer than `seen`, and `None` after the timeout or when the watch has
    /// ended with nothing newer.
    pub fn wait_newer(&self, seen: Option<(u64, u64)>, timeout: Duration) -> Option<World> {
        let deadline = Instant::now() + timeout;
        let mut slot = self.shared.lock();
        loop {
            if seen.is_none_or(|s| (slot.world.epoch, slot.world.seq) > s) {
                return Some(slot.world.clone());
            }
            if slot.status.state != WatchState::Live {
                return None;
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            slot = self
                .shared
                .changed
                .wait_timeout(slot, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// The newest snapshot of the caller's own documents (empty when `WatchConfig::documents` is empty).
    pub fn documents(&self) -> DocumentSnapshot {
        self.shared.lock().documents.clone()
    }

    /// Waits for a snapshot of the caller's own documents newer than the one the caller holds.
    ///
    /// * `seen` - `(epoch, seq)` of the snapshot the caller already has; `None` asks for the first one.
    /// * `timeout` - the longest wait.
    ///
    /// Returns the newest snapshot when it is newer than `seen`, and `None` after the timeout or when the watch has
    /// ended with nothing newer.
    // TEST:herdr_watch[named_documents_are_read_and_follow_changes]
    pub fn wait_documents_newer(
        &self,
        seen: Option<(u64, u64)>,
        timeout: Duration,
    ) -> Option<DocumentSnapshot> {
        let deadline = Instant::now() + timeout;
        let mut slot = self.shared.lock();
        loop {
            if seen.is_none_or(|s| (slot.documents.epoch, slot.documents.seq) > s) {
                return Some(slot.documents.clone());
            }
            if slot.status.state != WatchState::Live {
                return None;
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            slot = self
                .shared
                .changed
                .wait_timeout(slot, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Takes the next change, waiting up to `timeout`.
    ///
    /// Returns `None` when nothing came in time. After a `Gap` marker the caller reads the world, which already
    /// holds the newest state.
    // TEST:herdr_watch[a_working_to_done_change_is_queued_in_order]
    pub fn next_change(&self, timeout: Duration) -> Option<Change> {
        let deadline = Instant::now() + timeout;
        let mut slot = self.shared.lock();
        loop {
            if let Some(change) = slot.changes.pop() {
                return Some(change);
            }
            if slot.status.state != WatchState::Live {
                return None;
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            slot = self
                .shared
                .changed
                .wait_timeout(slot, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// The state of the watch and of each source it reads.
    pub fn status(&self) -> WatchStatus {
        self.shared.lock().status.clone()
    }

    /// Reads machines and layout documents again at once (after adding a machine, after a login).
    pub fn refresh(&self) {
        self.shared.refresh.store(true, Ordering::SeqCst);
    }
}

impl crate::watch::WorldWatch for Watch {
    fn world(&self) -> World {
        Watch::world(self)
    }

    fn wait_newer(&self, seen: Option<(u64, u64)>, timeout: Duration) -> Option<World> {
        Watch::wait_newer(self, seen, timeout)
    }

    fn state(&self) -> WatchState {
        self.status().state
    }

    fn refresh(&self) {
        Watch::refresh(self);
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.cancel.cancel();
        // The worker sees the flag within one poll, or when its read is cancelled; it is not joined, so a
        // slow core cannot hold the owner's thread.
        drop(self.worker.take());
    }
}

/// The worker's own state.
struct Worker {
    /// The connection to read from.
    connection: Connection,
    /// How to watch.
    config: WatchConfig,
    /// The shared slot.
    shared: Arc<Shared>,
    /// The terminals the event stream describes.
    lines: EventLines,
    /// The layout documents read last time, by machine name (the empty name is this machine).
    docs: HashMap<String, Value>,
    /// The caller's own documents read last time (`WatchConfig::documents`), for every machine.
    extra: Vec<WatchedDocument>,
    /// The machine list read last time.
    machines: Value,
    /// How each source did, keyed by source; the order of the status list follows it.
    sources: HashMap<String, SourceStatus>,
    /// The `seq` of the last published world.
    seq: u64,
    /// Whether a world was published yet (the first one always is).
    published: bool,
}

impl Worker {
    /// The loop of the worker thread.
    ///
    /// * `channel` - the event stream.
    fn run(mut self, channel: super::channel::Channel) {
        let mut next_tick = Instant::now() + self.config.tick;
        let end = loop {
            if self.shared.stop.load(Ordering::SeqCst) {
                break Error::new(ErrorKind::Closed, "the watch was stopped");
            }
            let mut terminals = false;
            let mut docs = false;
            let mut everything = self.shared.refresh.swap(false, Ordering::SeqCst);
            match channel.recv_timeout(POLL) {
                Ok(ChannelItem::Data(bytes)) => match self.lines.push(&bytes) {
                    Ok(pushed) => {
                        terminals = pushed.terminals;
                        docs = pushed.docs;
                        if pushed.resynced {
                            self.queue(Change::Resync);
                        }
                    }
                    Err(error) => break error,
                },
                Ok(ChannelItem::Resize { .. }) => {}
                Ok(ChannelItem::End(end)) => break end_error(&end),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    break Error::new(ErrorKind::Closed, "the event stream ended");
                }
            }
            if Instant::now() >= next_tick {
                everything = true;
            }
            if everything {
                next_tick = Instant::now() + self.config.tick;
            }
            if terminals || docs || everything {
                self.step(docs || everything);
            }
        };
        let mut slot = self.shared.lock();
        slot.status.state = WatchState::Ended(end);
        drop(slot);
        self.shared.changed.notify_all();
        // The channel is dropped here, which tells the core.
    }

    /// Adds a change to the queue (and wakes the readers on the next publish).
    fn queue(&self, change: Change) {
        self.shared.lock().changes.push(change);
        self.shared.changed.notify_all();
    }

    /// One read of `machine.list`, kept as the old value when it fails.
    ///
    /// Returns whether the list changed.
    fn read_machines(&mut self) -> bool {
        let options = self.call_options();
        match self.connection.call("machine.list", json!({}), options) {
            Ok(list) => {
                let changed = self.machines != list;
                self.machines = list;
                self.note("machine.list", SourceKind::MachineList, true);
                changed
            }
            Err(_) => {
                // A slow core must not make every machine blink away: the old list stays, marked stale.
                self.note("machine.list", SourceKind::MachineList, false);
                false
            }
        }
    }

    /// Reads the `herdr-app` documents of this machine and of every connected one. A failed read keeps the
    /// document held before and marks the source stale; a machine that is gone loses its document.
    fn read_docs(&mut self) {
        let mut wanted: Vec<(String, Option<String>, ScopedMachineId)> = vec![(
            String::new(),
            None,
            self.scoped(&mapping::local_native_id(self.connection.hello())),
        )];
        for entry in self.machines["machines"].as_array().into_iter().flatten() {
            let Some(name) = entry["name"].as_str().filter(|n| !n.is_empty()) else {
                continue;
            };
            if entry["state"] == "connected" {
                wanted.push((
                    name.to_owned(),
                    Some(name.to_owned()),
                    self.scoped(&mapping::entry_native_id(entry, name)),
                ));
            }
        }
        let keep: Vec<&str> = wanted.iter().map(|(name, _, _)| name.as_str()).collect();
        self.docs.retain(|name, _| keep.contains(&name.as_str()));
        let mut live_keys = vec!["machine.list".to_owned()];
        for (name, on, id) in wanted {
            let mut params = json!({ "name": LAYOUT_DOC });
            if let Some(on) = &on {
                params["on"] = on.as_str().into();
            }
            let key = format!("doc:{}", id.machine.as_str());
            live_keys.push(key.clone());
            match self.connection.call("doc.get", params, self.call_options()) {
                // A reply without a usable version or value is a failed read: the old layout stays and the
                // source is marked stale, never "the document was deleted".
                Ok(answer) => match services::parse_document(&answer) {
                    Ok(document) => {
                        if document.value.is_null() {
                            self.docs.remove(&name);
                        } else {
                            self.docs.insert(name, document.value);
                        }
                        self.note(&key, SourceKind::Document(id), true);
                    }
                    Err(_) => self.note(&key, SourceKind::Document(id), false),
                },
                Err(_) => self.note(&key, SourceKind::Document(id), false),
            }
        }
        self.read_extra(&mut live_keys);
        self.sources.retain(|key, _| live_keys.contains(key));
    }

    /// Reads the caller's own documents (`WatchConfig::documents`) from this machine and every added one.
    ///
    /// A machine that is not connected is listed with no document and not asked; a failed read is listed the same
    /// way (never as an empty document) and marks its source stale.
    ///
    /// * `live_keys` - the keys of the sources that still exist; the keys read here are added.
    fn read_extra(&mut self, live_keys: &mut Vec<String>) {
        if self.config.documents.is_empty() {
            return;
        }
        // Every machine, connected or not: (id, `on`, whether it can be asked).
        let mut machines = vec![(
            self.scoped(&mapping::local_native_id(self.connection.hello())),
            None,
            true,
        )];
        for entry in self.machines["machines"].as_array().into_iter().flatten() {
            let Some(name) = entry["name"].as_str().filter(|n| !n.is_empty()) else {
                continue;
            };
            machines.push((
                self.scoped(&mapping::entry_native_id(entry, name)),
                Some(name.to_owned()),
                entry["state"] == "connected",
            ));
        }
        let mut entries = Vec::new();
        for (id, on, connected) in machines {
            for name in self.config.documents.clone() {
                let mut document = None;
                if connected {
                    let mut params = json!({ "name": name });
                    if let Some(on) = &on {
                        params["on"] = on.as_str().into();
                    }
                    let key = format!("named:{}:{name}", id.machine.as_str());
                    live_keys.push(key.clone());
                    let answer = self.connection.call("doc.get", params, self.call_options());
                    let source = SourceKind::NamedDocument(id.clone(), name.clone());
                    match answer.and_then(|answer| services::parse_document(&answer)) {
                        Ok(read) => {
                            document = Some(read);
                            self.note(&key, source, true);
                        }
                        Err(_) => self.note(&key, source, false),
                    }
                }
                entries.push(WatchedDocument {
                    machine: id.clone(),
                    name,
                    document,
                });
            }
        }
        self.extra = entries;
    }

    /// Options for one read: the watch's timeout, cancelled when the watch stops.
    fn call_options(&self) -> CallOptions {
        CallOptions::with_timeout(self.config.read_timeout).with_cancel(self.shared.cancel.clone())
    }

    /// The scoped id of a machine of this connection.
    fn scoped(&self, native: &str) -> ScopedMachineId {
        ScopedMachineId::new(
            self.config.connection.clone(),
            crate::model::MachineId::new(native),
        )
    }

    /// Records how a source did.
    fn note(&mut self, key: &str, source: SourceKind, ok: bool) {
        let entry = self.sources.entry(key.to_owned()).or_insert(SourceStatus {
            source,
            last_good_ms: None,
            healthy: false,
        });
        entry.healthy = ok;
        if ok {
            entry.last_good_ms = Some(now_ms());
        }
    }

    /// Rebuilds the world and publishes it when it differs from the last one.
    ///
    /// * `read_docs` - read the layout documents again (a document event came, or the tick fired).
    fn step(&mut self, read_docs: bool) {
        let machines_changed = if read_docs || !self.published {
            self.read_machines()
        } else {
            false
        };
        if read_docs || machines_changed || !self.published {
            self.read_docs();
        }
        let terminals = self.lines.live();
        let machines = mapping::map_machines(&MapInput {
            connection: &self.config.connection,
            hello: self.connection.hello(),
            machines: &self.machines,
            terminals: &terminals,
            docs: &self.docs,
            unplaced_label: self.config.unplaced_label.as_deref(),
        });
        let mut slot = self.shared.lock();
        slot.status.sources = {
            let mut list: Vec<SourceStatus> = self.sources.values().cloned().collect();
            list.sort_by(|a, b| format!("{:?}", a.source).cmp(&format!("{:?}", b.source)));
            list
        };
        // The caller's own documents have their own counter: it moves only when they changed.
        if slot.documents.entries != self.extra {
            slot.documents = DocumentSnapshot {
                epoch: self.config.epoch,
                seq: slot.documents.seq + 1,
                entries: self.extra.clone(),
            };
        }
        if self.published && slot.world.machines == machines {
            drop(slot);
            self.shared.changed.notify_all();
            return;
        }
        let first = !self.published;
        self.published = true;
        self.seq += 1;
        let world = World::new(
            self.config.epoch,
            self.seq,
            self.connection.info(),
            machines,
        );
        for change in activity_changes(&slot.world, &world) {
            slot.changes
                .push(Change::Activity(OwnedActivityChange::from(change)));
        }
        if first {
            slot.changes.push(Change::Resync);
        }
        slot.world = world;
        drop(slot);
        self.shared.changed.notify_all();
    }
}

/// The error for a stream that ended.
fn end_error(end: &ChannelEnd) -> Error {
    match end {
        ChannelEnd::Closed(_) => Error::new(ErrorKind::Closed, "the core closed the event stream"),
        ChannelEnd::Lost => Error::new(ErrorKind::Closed, "the connection to the core was lost"),
        ChannelEnd::Detached => Error::new(ErrorKind::Closed, "the event stream was detached"),
        ChannelEnd::LimitExceeded(limit) => Error::new(
            ErrorKind::LimitExceeded,
            format!("the event stream ended: a limit was exceeded ({limit:?})"),
        ),
        ChannelEnd::Protocol(text) => Error::new(ErrorKind::Protocol, text.clone()),
    }
}

/// Milliseconds since the Unix epoch.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
