//! Rex's host list as the machine list (design D35).
//!
//! A Rex server keeps a list of other servers by label (`hosts.list`, `hosts.put`, `hosts.remove`). Unlike herdr-core's
//! machine list, it does not connect them: a client opens its own connection to each (Q2). So an entry is an address
//! book entry: a label, the addresses to try in order, and no link state.

use serde_json::{Value, json};

use crate::commands::{MachineAdd, MachineEntry};
use crate::error::{ActionRequired, Error, ErrorKind};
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
    let hosts = match reply.get("hosts") {
        // Rex may write an empty list as `null`.
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(hosts)) => hosts,
        Some(_) => return Err(bad("hosts.list", "`hosts` is not a list")),
    };
    let mut entries = Vec::new();
    for host in hosts {
        let (entry, host_id) = read_entry(host, "hosts.list")?;
        if !own_host_id.is_empty() && host_id == own_host_id {
            continue;
        }
        entries.push(entry);
    }
    Ok(entries)
}

/// The error of an answer that cannot be read.
///
/// * `method` - the call whose answer it is.
/// * `what` - what is wrong with it.
fn bad(method: &str, what: &str) -> Error {
    Error::new(ErrorKind::Protocol, format!("{method}: {what}"))
}

/// Reads one host record, as `hosts.list` and `hosts.put` give it.
///
/// * `host` - the record.
/// * `method` - the call whose answer it is, for the error text.
///
/// Returns the entry and the `host_id` the record carries (empty when not known), which the caller compares with the
/// connection's own server.
///
/// # Errors
/// `Protocol` when the record has no label, or an address that is not text.
fn read_entry(host: &Value, method: &str) -> Result<(MachineEntry, String), Error> {
    let label = host
        .get("label")
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty())
        .ok_or_else(|| bad(method, "an entry has no label"))?;
    // `host_id` is what the entry's server reported when the entry was added; it is empty when that was not known.
    let host_id = host.get("host_id").and_then(Value::as_str).unwrap_or("");
    let endpoints = match host.get("endpoints") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) => list
            .iter()
            .map(|address| {
                address
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| bad(method, "an address is not text"))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(bad(method, "an entry's addresses are not a list")),
    };
    let entry = MachineEntry {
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
    };
    Ok((entry, host_id.to_owned()))
}

/// The longest label Rex accepts, in characters.
const LABEL_MAX: usize = 64;

/// Makes the parameters of `hosts.put` for a request to add a host (design D36).
///
/// The request never carries an `id`: with one, `hosts.put` replaces the host that has it, and adding must never
/// overwrite. Without one the server makes the id and refuses a label that is already used (case ignored).
///
/// * `add` - the request.
///
/// # Errors
/// `Protocol` with `InvalidInput` when a field of herdr-core is given, the name is missing or longer than 64
/// characters, or there is no address. Nothing is sent then.
// TEST:rex_hosts[a_host_is_put_by_name_and_endpoints_and_never_by_id, a_request_with_a_field_of_the_other_backend_is_refused]
pub(crate) fn put_params(add: &MachineAdd) -> Result<Value, Error> {
    let invalid = |text: &str| {
        Error::new(ErrorKind::Protocol, text).with_action(ActionRequired::InvalidInput)
    };
    add.check_texts()?;
    if add.target.is_some() || add.via.is_some() || add.session.is_some() || add.temporary {
        return Err(invalid(
            "an ssh destination, a command, a session and a temporary machine belong to herdr-core; a Rex host takes a name and --endpoint addresses",
        ));
    }
    let name = add
        .name
        .as_deref()
        .ok_or_else(|| invalid("a Rex host needs a name"))?;
    if name.chars().count() > LABEL_MAX {
        return Err(invalid("a Rex host's name has at most 64 characters"));
    }
    if add.endpoints.is_empty() {
        return Err(invalid("a Rex host needs at least one --endpoint address"));
    }
    Ok(json!({ "host": { "label": name, "endpoints": add.endpoints } }))
}

/// Makes the parameters of `hosts.put` that rename a host (design D37).
///
/// `hosts.put` with an `id` replaces the whole host, so every field the list gave (`icon`, `added_from`, `host_id`)
/// is sent back unchanged; only the label differs. `updated_at` is left out because the server sets it.
///
/// * `list` - the answer of `hosts.list`, the raw records.
/// * `id` - the id of the host, as the list shows it.
/// * `new_name` - the new label.
///
/// # Errors
/// `Protocol` with `InvalidInput` when the name is empty or longer than 64 characters; `NotFound` when the list has no
/// host with that id; `Protocol` when the record has no id (a put without one would add a host); `Unsupported` when
/// the configuration file declares the host (the file would undo a rename made here). Nothing is sent then.
// TEST:rex_hosts[a_host_is_renamed_with_every_field_it_had]
pub(crate) fn rename_params(list: &Value, id: &str, new_name: &str) -> Result<Value, Error> {
    let invalid = |text: &str| {
        Error::new(ErrorKind::Protocol, text).with_action(ActionRequired::InvalidInput)
    };
    if new_name.trim().is_empty() {
        return Err(invalid("the host's new name is empty"));
    }
    if new_name.chars().count() > LABEL_MAX {
        return Err(invalid("a Rex host's name has at most 64 characters"));
    }
    let mut host = list
        .get("hosts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|host| host.get("id").and_then(Value::as_str) == Some(id))
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| {
            Error::new(
                ErrorKind::NotFound,
                format!("the server's host list has no host with the id {id:?}"),
            )
        })?;
    if let Some(source) = host
        .get("source")
        .and_then(Value::as_str)
        .filter(|source| !source.is_empty())
    {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!("this host is declared in the configuration file ({source}); rename it there"),
        ));
    }
    host.remove("updated_at");
    host.insert("label".into(), new_name.into());
    Ok(json!({ "host": host }))
}

/// Reads the answer of `hosts.put` into the entry that was stored.
///
/// * `reply` - the answer's payload.
///
/// # Errors
/// `Protocol` when the answer has no host record that can be read.
// TEST:rex_hosts[a_host_is_put_by_name_and_endpoints_and_never_by_id]
pub(crate) fn added(reply: &Value) -> Result<MachineEntry, Error> {
    let host = reply
        .get("host")
        .ok_or_else(|| Error::new(ErrorKind::Protocol, "hosts.put: the answer has no host"))?;
    read_entry(host, "hosts.put").map(|(entry, _)| entry)
}

/// Tells whether the answer of `hosts.remove` says a host was removed.
///
/// * `reply` - the answer's payload.
///
/// `hosts.remove` of an id that is not in the list is not an error for Rex (`removed: false`), so this is what makes
/// "no such host" visible.
// TEST:rex_hosts[a_host_is_put_by_name_and_endpoints_and_never_by_id]
pub(crate) fn was_removed(reply: &Value) -> bool {
    reply.get("removed").and_then(Value::as_bool) == Some(true)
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

    /// The parameters of `hosts.put` hold the label and the addresses and no id, whatever else the request holds that
    /// Rex has no use for; the answer is read back as the stored entry and the removal answer says if it removed.
    // TEST:rex_hosts[a_host_is_put_by_name_and_endpoints_and_never_by_id]
    #[test]
    fn a_host_is_put_by_name_and_endpoints_and_never_by_id() {
        let add = MachineAdd {
            name: Some("lab".into()),
            endpoints: vec!["lab.example.test".into()],
            ..MachineAdd::default()
        };
        let params = put_params(&add).unwrap();
        assert_eq!(
            params,
            json!({"host": {"label": "lab", "endpoints": ["lab.example.test"]}})
        );
        assert!(
            params["host"].get("id").is_none(),
            "an id would replace a host instead of adding one"
        );

        let entry = added(&json!({"host": {"id": "host:1", "label": "lab",
            "endpoints": ["lab.example.test"], "updated_at": "t"}, "hash": "h"}))
        .unwrap();
        assert_eq!(
            (entry.id.as_str(), entry.origin),
            ("host:1", Origin::AddressBook)
        );
        assert_eq!(entry.link, None);
        // An answer with no host, or one that cannot be read, names the call that gave it.
        let error = added(&json!({"hash": "h"})).unwrap_err();
        assert!(error.message.contains("hosts.put"), "{error}");
        let error = added(&json!({"host": {"endpoints": []}})).unwrap_err();
        assert!(error.message.contains("hosts.put"), "{error}");

        assert!(was_removed(&json!({"removed": true, "hash": "h"})));
        assert!(!was_removed(&json!({"removed": false, "hash": "h"})));
        assert!(!was_removed(&json!({})));
    }

    /// A field of herdr-core, a missing or too long name and a missing address are refused with a text that says what
    /// to give instead.
    // TEST:rex_hosts[a_request_with_a_field_of_the_other_backend_is_refused]
    #[test]
    fn a_request_with_a_field_of_the_other_backend_is_refused() {
        let error = put_params(&MachineAdd {
            name: Some("lab".into()),
            target: Some("me@lab".into()),
            endpoints: vec!["x".into()],
            ..MachineAdd::default()
        })
        .unwrap_err();
        assert!(error.message.contains("herdr-core"), "{error}");
        let error = put_params(&MachineAdd {
            name: Some("lab".into()),
            ..MachineAdd::default()
        })
        .unwrap_err();
        assert!(error.message.contains("--endpoint"), "{error}");
        // The length counts characters, not bytes.
        let long = "é".repeat(64);
        assert!(
            put_params(&MachineAdd {
                name: Some(long),
                endpoints: vec!["x".into()],
                ..MachineAdd::default()
            })
            .is_ok()
        );
    }

    /// A rename sends back every field of the host with only the label changed (`hosts.put` with an id replaces the
    /// whole host); a host the file declares, a missing host and a bad name are refused before anything is sent.
    // TEST:rex_hosts[a_host_is_renamed_with_every_field_it_had]
    #[test]
    fn a_host_is_renamed_with_every_field_it_had() {
        let list = json!({"hosts": [
            {"id": "host:a", "label": "studio", "host_id": "host-9", "icon": "desktop",
             "added_from": "dogr", "endpoints": ["studio.example.test"], "updated_at": "2026-01-01T00:00:00Z"},
            {"id": "host:f", "label": "filed", "source": "/home/x/.config/rex/hosts.toml", "endpoints": []},
        ], "hash": "h"});
        let params = rename_params(&list, "host:a", "shelf").unwrap();
        assert_eq!(
            params,
            json!({"host": {"id": "host:a", "label": "shelf", "host_id": "host-9", "icon": "desktop",
                "added_from": "dogr", "endpoints": ["studio.example.test"]}})
        );
        // Only the label differs from what the list said, and the server's own stamp is not sent back.
        assert!(params["host"].get("updated_at").is_none());

        let source = rename_params(&list, "host:f", "shelf").unwrap_err();
        assert_eq!(source.kind, ErrorKind::Unsupported);
        assert!(source.message.contains("configuration file"), "{source}");
        let missing = rename_params(&list, "host:none", "shelf").unwrap_err();
        assert_eq!(missing.kind, ErrorKind::NotFound);
        for name in ["", "   ", &"x".repeat(65)] {
            let error = rename_params(&list, "host:a", name).unwrap_err();
            assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{name:?}");
        }
        // The length counts characters, not bytes.
        assert!(rename_params(&list, "host:a", &"é".repeat(64)).is_ok());
    }
}
