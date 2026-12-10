//! Keeps a [`World`] up to date from a Rex server (design section 5.4).
//!
//! DOGR: written for this library, with the same shape as the herdr-core watch (`src/herdr/watch.rs`): one worker
//! thread, the newest world in a slot, a bounded queue of activity changes. The sources differ:
//!
//! * **Structure** (sessions, windows, layouts, which blocks exist, who owns them) is event driven. The connection
//!   calls `session.attach_all` once and then reads `session.view` and `session.list_blocks` of a session when an
//!   event says that session changed. `session_view_changed` carries only a revision, so a read happens only when
//!   the revision is higher than the one held. Neither read needs the connection to attach to the session.
//! * **Content** (title, folder, processes, program status, size) has no events in Rex 1.0.1, so the worker asks the
//!   block's methods again on a slow tick. A block that has no answers yet is asked at once.
//!
//! A read that fails keeps the old value and marks its source stale; a connection that ends ends the watch and
//! leaves the last world readable.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::control::{EventScope, EventStream, RexConnection, RexEvent};
use super::mapping::{self, BlockPulls, MapInput, SessionRead};
use crate::cancel::{CallOptions, CancelToken};
use crate::change::{Change, ChangeQueue, OwnedActivityChange, activity_changes};
use crate::error::{Error, ErrorKind};
use crate::model::{ConnectionId, World};
pub use crate::watch::WatchState;

/// How often the worker looks at its flags when nothing arrives.
const POLL: Duration = Duration::from_millis(50);

/// The methods of a terminal block the watch asks, in this order. Each is `com.superlogical.terminal.<name>`.
const BLOCK_METHODS: [&str; 5] = ["title", "pwd", "process", "program_status", "size"];

/// How a watch is set up.
#[derive(Debug, Clone)]
pub struct WatchConfig {
    /// The connection the machine is read from; part of every id in the world.
    pub connection: ConnectionId,
    /// The incarnation of the source. A caller that rebuilds the connection starts a new watch with a higher epoch,
    /// so that a late world of the old one is recognised and dropped.
    pub epoch: u64,
    /// The name shown for the server's machine. Rex reports no host name, so the caller chooses one.
    pub machine_name: String,
    /// How often the blocks' content is asked again when no explicit refresh came.
    pub tick: Duration,
    /// How long one read may take before the old value is kept and marked stale. After a read ran out of time the
    /// rest of that round is skipped.
    pub read_timeout: Duration,
    /// The most activity changes held for the consumer (more than one `Gap` marker is never held).
    pub change_capacity: usize,
    /// How many events the connection buffers for the watch before it drops the next ones (the watch then reads
    /// everything again).
    pub event_capacity: usize,
}

impl WatchConfig {
    /// A configuration with the defaults of the desktop: a tick of 3 s, reads of 3 s, 256 changes, 1024 events.
    ///
    /// * `connection` - the id of the connection to read.
    /// * `epoch` - the incarnation of the source.
    pub fn new(connection: ConnectionId, epoch: u64) -> Self {
        Self {
            connection,
            epoch,
            machine_name: "rex".to_owned(),
            tick: Duration::from_secs(3),
            read_timeout: Duration::from_secs(3),
            change_capacity: 256,
            event_capacity: 1024,
        }
    }
}

/// A thing the world is read from.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceKind {
    /// The list of sessions.
    SessionList,
    /// The structure of one session (`session.view` and `session.list_blocks`).
    Session(String),
    /// The terminals of one session (the five methods of each terminal block).
    Terminals(String),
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

/// What the worker and the readers share.
struct Slot {
    /// The newest world.
    world: World,
    /// The session of every terminal block of the newest world.
    session_of: HashMap<String, String>,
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

/// A running watch of one Rex server. Dropping it stops the worker and ends the event stream.
// TEST:rex_watch[the_first_world_is_ready_at_once, a_new_window_makes_a_newer_world]
pub struct Watch {
    /// The shared slot.
    shared: Arc<Shared>,
    /// The worker's handle. It is dropped, not joined, when the watch is dropped: the worker ends within one poll
    /// after the stop flag is set, and a slow server cannot hold the owner's thread.
    worker: Option<JoinHandle<()>>,
}

impl Watch {
    /// Starts following a server.
    ///
    /// The connection receives the events of every session (`session.attach_all`), and the first world is read
    /// before this returns.
    ///
    /// * `connection` - the connection; the watch keeps its own clone.
    /// * `config` - how to watch.
    ///
    /// Returns the watch with the first world already in its slot, or why the events could not start or the
    /// first read found the connection closed. A read that merely failed leaves a smaller world and a stale source.
    // TEST:rex_watch[the_first_world_is_ready_at_once, a_dead_connection_cannot_start_a_watch]
    pub fn start(connection: &RexConnection, config: WatchConfig) -> Result<Watch, Error> {
        // The stream is opened before the first read, so that nothing that changes during the read is missed.
        let events = connection.events(config.event_capacity)?;
        let cancel = CancelToken::new();
        connection.attach_all(
            EventScope::Session,
            CallOptions::with_timeout(config.read_timeout).with_cancel(cancel.clone()),
        )?;
        let shared = Arc::new(Shared {
            slot: Mutex::new(Slot {
                world: World::new(config.epoch, 0, connection.info(), Vec::new()),
                session_of: HashMap::new(),
                changes: ChangeQueue::new(config.change_capacity),
                status: WatchStatus {
                    state: WatchState::Live,
                    sources: Vec::new(),
                },
            }),
            changed: Condvar::new(),
            stop: AtomicBool::new(false),
            refresh: AtomicBool::new(false),
            cancel,
        });
        let mut worker = Worker {
            connection: connection.clone(),
            config,
            shared: shared.clone(),
            events,
            list: Vec::new(),
            sessions: HashMap::new(),
            pulls: HashMap::new(),
            sources: HashMap::new(),
            skip: false,
            seq: 0,
            published: false,
        };
        // The first world is built here, so that a caller can read it at once.
        worker.step(&Dirty::everything())?;
        let handle = std::thread::Builder::new()
            .name("dogr-shell-rex-watch".to_owned())
            .spawn(move || worker.run())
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
    // TEST:rex_watch[a_new_window_makes_a_newer_world]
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

    /// Takes the next change, waiting up to `timeout`.
    ///
    /// Returns `None` when nothing came in time. After a `Gap` marker the caller reads the world, which already
    /// holds the newest state.
    // TEST:rex_watch[a_status_report_is_queued_as_an_activity_change]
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

    /// The session a terminal block belongs to, as of the newest world. Rex needs it to attach to a block.
    ///
    /// * `block_id` - the block's native id (`PaneId::0.native`).
    ///
    /// Returns `None` for a block the newest world does not hold.
    // TEST:rex_watch[the_first_world_is_ready_at_once]
    pub fn session_of(&self, block_id: &str) -> Option<String> {
        self.shared.lock().session_of.get(block_id).cloned()
    }

    /// Reads the structure and the content of everything again at once (after a change the events cannot tell).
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
        // slow server cannot hold the owner's thread.
        drop(self.worker.take());
    }
}

/// What the worker has to read again.
// TEST:rex_watch[events_tell_what_to_read_again]
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Dirty {
    /// The list of sessions.
    list: bool,
    /// Sessions whose structure changed.
    sessions: BTreeSet<String>,
    /// Every session's structure (and, with it, the list).
    all_structure: bool,
    /// The content of every terminal block.
    content: bool,
}

impl Dirty {
    /// Everything: the first read, an explicit refresh, a lost event.
    fn everything() -> Dirty {
        Dirty {
            list: true,
            sessions: BTreeSet::new(),
            all_structure: true,
            content: true,
        }
    }

    /// Whether there is anything to read.
    fn any(&self) -> bool {
        self.list || !self.sessions.is_empty() || self.all_structure || self.content
    }
}

/// What one event says about what to read again.
///
/// The rules, each checked in `events_tell_what_to_read_again`:
///
/// * `session_created`, `session_destroyed`, `session_moved`: the session list.
/// * `session_event` holding `session_view_changed`: that session, but only when the revision is higher than the
///   one held (events may arrive out of order, and a read that is not newer changes nothing).
/// * `session_event` holding `block_created`, `block_closed` or `block_owner_changed`: that session. The view
///   holds only blocks in a window, so a detached block comes and goes without a new view revision, and
///   `session.list_blocks` is where it shows.
/// * `event_dropped`: the session it names, else the session list.
/// * everything else (clients, the bell, labels that the revision already covers) changes nothing the world holds.
///
/// * `event` - the event.
/// * `revisions` - the revision of the view held for each session.
/// * `dirty` - collects what to read.
// TEST:rex_watch[events_tell_what_to_read_again, an_older_view_revision_is_not_read]
fn note_event(event: &RexEvent, revisions: &HashMap<String, u64>, dirty: &mut Dirty) {
    match event.name.as_str() {
        "session_created" | "session_destroyed" | "session_moved" => dirty.list = true,
        "event_dropped" => match event.payload["session_id"].as_str() {
            Some(id) => {
                dirty.sessions.insert(id.to_owned());
            }
            None => dirty.list = true,
        },
        "session_event" => {
            let Some(id) = event.payload["session_id"].as_str() else {
                return;
            };
            let inner = &event.payload["event"];
            match inner["type"].as_str() {
                Some("session_view_changed") => {
                    let newer = match (inner["payload"]["revision"].as_u64(), revisions.get(id)) {
                        (Some(revision), Some(held)) => revision > *held,
                        // No revision to compare, or no view held yet: read to be safe.
                        _ => true,
                    };
                    if newer {
                        dirty.sessions.insert(id.to_owned());
                    }
                }
                Some("block_created" | "block_closed" | "block_owner_changed") => {
                    dirty.sessions.insert(id.to_owned());
                }
                _ => {}
            }
        }
        _ => {}
    }
}

/// What the worker holds of one session.
#[derive(Debug, Clone, Default)]
struct SessionCache {
    /// The last good `session.view` (null before the first one).
    view: Value,
    /// The last good `session.list_blocks` (null before the first one).
    blocks: Value,
    /// The revision of `view`.
    revision: Option<u64>,
}

/// What a read of the server came to.
enum Read {
    /// The answer.
    Value(Value),
    /// The read failed or was skipped; the old value stays.
    Failed,
    /// The server says the thing is gone (`NotFound`).
    Gone,
}

/// The worker's own state.
struct Worker {
    /// The connection to read from.
    connection: RexConnection,
    /// How to watch.
    config: WatchConfig,
    /// The shared slot.
    shared: Arc<Shared>,
    /// The server's events.
    events: EventStream,
    /// The sessions the server listed last, in its order: `(id, label)`.
    list: Vec<(String, String)>,
    /// What was read of each session.
    sessions: HashMap<String, SessionCache>,
    /// What the block methods answered, by block id.
    pulls: HashMap<String, BlockPulls>,
    /// How each source did, keyed by a text; the order of the status list follows it.
    sources: HashMap<String, SourceStatus>,
    /// Set when a read ran out of time: the rest of the round is skipped, so that a slow server does not make the
    /// worker wait one timeout per read.
    skip: bool,
    /// The `seq` of the last published world.
    seq: u64,
    /// Whether a world was published yet (the first one always is).
    published: bool,
}

impl Worker {
    /// The loop of the worker thread.
    fn run(mut self) {
        let mut next_tick = Instant::now() + self.config.tick;
        let end = loop {
            if self.shared.stop.load(Ordering::SeqCst) {
                break Error::new(ErrorKind::Closed, "the watch was stopped");
            }
            let mut dirty = Dirty::default();
            if self.shared.refresh.swap(false, Ordering::SeqCst) {
                dirty = Dirty::everything();
            }
            let revisions = self.revisions();
            match self.events.recv_timeout(POLL) {
                Ok(event) => {
                    note_event(&event, &revisions, &mut dirty);
                    // Everything that already arrived is read in one round.
                    while let Some(event) = self.events.try_recv() {
                        note_event(&event, &revisions, &mut dirty);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    break Error::new(ErrorKind::Closed, "the event stream ended");
                }
            }
            if self.events.take_overflow() {
                // Events were dropped, so nothing says what changed.
                dirty = Dirty::everything();
            }
            if Instant::now() >= next_tick {
                dirty.content = true;
            }
            if dirty.content {
                next_tick = Instant::now() + self.config.tick;
            }
            if dirty.any()
                && let Err(error) = self.step(&dirty)
            {
                break error;
            }
        };
        let mut slot = self.shared.lock();
        slot.status.state = WatchState::Ended(end);
        drop(slot);
        self.shared.changed.notify_all();
    }

    /// The revision of the view held for each session.
    fn revisions(&self) -> HashMap<String, u64> {
        self.sessions
            .iter()
            .filter_map(|(id, cache)| Some((id.clone(), cache.revision?)))
            .collect()
    }

    /// Options for one read: the watch's timeout, cancelled when the watch stops.
    fn call_options(&self) -> CallOptions {
        CallOptions::with_timeout(self.config.read_timeout).with_cancel(self.shared.cancel.clone())
    }

    /// One read of the server.
    ///
    /// * `method` - the method to call.
    /// * `payload` - its arguments.
    ///
    /// Returns what the read came to. `Err` only when the connection is closed or the watch was cancelled: the
    /// watch cannot go on.
    fn read(&mut self, method: &str, payload: Value) -> Result<Read, Error> {
        if self.skip {
            return Ok(Read::Failed);
        }
        match self.connection.call(method, payload, self.call_options()) {
            Ok(value) => Ok(Read::Value(value)),
            Err(error) => match error.kind {
                ErrorKind::Closed | ErrorKind::Cancelled => Err(error),
                ErrorKind::NotFound => Ok(Read::Gone),
                ErrorKind::Timeout | ErrorKind::Transport | ErrorKind::OutcomeUnknown => {
                    self.skip = true;
                    Ok(Read::Failed)
                }
                _ => Ok(Read::Failed),
            },
        }
    }

    /// One read of a terminal block's method.
    ///
    /// * `session` - the session of the block.
    /// * `block` - the block's id.
    /// * `method` - the last part of the method name (`title`, `size`, ...).
    fn read_block(&mut self, session: &str, block: &str, method: &str) -> Result<Read, Error> {
        self.read(
            &format!("com.superlogical.terminal.{method}"),
            json!({"session_id": session, "block_id": block, "args": {}}),
        )
    }

    /// Records how a source did.
    ///
    /// * `key` - the text that names the source.
    /// * `source` - the source.
    /// * `ok` - whether its last read worked.
    fn note(&mut self, key: String, source: SourceKind, ok: bool) {
        let entry = self.sources.entry(key).or_insert(SourceStatus {
            source,
            last_good_ms: None,
            healthy: false,
        });
        entry.healthy = ok;
        if ok {
            entry.last_good_ms = Some(now_ms());
        }
    }

    /// Reads what `dirty` names and publishes the world when it differs from the last one.
    ///
    /// * `dirty` - what to read again.
    ///
    /// Returns `Err` only when the connection is closed (the watch is over).
    fn step(&mut self, dirty: &Dirty) -> Result<(), Error> {
        self.skip = false;
        if dirty.list || dirty.all_structure {
            self.read_list()?;
        }
        let ids: Vec<String> = self.list.iter().map(|(id, _)| id.clone()).collect();
        for id in &ids {
            if dirty.all_structure || dirty.sessions.contains(id) || !self.sessions.contains_key(id)
            {
                self.read_session(id)?;
            }
        }
        // A session that is gone loses its caches; so does every block that is no longer in any session.
        self.sessions.retain(|id, _| ids.contains(id));
        self.sources.retain(|_, s| match &s.source {
            SourceKind::SessionList => true,
            SourceKind::Session(id) | SourceKind::Terminals(id) => ids.contains(id),
        });
        self.read_content(dirty.content)?;
        self.publish();
        Ok(())
    }

    /// Reads `session.list`.
    fn read_list(&mut self) -> Result<(), Error> {
        match self.read("session.list", json!({}))? {
            Read::Value(answer) => {
                self.list = answer["sessions"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(&[])
                    .iter()
                    .filter_map(|s| {
                        Some((
                            s["session_id"].as_str()?.to_owned(),
                            s["label"].as_str().unwrap_or_default().to_owned(),
                        ))
                    })
                    .collect();
                self.note("sessions".into(), SourceKind::SessionList, true);
            }
            Read::Failed | Read::Gone => {
                self.note("sessions".into(), SourceKind::SessionList, false);
            }
        }
        Ok(())
    }

    /// Reads one session's view and block list.
    ///
    /// * `id` - the session.
    fn read_session(&mut self, id: &str) -> Result<(), Error> {
        let key = format!("session:{id}");
        let source = SourceKind::Session(id.to_owned());
        let view = self.read("session.view", json!({"session_id": id}))?;
        let blocks = self.read("session.list_blocks", json!({"session_id": id}))?;
        if matches!(view, Read::Gone) || matches!(blocks, Read::Gone) {
            // The session was destroyed after the list was read; its event is on the way.
            self.list.retain(|(listed, _)| listed != id);
            self.sessions.remove(id);
            self.sources.remove(&key);
            return Ok(());
        }
        let cache = self.sessions.entry(id.to_owned()).or_default();
        let mut ok = true;
        match view {
            Read::Value(view) => {
                cache.revision = view["revision"].as_u64();
                cache.view = view;
            }
            _ => ok = false,
        }
        match blocks {
            Read::Value(blocks) => cache.blocks = blocks,
            _ => ok = false,
        }
        self.note(key, source, ok);
        Ok(())
    }

    /// The sessions as the mapping reads them, in the server's order.
    fn session_reads(&self) -> Vec<SessionRead> {
        self.list
            .iter()
            .map(|(id, label)| {
                let cache = self.sessions.get(id).cloned().unwrap_or_default();
                // The view carries the label that `session_label_changed` moved; the list's is older.
                let view_label = cache.view["label"].as_str().filter(|l| !l.is_empty());
                SessionRead {
                    id: id.clone(),
                    label: view_label.unwrap_or(label).to_owned(),
                    view: cache.view,
                    blocks: cache.blocks,
                }
            })
            .collect()
    }

    /// Asks the terminal blocks' methods.
    ///
    /// * `all` - ask every block; otherwise only the blocks that have no answers yet.
    fn read_content(&mut self, all: bool) -> Result<(), Error> {
        let reads = self.session_reads();
        let mut live = BTreeSet::new();
        for read in &reads {
            let mut ok = true;
            for block in mapping::terminal_blocks(read) {
                live.insert(block.clone());
                if !all && self.pulls.contains_key(&block) {
                    continue;
                }
                let mut pulls = self.pulls.get(&block).cloned().unwrap_or_default();
                for method in BLOCK_METHODS {
                    match self.read_block(&read.id, &block, method)? {
                        Read::Value(value) => set_pull(&mut pulls, method, value),
                        Read::Failed => ok = false,
                        // The block closed after the structure was read; its event is on the way.
                        Read::Gone => break,
                    }
                }
                self.pulls.insert(block, pulls);
            }
            self.note(
                format!("terminals:{}", read.id),
                SourceKind::Terminals(read.id.clone()),
                ok,
            );
        }
        self.pulls.retain(|block, _| live.contains(block));
        Ok(())
    }

    /// Rebuilds the world and publishes it when it differs from the last one.
    fn publish(&mut self) {
        let reads = self.session_reads();
        let facts = self.connection.facts();
        let mapped = mapping::map_world(&MapInput {
            connection: &self.config.connection,
            host_id: &facts.host_id,
            machine_name: &self.config.machine_name,
            version: &facts.rex_version,
            client_id: self.connection.client_id(),
            sessions: &reads,
            pulls: &self.pulls,
        });
        let mut slot = self.shared.lock();
        slot.status.sources = {
            let mut list: Vec<SourceStatus> = self.sources.values().cloned().collect();
            list.sort_by_key(|s| format!("{:?}", s.source));
            list
        };
        slot.session_of = mapped.session_of;
        if self.published && slot.world.machines == mapped.machines {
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
            mapped.machines,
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

/// Stores one block method's answer.
///
/// * `pulls` - what is held of the block.
/// * `method` - which method answered.
/// * `value` - its answer.
fn set_pull(pulls: &mut BlockPulls, method: &str, value: Value) {
    match method {
        "title" => pulls.title = Some(value),
        "pwd" => pulls.pwd = Some(value),
        "process" => pulls.process = Some(value),
        "program_status" => pulls.status = Some(value),
        "size" => pulls.size = Some(value),
        _ => {}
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

#[cfg(test)]
mod tests {
    use super::*;

    /// An event as the control stream delivers it.
    fn event(name: &str, payload: Value) -> RexEvent {
        RexEvent {
            seq: 1,
            name: name.to_owned(),
            payload,
        }
    }

    /// A session event with an inner event.
    fn inner(session: &str, kind: &str, payload: Value) -> RexEvent {
        event(
            "session_event",
            json!({"session_id": session, "event": {"type": kind, "payload": payload}}),
        )
    }

    /// What the events say, with one session's view at revision 5 held.
    fn noted(events: &[RexEvent]) -> Dirty {
        let revisions = HashMap::from([("s1".to_owned(), 5u64)]);
        let mut dirty = Dirty::default();
        for e in events {
            note_event(e, &revisions, &mut dirty);
        }
        dirty
    }

    // TEST:rex_watch[events_tell_what_to_read_again]
    #[test]
    fn events_tell_what_to_read_again() {
        for name in ["session_created", "session_destroyed", "session_moved"] {
            let dirty = noted(&[event(name, json!({"session_id": "s2"}))]);
            assert!(dirty.list, "{name}");
            assert!(dirty.sessions.is_empty() && !dirty.content, "{name}");
        }
        // A view revision that is not newer than the one held changes nothing: it can arrive out of order.
        for revision in [4, 5] {
            let dirty = noted(&[inner(
                "s1",
                "session_view_changed",
                json!({"revision": revision}),
            )]);
            assert!(!dirty.any(), "revision {revision}");
        }
        let dirty = noted(&[inner("s1", "session_view_changed", json!({"revision": 6}))]);
        assert_eq!(dirty.sessions, BTreeSet::from(["s1".to_owned()]));
        // A session whose view is not held yet is read whatever the revision, and so is an event without one.
        let dirty = noted(&[inner("s9", "session_view_changed", json!({"revision": 1}))]);
        assert_eq!(dirty.sessions, BTreeSet::from(["s9".to_owned()]));
        let dirty = noted(&[inner("s1", "session_view_changed", json!({}))]);
        assert_eq!(dirty.sessions, BTreeSet::from(["s1".to_owned()]));
        // A detached block is not in the view, so its own events must be read.
        for kind in ["block_created", "block_closed", "block_owner_changed"] {
            let dirty = noted(&[inner("s1", kind, json!({"block_id": "b"}))]);
            assert_eq!(dirty.sessions, BTreeSet::from(["s1".to_owned()]), "{kind}");
        }
        // The rest says nothing the world holds.
        for e in [
            inner("s1", "client_connected", json!({})),
            inner(
                "s1",
                "window_created",
                json!({"window_id": "w", "label": "x"}),
            ),
            inner("s1", "block_event", json!({})),
            event("hosts_changed", json!({"hash": "h"})),
            event("session_event", json!({"event": {"type": "block_created"}})),
        ] {
            assert!(!noted(&[e]).any());
        }
        // A dropped event is read again where it happened: the session it names, else the list.
        let dirty = noted(&[event(
            "event_dropped",
            json!({"event_type": "session_view_changed", "session_id": "s2", "size": 9}),
        )]);
        assert_eq!(dirty.sessions, BTreeSet::from(["s2".to_owned()]));
        let dirty = noted(&[event(
            "event_dropped",
            json!({"event_type": "hosts_changed", "size": 9}),
        )]);
        assert!(dirty.list);
        // Several events add up.
        let dirty = noted(&[
            event("session_created", json!({})),
            inner("s1", "block_closed", json!({})),
            inner("s1", "session_view_changed", json!({"revision": 9})),
        ]);
        assert!(dirty.list);
        assert_eq!(dirty.sessions.len(), 1);
        assert!(Dirty::everything().any() && Dirty::everything().all_structure);
        assert!(!Dirty::default().any());
    }
}
