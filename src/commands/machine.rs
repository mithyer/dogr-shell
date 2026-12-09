//! The answer of `machine_ls` (design D34, D35): the machines a backend reaches, without their terminals.
//!
//! The world also lists machines, but each one carries its workspaces, and a list made by `machine.list` has none:
//! showing an empty `workspaces` would read as "no terminals there". This type has only what the call knows.
//!
//! Two backends fill it differently. herdr-core connects every machine of its list itself, so each entry has a link
//! state and may have a route. A Rex server only keeps a list of addresses (its host list) and a client opens its own
//! connection to each, so those entries are [`Origin::AddressBook`] with the addresses in `endpoints` and no link.

use serde::{Deserialize, Serialize};

use crate::model::{
    ConnectionId, LinkState, Machine, MachineId, Origin, Redactor, Route, ScopedMachineId,
};

/// One machine as `machine_ls` shows it.
// TEST:commands_model[a_machine_entry_has_no_terminals_and_is_redacted, an_address_book_entry_has_endpoints_and_no_link]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineEntry {
    /// The machine's own id: what `--on` takes, besides the name.
    pub id: String,
    /// The name shown to people; the other thing `--on` takes. It may be edited and reused.
    pub name: String,
    /// The host name or address the machine is reached at, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Whether the machine is the backend's own host, one it reaches, or only an address it keeps.
    pub origin: Origin,
    /// How a proxied machine is reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<Route>,
    /// The addresses the machine can be reached at, in the order to try them. Only an address-book entry has them (a
    /// Rex host-list entry); a machine herdr-core reaches has one [`MachineEntry::route`] instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<String>,
    /// The state of the link to the machine. `None` for an address-book entry: the backend does not connect it, so it
    /// has no state to report, and a made-up one would read as "unreachable" or "connected".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkState>,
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
            endpoints: Vec::new(),
            link: Some(machine.link.clone()),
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
    /// Returns the redacted copies in the same order. A redacted id, name and address name no real machine, so the list
    /// is for reading only.
    // TEST:commands_model[a_machine_entry_has_no_terminals_and_is_redacted, an_address_book_entry_has_endpoints_and_no_link]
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
                    // The redactor needs a whole machine, which always has a link; the entry's own (possibly absent)
                    // link is put back below, so this value never shows.
                    link: entry.link.clone().unwrap_or(LinkState::Connected),
                    link_detail: entry.link_detail.clone(),
                    version: entry.version.clone(),
                    temporary: entry.temporary,
                    workspaces: Vec::new(),
                    unplaced: Vec::new(),
                };
                let mut redacted = MachineEntry::from_machine(&redactor.machine(&machine));
                redacted.link = entry.link.clone();
                // An address is as personal as a host name: the same address gets the same placeholder in every entry.
                redacted.endpoints = entry
                    .endpoints
                    .iter()
                    .map(|address| redactor.text("endpoint", address))
                    .collect();
                redacted
            })
            .collect()
    }
}
