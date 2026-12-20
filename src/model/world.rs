//! The unified world: machines, workspaces, tabs and panes (design section 5.2).
//!
//! The types are the one source of truth for the JSON output (decision D6). A field that is `None` is
//! unknown and is absent from the JSON; `null` has no second meaning.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::capability::BackendInfo;
use super::ids::{PaneId, ScopedMachineId, TabId, WorkspaceId};

/// The schema string of the world document. It changes when a field changes meaning.
pub const WORLD_SCHEMA: &str = "dogr-shell.world/1";

/// Gives the default schema string to a document that leaves the field out.
fn default_schema() -> String {
    WORLD_SCHEMA.to_string()
}

/// One snapshot of everything one connection can see.
///
/// `epoch` changes whenever the sequence of the underlying source restarts; `seq` rises within an epoch. A consumer
/// discards a world whose `(epoch, seq)` is not newer than the one it holds.
// TEST:model_fixtures[golden_files_match_builders, golden_files_round_trip]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct World {
    /// The schema of this document; always [`WORLD_SCHEMA`] for a document this version writes.
    #[serde(default = "default_schema")]
    pub schema: String,
    /// The incarnation of the source this world was read from.
    pub epoch: u64,
    /// The position of this world inside its epoch.
    pub seq: u64,
    /// What the backend is and what it can do. The schema string above covers this type too.
    pub backend: BackendInfo,
    /// The machines of this connection, in the backend's order.
    pub machines: Vec<Machine>,
}

impl World {
    /// Makes a world with the current schema string.
    ///
    /// * `epoch` - the incarnation of the source.
    /// * `seq` - the position inside the epoch.
    /// * `backend` - the backend information.
    /// * `machines` - the machines of the connection.
    pub fn new(epoch: u64, seq: u64, backend: BackendInfo, machines: Vec<Machine>) -> Self {
        Self {
            schema: WORLD_SCHEMA.to_string(),
            epoch,
            seq,
            backend,
            machines,
        }
    }

    /// Lists every pane of the world: the panes of all tabs and the unplaced ones.
    ///
    /// Returns an iterator in machine order, then workspace, tab and pane order, with each machine's unplaced
    /// panes last.
    pub fn panes(&self) -> impl Iterator<Item = &Pane> {
        self.machines.iter().flat_map(|m| {
            m.workspaces
                .iter()
                .flat_map(|w| w.tabs.iter().flat_map(|t| t.panes.iter()))
                .chain(m.unplaced.iter())
        })
    }
}

/// A participant in a world that has terminals.
// TEST:model_fixtures[origin_and_route_tell_host_from_proxied]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    /// The machine's identity, scoped to its connection.
    pub id: ScopedMachineId,
    /// The name shown to people. It may be edited and reused, so it is never an identity.
    pub name: String,
    /// The host name or address the machine is reached at, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Whether the machine is the connection's own host or one it reaches. Locality is never inferred from the
    /// name or the host.
    pub origin: Origin,
    /// How a proxied machine is reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<Route>,
    /// The state of the link to the machine.
    pub link: LinkState,
    /// The backend's own words for why the link is down. Never a route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_detail: Option<String>,
    /// The backend version on the machine, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// True when the machine is not kept (a temporary connection).
    pub temporary: bool,
    /// The workspaces of the machine, in display order.
    pub workspaces: Vec<Workspace>,
    /// Panes that exist but sit in no tab: detached Rex blocks, and herdr-core terminals carrying the label the
    /// caller named as `unplaced_label`.
    pub unplaced: Vec<Pane>,
}

/// Where a machine sits relative to the connection that reported it.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Origin {
    /// The machine the connection itself runs on.
    Host,
    /// A machine the connection's host reaches (herdr-core: added with `machine.add`).
    Proxied,
    /// An address the backend keeps in a list and does not connect itself (Rex: an entry of the server's host list,
    /// which a client opens its own connection to). It is only ever in a machine list, never on a machine of a
    /// [`World`], because it has no terminals the connection could show.
    AddressBook,
}

/// How a proxied machine is reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    /// The target text: an address for `Ssh`, the command line for `Command`.
    pub target: String,
    /// The kind of route.
    pub kind: RouteKind,
}

/// The kinds of route a machine can have.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RouteKind {
    /// The system `ssh`.
    Ssh,
    /// A command that carries the connection.
    Command,
    /// A kind this library does not know; the text is the backend's own word.
    Other(String),
}

/// The state of the link to a machine.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LinkState {
    /// The link works.
    Connected,
    /// The link is being made.
    Connecting,
    /// The machine needs a login first.
    NeedsLogin,
    /// The machine cannot be reached.
    Unreachable,
    /// A state this library does not know. A client must not read it as "away" or "broken".
    Other(String),
}

/// A group of tabs (herdr-core: a space; Rex: a session).
// TEST:model_fixtures[names_and_labels_stay_apart]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    /// The workspace's identity.
    pub id: WorkspaceId,
    /// Set only when the backend's own document names the workspace. A client tells "named by a person" from
    /// "derived" by `name.is_some()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The effective display text: the name when there is one, else a text the adapter derives.
    pub label: String,
    /// True for a group the adapter made because a terminal lacks a grouping label. A client must not recognize it
    /// by comparing id text.
    pub implicit: bool,
    /// The folder the workspace belongs to, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// The tabs, in display order.
    pub tabs: Vec<Tab>,
}

/// A tab (herdr-core: a tab label group; Rex: a window).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    /// The tab's identity, which carries its workspace.
    pub id: TabId,
    /// Set only when the backend's own document names the tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The effective display text.
    pub label: String,
    /// The panes of the tab, in the backend's order.
    pub panes: Vec<Pane>,
    /// The layout the backend owns. `None` for herdr-core, where the client keeps its own layout document.
    ///
    /// The shape of [`Layout`] is provisional until Rex fixtures exist (milestone 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<Layout>,
}

/// One terminal (herdr-core: a terminal; Rex: a block of a terminal flavor).
// TEST:model_fixtures[golden_files_round_trip, empty_label_value_is_not_a_label]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pane {
    /// The pane's identity.
    pub id: PaneId,
    /// A name a person gave the terminal, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The title the program printed, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The effective working folder: the foreground process's folder when it is not empty, else the folder the
    /// terminal started in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The application name the program itself reported (herdr: `status.app`), exactly as reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// The foreground process, independent of `program`, where the backend gives it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground: Option<Foreground>,
    /// The state the backend reports, mapped to one enum. Whether it counts for a given pane is client policy.
    pub activity: Activity,
    /// The terminal's grid; `None` when the backend reports none (a zero is not a size).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<Size>,
    /// Who controls the size, relative to this library's attachment.
    pub size_owner: SizeOwner,
    /// How the program ended, when it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exited: Option<Exit>,
    /// The backend's raw labels, for example the keys a client uses to mark its own panes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

impl Pane {
    /// Tells whether the pane carries a label.
    ///
    /// * `key` - the label key to look for.
    ///
    /// Returns true only when the key is present and its value is not empty. A key with an empty value is an
    /// ordinary pane: this is the rule that decides which terminals are unplaced.
    pub fn has_label(&self, key: &str) -> bool {
        self.labels.get(key).is_some_and(|v| !v.is_empty())
    }
}

/// The foreground process of a pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Foreground {
    /// The process name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The command line, when known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub argv: Vec<String>,
    /// The process's working folder, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The process id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// What a program is doing, as the backend reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    /// The reported state.
    pub state: ActivityState,
    /// True when the backend reported an error state, which the state enum shows as `Blocked`.
    pub failed: bool,
    /// Milliseconds since the Unix epoch: when the program last reported its state, else when the terminal was
    /// created, else `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    /// How many turns the program has ended in this terminal, when the backend counts them: the count goes up each time
    /// the program stops working (it finished, was interrupted, asks a question or exited). A change of `since` without
    /// a change of this count is not a finished turn (the program only changed its word, for example from `done` to
    /// `idle`). `None` when the backend gives no count (Rex, an older core).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
}

/// The states of [`Activity`].
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ActivityState {
    /// Waiting for input.
    Idle,
    /// Busy.
    Working,
    /// Waiting for a person, or failed.
    Blocked,
    /// Finished its work.
    Done,
    /// The backend says nothing about it.
    Unknown,
}

/// A terminal grid size in cells. Both numbers are above zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    /// Columns.
    pub cols: u16,
    /// Rows.
    pub rows: u16,
}

/// Who controls a terminal's size, relative to this library's attachment.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SizeOwner {
    /// This attachment controls it.
    Me,
    /// Another viewer controls it.
    Other,
    /// Nobody does.
    Nobody,
    /// No evidence yet.
    Unknown,
}

/// How a program ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exit {
    /// The exit code, when the program exited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The signal number, when a signal ended it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
}

/// The layout of one tab when the backend owns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    /// The layers from bottom to top.
    pub layers: Vec<Layer>,
}

/// One layer of a layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layer {
    /// Tiled or floating.
    pub kind: LayerKind,
    /// True when the layer is minimized.
    pub minimized: bool,
    /// The pane that fills the layer, when one is zoomed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoomed: Option<PaneId>,
    /// Where a floating layer sits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<Bounds>,
    /// The split tree of the layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<LayoutNode>,
}

/// The kinds of layer.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum LayerKind {
    /// Panes share the tab area by splits.
    Tiled,
    /// Panes float over the tab area.
    Floating,
}

/// A rectangle in thousandths of the tab area, so that it does not depend on the grid size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bounds {
    /// Left edge.
    pub x: u16,
    /// Top edge.
    pub y: u16,
    /// Width.
    pub width: u16,
    /// Height.
    pub height: u16,
}

/// A node of a split tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LayoutNode {
    /// A single pane.
    Pane {
        /// The pane shown here.
        pane: PaneId,
    },
    /// Two children side by side or one above the other.
    Split {
        /// The direction of the split.
        axis: Axis,
        /// The first child's share in thousandths.
        first_permille: u16,
        /// The first child (left or top).
        first: Box<LayoutNode>,
        /// The second child (right or bottom).
        second: Box<LayoutNode>,
    },
}

/// The direction of a split.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// Children sit side by side.
    Horizontal,
    /// Children sit one above the other.
    Vertical,
}
