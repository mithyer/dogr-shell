//! The answer of `machine_ls` (design D34): the machines a backend reaches, without their terminals.
//!
//! The world also lists machines, but each one carries its workspaces, and a list made by `machine.list` has none:
//! showing an empty `workspaces` would read as "no terminals there". This type has only what the call knows.

use serde::{Deserialize, Serialize};

use crate::model::{
    ConnectionId, LinkState, Machine, MachineId, Origin, Redactor, Route, ScopedMachineId,
};

/// One machine as `machine_ls` shows it.
// TEST:commands_model[a_machine_entry_has_no_terminals_and_is_redacted]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineEntry {
    /// The machine's own id: what `--on` takes, besides the name.
    pub id: String,
    /// The name shown to people; the other thing `--on` takes. It may be edited and reused.
    pub name: String,
    /// The host name or address the machine is reached at, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Whether the machine is the backend's own host or one it reaches.
    pub origin: Origin,
    /// How a proxied machine is reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<Route>,
    /// The state of the link to the machine.
    pub link: LinkState,
    /// The backend's own words for why the link is down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_detail: Option<String>,
    /// The backend version on the machine, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// True when the machine is not kept (a temporary connection).
    pub temporary: bool,
}

impl MachineEntry {
    /// Takes the facts of a machine and leaves its terminals out.
    ///
    /// * `machine` - the machine, as a backend's list gives it.
    pub fn from_machine(machine: &Machine) -> MachineEntry {
        MachineEntry {
            id: machine.id.machine.as_str().to_owned(),
            name: machine.name.clone(),
            host: machine.host.clone(),
            origin: machine.origin,
            route: machine.route.clone(),
            link: machine.link.clone(),
            link_detail: machine.link_detail.clone(),
            version: machine.version.clone(),
            temporary: machine.temporary,
        }
    }

    /// Copies a list of entries with every personal text replaced by a placeholder, as
    /// [`crate::model::World::redacted`] does for the machines of a world.
    ///
    /// * `entries` - the entries to copy; one call numbers the placeholders across the whole list.
    ///
    /// Returns the redacted copies in the same order. A redacted id and name name no real machine, so the list is for
    /// reading only.
    // TEST:commands_model[a_machine_entry_has_no_terminals_and_is_redacted]
    pub fn redact_all(entries: &[MachineEntry]) -> Vec<MachineEntry> {
        let mut redactor = Redactor::default();
        entries
            .iter()
            .map(|entry| {
                // The redactor works on a whole machine; the connection part is one fixed word that it replaces too.
                let machine = Machine {
                    id: ScopedMachineId::new(
                        ConnectionId::new("connection"),
                        MachineId::new(entry.id.as_str()),
                    ),
                    name: entry.name.clone(),
                    host: entry.host.clone(),
                    origin: entry.origin,
                    route: entry.route.clone(),
                    link: entry.link.clone(),
                    link_detail: entry.link_detail.clone(),
                    version: entry.version.clone(),
                    temporary: entry.temporary,
                    workspaces: Vec::new(),
                    unplaced: Vec::new(),
                };
                MachineEntry::from_machine(&redactor.machine(&machine))
            })
            .collect()
    }
}
