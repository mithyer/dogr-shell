//! The answer of `machine_ls` (design D34, D35): the machines a backend reaches, without their terminals.
//!
//! The world also lists machines, but each one carries its workspaces, and a list made by `machine.list` has none:
//! showing an empty `workspaces` would read as "no terminals there". This type has only what the call knows.
//!
//! Two backends fill it differently. herdr-core connects every machine of its list itself, so each entry has a link
//! state and may have a route. A Rex server only keeps a list of addresses (its host list) and a client opens its own
//! connection to each, so those entries are [`Origin::AddressBook`] with the addresses in `endpoints` and no link.
//!
//! The same module has the request of `machine_add` ([`MachineAdd`], D36) and the lookup of a machine by the text a
//! person typed ([`find`]), which `machine_rm` and `machine_connect` share.

use serde::{Deserialize, Serialize};

use crate::error::{ActionRequired, Error, ErrorKind};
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

/// The request of `machine_add`: the same type for both backends, with the fields of each (design D36).
///
/// herdr-core takes an ssh destination or a command, and connects the machine itself. Rex takes a label and the
/// addresses to try, and only stores them: it does not connect a listed host. A backend refuses, before it sends
/// anything, a field that is not its own.
// TEST:commands_model[a_machine_add_request_is_plain_and_leaves_out_what_is_not_set]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineAdd {
    /// The name to show. herdr-core derives one from the target when it is absent (a `via` machine needs one); Rex
    /// needs it, because the label is how a host is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// herdr-core: an ssh destination (`user@host`, `user@host:port`, a name from the ssh configuration).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// herdr-core: a command that runs a shell line on the machine, given as its last argument.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    /// herdr-core: the session on that machine (its default one when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// herdr-core: a short-lived machine, which a client may show apart.
    #[serde(default, skip_serializing_if = "is_false")]
    pub temporary: bool,
    /// Rex: the addresses that reach the host, in the order to try them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<String>,
}

/// For `skip_serializing_if`: a flag that is off is not written.
fn is_false(value: &bool) -> bool {
    !*value
}

impl MachineAdd {
    /// Refuses a text field that is present and empty: the person almost certainly did not mean it, and a backend
    /// would answer with a vaguer error.
    ///
    /// # Errors
    /// `Protocol` with `ActionRequired::InvalidInput`, naming the field.
    // TEST:commands_model[a_machine_add_request_is_plain_and_leaves_out_what_is_not_set]
    pub fn check_texts(&self) -> Result<(), Error> {
        let fields = [
            ("name", self.name.as_deref()),
            ("ssh target", self.target.as_deref()),
            ("via command", self.via.as_deref()),
            ("session", self.session.as_deref()),
        ];
        for (what, text) in fields {
            if text.is_some_and(|text| text.trim().is_empty()) {
                return Err(invalid(format!("the machine's {what} is empty")));
            }
        }
        if self
            .endpoints
            .iter()
            .any(|address| address.trim().is_empty())
        {
            return Err(invalid("an endpoint is empty"));
        }
        Ok(())
    }
}

/// The error of a request the person must change.
///
/// * `message` - what is wrong.
pub(crate) fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Protocol, message).with_action(ActionRequired::InvalidInput)
}

/// Finds the machine a person named, in a list that `machine_ls` gave.
///
/// The text is an id or a name, as `machine_ls` shows them; an id wins, because an id never points at another machine
/// and a name can be edited and reused. Both backends use this one rule, so `machine rm` and `machine connect` mean
/// the same on either.
///
/// * `entries` - the list, host first.
/// * `text` - what the person typed.
///
/// Returns the entry that was named.
///
/// # Errors
/// `Protocol` with `InvalidInput` for an empty text; `NotFound` when no entry has that id or name; `Unsupported` when
/// it names the backend's own host, which is not an added machine and cannot be removed, renamed or connected.
// TEST:commands_model[a_machine_is_found_by_id_then_by_name]
pub fn find<'a>(entries: &'a [MachineEntry], text: &str) -> Result<&'a MachineEntry, Error> {
    if text.is_empty() {
        return Err(invalid("the machine's name or id is empty"));
    }
    let entry = entries
        .iter()
        .find(|entry| entry.id == text)
        .or_else(|| entries.iter().find(|entry| entry.name == text))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::NotFound,
                format!("no machine has the name or id {text:?}; `machine ls` lists them"),
            )
        })?;
    if entry.origin == Origin::Host {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "{text:?} is the machine this connection runs on, not an added one; it cannot be removed, renamed or connected"
            ),
        ));
    }
    Ok(entry)
}
