//! Backend information and capabilities (design section 4.2).
//!
//! Capabilities are discovered at run time from the backend itself, never from cargo features.

use serde::{Deserialize, Serialize};

use super::ids::ScopedMachineId;

/// Which kind of backend a connection talks to.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum BackendKind {
    /// herdr-core.
    Herdr,
    /// Rex.
    Rex,
    /// dogr-backend: Dogr's own fork of herdr-core. It speaks the same wire protocol (so the herdr adapter serves it),
    /// keeps its files under its own names (`dogr-backend`, `DGRN_*`), and adds calls of its own, such as the paged
    /// history of a terminal.
    DogrBackend,
}

impl BackendKind {
    /// The name as it is written in JSON and on a command line: `herdr`, `rex` or `dogr_backend`.
    pub fn as_str(self) -> &'static str {
        match self {
            BackendKind::Herdr => "herdr",
            BackendKind::Rex => "rex",
            BackendKind::DogrBackend => "dogr_backend",
        }
    }

    /// Whether the backend speaks herdr-core's wire protocol, so that the herdr adapter ([`crate::herdr`]) serves it.
    ///
    /// A caller that behaves the same for every core of that family asks this instead of comparing with
    /// [`BackendKind::Herdr`], which would leave dogr-backend out.
    ///
    /// Returns true for herdr-core and dogr-backend, false for Rex.
    // TEST:model_fixtures[the_herdr_family_is_told_apart_from_rex]
    pub fn speaks_herdr(self) -> bool {
        matches!(self, BackendKind::Herdr | BackendKind::DogrBackend)
    }
}

/// Something a backend can do. A client reads these instead of branching on the backend's name.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Capability {
    /// Live terminal stream with input and resize.
    TerminalAttach,
    /// The stream begins with a `Restore` item.
    RestoreSnapshot,
    /// `Input::Bytes` may hold any bytes.
    BinaryInput,
    /// The client's automatic terminal replies reach the program.
    AutomaticReplies,
    /// Effective size changes arrive in order with output.
    ResizeNotifications,
    /// A lost stream can continue without a new snapshot.
    StreamResume,
    /// Attach without driving the terminal size.
    ObserveOnly,
    /// The backend owns splits; otherwise the client keeps its own layout document.
    LayoutServerOwned,
    /// Opaque named JSON documents with compare-and-set.
    Documents,
    /// Add, remove and connect machines.
    MachineAdmin,
    /// Run a command on the machine and read the result.
    MachineExec,
    /// Start, close and label terminals.
    TerminalAdmin,
    /// Idle, working, blocked, done.
    AgentStatus,
    /// Move files to and from the machine.
    FileTransfer,
    /// Read a terminal's rows page by page at the caller's own width, from its stored lines and its live screen
    /// ([`crate::TerminalHistory`]: `history_metrics`, `history_fetch`, `history_copy`). Only dogr-backend has it.
    PagedHistory,
    /// Search a terminal's whole history in windows of lines ([`crate::TerminalHistory::history_search`]). Only
    /// dogr-backend has it.
    HistorySearch,
    /// Read the text of a history search as a regular expression ([`crate::HistorySearch::regex`]). Only a
    /// dogr-backend that announces the feature `regex_search` has it; an older one would search for the pattern as a
    /// literal, so a caller that offers the choice reads this first.
    RegexSearch,
    /// Report the questions the operating system asks before the backend may open a protected folder
    /// ([`crate::Terminals::folder_access`]). Only a dogr-backend that runs from the Dogr Backend app on a Mac has it.
    FolderAccess,
    /// Give single arguments, by name, of the command that starts a terminal's program again
    /// ([`crate::Terminals::resume_args`]). Only a dogr-backend from 0.1.23-d5 on has it.
    ResumeArgs,
}

/// Where a capability was confirmed: the whole connection, one machine, or one attachment.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CapabilityScope {
    /// Confirmed for the whole connection.
    Connection,
    /// Confirmed for one machine only.
    Machine(ScopedMachineId),
    /// Confirmed for one attachment; withdrawn when that attachment ends.
    Attachment,
}

/// A capability and the level at which the backend confirmed it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ScopedCapability {
    /// The capability.
    pub capability: Capability,
    /// Where it was confirmed.
    pub scope: CapabilityScope,
}

/// What a connected backend is, as read from the backend itself during the handshake.
// TEST:model_fixtures[capability_scopes_are_kept_apart]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendInfo {
    /// The backend kind.
    pub kind: BackendKind,
    /// The backend's own version text (herdr-core version, Rex server version).
    pub version: String,
    /// The protocol generation or major line, when the backend has one (herdr-core's generation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u32>,
    /// The negotiated protocol revision, when the backend has one (Rex `api_revision`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u32>,
    /// What this connection can do, each with the scope it was confirmed for.
    pub capabilities: Vec<ScopedCapability>,
}

impl BackendInfo {
    /// Tells whether a capability is confirmed for the whole connection.
    ///
    /// * `capability` - the capability to look for.
    ///
    /// Returns true only for the `Connection` scope; a capability confirmed for one machine or one attachment
    /// does not count, because it cannot be relied on everywhere.
    pub fn supports(&self, capability: Capability) -> bool {
        self.confirmed(capability, &CapabilityScope::Connection)
    }

    /// Tells whether a capability is confirmed at an exact scope.
    ///
    /// * `capability` - the capability to look for.
    /// * `scope` - the scope it must have been confirmed for.
    ///
    /// Returns true when the list holds that capability at that scope.
    pub fn confirmed(&self, capability: Capability, scope: &CapabilityScope) -> bool {
        self.capabilities
            .iter()
            .any(|c| c.capability == capability && &c.scope == scope)
    }
}
