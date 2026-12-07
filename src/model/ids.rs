//! Identity types (design section 5.1).
//!
//! Every id says where the object lives. A backend's own id text (`native`) is never unique on its own:
//! herdr-core reuses `herdr-core` and `herdr-core.1` on every machine, and a tab's id is unique only inside its
//! workspace. The library never asks a caller to parse an id.

use serde::{Deserialize, Serialize};

/// Names one connection. Chosen by the caller and opaque to the library.
// TEST:model_fixtures[repeated_native_ids_stay_distinct]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConnectionId(String);

impl ConnectionId {
    /// Makes a connection id from the caller's own text.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// Returns the text of the id.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A machine's identity inside one connection; never an editable display name.
// TEST:model_fixtures[repeated_native_ids_stay_distinct]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MachineId(String);

impl MachineId {
    /// Makes a machine id from the backend's stable identity text.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// Returns the text of the id.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A machine anywhere: the connection it was read from plus its id there. Every reference to a machine uses this.
// TEST:model_fixtures[same_core_on_two_connections_merges_by_concatenation]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ScopedMachineId {
    /// The connection the machine was read from.
    pub connection: ConnectionId,
    /// The machine's id inside that connection.
    pub machine: MachineId,
}

impl ScopedMachineId {
    /// Makes a scoped machine id.
    ///
    /// * `connection` - the connection the machine was read from.
    /// * `machine` - the machine's id inside that connection.
    pub fn new(connection: ConnectionId, machine: MachineId) -> Self {
        Self {
            connection,
            machine,
        }
    }
}

/// Where an object lives plus the backend's own text for it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ObjectId {
    /// The machine the object lives on.
    pub machine: ScopedMachineId,
    /// The backend's own id text (`t7`, `block:<uuid>`), which is also what routing needs.
    pub native: String,
}

impl ObjectId {
    /// Makes an object id.
    ///
    /// * `machine` - the machine the object lives on.
    /// * `native` - the backend's own id text.
    pub fn new(machine: ScopedMachineId, native: impl Into<String>) -> Self {
        Self {
            machine,
            native: native.into(),
        }
    }
}

/// Identifies a workspace (herdr-core: a space; Rex: a session).
// TEST:model_fixtures[repeated_native_ids_stay_distinct]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkspaceId(pub ObjectId);

impl WorkspaceId {
    /// Makes a workspace id.
    ///
    /// * `machine` - the machine the workspace lives on.
    /// * `native` - the backend's own id text.
    pub fn new(machine: ScopedMachineId, native: impl Into<String>) -> Self {
        Self(ObjectId::new(machine, native))
    }
}

/// Identifies a pane (herdr-core: a terminal; Rex: a block).
// TEST:model_fixtures[repeated_native_ids_stay_distinct]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PaneId(pub ObjectId);

impl PaneId {
    /// Makes a pane id.
    ///
    /// * `machine` - the machine the pane lives on.
    /// * `native` - the backend's own id text.
    pub fn new(machine: ScopedMachineId, native: impl Into<String>) -> Self {
        Self(ObjectId::new(machine, native))
    }
}

/// Identifies a tab (herdr-core: a tab label group; Rex: a window).
///
/// A tab's native id is unique only inside its workspace (herdr-core: `herdr-core.1`), so the id carries the workspace.
// TEST:model_fixtures[repeated_native_ids_stay_distinct]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TabId {
    /// The workspace the tab belongs to.
    pub workspace: WorkspaceId,
    /// The backend's own id text for the tab, unique only inside that workspace.
    pub native: String,
}

impl TabId {
    /// Makes a tab id.
    ///
    /// * `workspace` - the workspace the tab belongs to.
    /// * `native` - the backend's own id text for the tab.
    pub fn new(workspace: WorkspaceId, native: impl Into<String>) -> Self {
        Self {
            workspace,
            native: native.into(),
        }
    }
}
