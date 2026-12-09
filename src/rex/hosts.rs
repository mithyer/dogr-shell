//! Rex's host list as the machine list (design D35).
//!
//! A Rex server keeps a list of other servers by label (`hosts.list`, `hosts.put`, `hosts.remove`). Unlike herdr-core's
//! machine list, it does not connect them: a client opens its own connection to each (Q2). So an entry is an address
//! book entry: a label, the addresses to try in order, and no link state.

use serde_json::Value;

use crate::commands::MachineEntry;
use crate::error::{Error, ErrorKind};
use crate::model::{LinkState, Origin};

use super::control::ServerFacts;

/// The entry of the server this connection is on: the first line of the machine list, as herdr-core lists its own
/// host first.
///
/// * `facts` - what the server said about itself when the connection opened.
/// * `name` - the name the server's machine has in the world.
// TEST:rex_hosts[the_server_comes_first_then_its_host_list]
pub(crate) fn own(facts: &ServerFacts, name: &str) -> MachineEntry {
    MachineEntry {
        id: facts.host_id.clone(),
        name: name.to_owned(),
        host: None,
        origin: Origin::Host,
        route: None,
        endpoints: Vec::new(),
        link: Some(LinkState::Connected),
        link_detail: None,
        version: Some(facts.rex_version.clone()).filter(|v| !v.is_empty()),
        temporary: false,
    }
}

/// Reads the answer of `hosts.list` into address-book entries.
///
/// * `reply` - the answer's payload.
/// * `own_host_id` - the `host_id` of the server this connection is on. A list entry with the same `host_id` is this
///   very server, which [`own`] already shows, so it is left out instead of listed twice.
///
/// # Errors
/// `Protocol` when `hosts` is not a list, or an entry has no label or an address that is not text. A list is not
/// half-shown: an entry that cannot be read means the server and this library do not agree, which a person should
/// hear about.
// TEST:rex_hosts[the_server_comes_first_then_its_host_list, a_host_list_that_cannot_be_read_is_a_protocol_error]
pub(crate) fn address_book(reply: &Value, own_host_id: &str) -> Result<Vec<MachineEntry>, Error> {
    let bad = |what: &str| Error::new(ErrorKind::Protocol, format!("hosts.list: {what}"));
    let hosts = match reply.get("hosts") {
        // Rex may write an empty list as `null`.
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(hosts)) => hosts,
        Some(_) => return Err(bad("`hosts` is not a list")),
    };
    let mut entries = Vec::new();
    for host in hosts {
        let label = host
            .get("label")
            .and_then(Value::as_str)
            .filter(|label| !label.is_empty())
            .ok_or_else(|| bad("an entry has no label"))?;
        // `host_id` is what the entry's server reported when the entry was added; it is empty when that was not known.
        let host_id = host.get("host_id").and_then(Value::as_str).unwrap_or("");
        if !own_host_id.is_empty() && host_id == own_host_id {
            continue;
        }
        let endpoints = match host.get("endpoints") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(list)) => list
                .iter()
                .map(|address| {
                    address
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| bad("an address is not text"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(bad("an entry's addresses are not a list")),
        };
        entries.push(MachineEntry {
            // The server makes an id for every entry; the label is unique in the list, so it stands in for a missing id.
            id: host
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .unwrap_or(label)
                .to_owned(),
            name: label.to_owned(),
            host: None,
            origin: Origin::AddressBook,
            route: None,
            endpoints,
            link: None,
            link_detail: None,
            version: None,
            temporary: false,
        });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What the server said about itself in these tests.
    fn facts() -> ServerFacts {
        ServerFacts {
            rex_version: "1.0.1".into(),
            platform: "test".into(),
            api_revision: 31,
            host_id: "host-1".into(),
            instance_id: "i".into(),
        }
    }

    /// The server is the first line, with a link and its version; the list follows with addresses and no link, and an
    /// entry for this same server (same `host_id`) is not shown twice.
    // TEST:rex_hosts[the_server_comes_first_then_its_host_list]
    #[test]
    fn the_server_comes_first_then_its_host_list() {
        let own = own(&facts(), "rex");
        assert_eq!(
            (own.id.as_str(), own.origin, own.link.clone()),
            ("host-1", Origin::Host, Some(LinkState::Connected))
        );
        assert_eq!(own.version.as_deref(), Some("1.0.1"));
        let reply = json!({"hosts": [
            {"id": "host:a", "label": "studio", "host_id": "host-9", "icon": "desktop",
             "endpoints": ["studio.example.test", "unix:///tmp/x.sock"]},
            {"id": "host:me", "label": "same server", "host_id": "host-1", "endpoints": ["me.example.test"]},
            {"label": "bare", "endpoints": null},
        ], "hash": "h"});
        let list = address_book(&reply, "host-1").unwrap();
        let names: Vec<&str> = list.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["studio", "bare"]);
        assert_eq!(list[0].id, "host:a");
        assert_eq!(list[0].origin, Origin::AddressBook);
        assert_eq!(
            list[0].endpoints,
            ["studio.example.test", "unix:///tmp/x.sock"]
        );
        assert!(list[0].link.is_none() && list[0].route.is_none() && list[0].version.is_none());
        // No id: the label stands in. `null` addresses are none.
        assert_eq!(list[1].id, "bare");
        assert!(list[1].endpoints.is_empty());
        // An empty list, written either way.
        assert!(
            address_book(&json!({"hosts": []}), "host-1")
                .unwrap()
                .is_empty()
        );
        assert!(
            address_book(&json!({"hosts": null}), "host-1")
                .unwrap()
                .is_empty()
        );
        assert!(address_book(&json!({}), "host-1").unwrap().is_empty());
        // A server that reports no id of its own cannot be matched: nothing is left out.
        assert_eq!(address_book(&reply, "").unwrap().len(), 3);
    }

    /// An entry without a label, an address that is not text and a `hosts` that is not a list are all refused.
    // TEST:rex_hosts[a_host_list_that_cannot_be_read_is_a_protocol_error]
    #[test]
    fn a_host_list_that_cannot_be_read_is_a_protocol_error() {
        for reply in [
            json!({"hosts": "x"}),
            json!({"hosts": [{"endpoints": []}]}),
            json!({"hosts": [{"label": "", "endpoints": []}]}),
            json!({"hosts": [{"label": "a", "endpoints": [1]}]}),
            json!({"hosts": [{"label": "a", "endpoints": "b"}]}),
        ] {
            let error = address_book(&reply, "host-1").unwrap_err();
            assert_eq!(error.kind, ErrorKind::Protocol, "{reply}");
        }
    }
}
