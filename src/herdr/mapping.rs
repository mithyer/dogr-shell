//! Turns what herdr-core says about machines, terminals and layout documents into the unified [`Machine`] list.
//!
//! DOGR: derived from `world.rs` of the desktop's `dogr-hc` crate, which is itself derived from herdr-app (Apache-2.0);
//! see NOTICE. Pure code with no connection: the terminal records (`events.subscribe` or `terminal.list`), the
//! machines (`machine.list`) and the layout documents (`doc.get herdr-app`, one per machine) go in; machines come out.
//!
//! The grouping is the one the iOS app gets from Collie (`collie/bridge/mux/herdr-core/layout.ts`), so a space made
//! in herdr-app, in Collie or in Dogr looks the same everywhere:
//!
//! ```text
//! label `herdr.space` -> workspace    label `herdr.tab` -> tab    core terminal (`t7`, `box/t7`) -> pane
//! ```
//!
//! The labels say where a terminal belongs; the document only gives names and the order. A terminal without both
//! labels sits in one implicit workspace. Only live terminals count, and a workspace or tab with no terminal is left
//! out. A terminal that carries the caller's `unplaced` label (a non-empty value) is kept out of every workspace and
//! listed in [`Machine::unplaced`].

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use crate::model::{
    Activity, ActivityState, ConnectionId, Foreground, LinkState, Machine, MachineId, Origin, Pane,
    PaneId, Route, RouteKind, ScopedMachineId, Size, SizeOwner, Tab, TabId, Workspace, WorkspaceId,
};

/// The label that names a terminal's space (herdr-app's own).
pub const SPACE_LABEL: &str = "herdr.space";
/// The label that names a terminal's tab.
pub const TAB_LABEL: &str = "herdr.tab";
/// The label with herdr-app's display name of a terminal's place, `"<space> / <tab>"`.
pub const WHERE_LABEL: &str = "where";
/// The name of the layout document herdr-app writes on every machine.
pub const LAYOUT_DOC: &str = "herdr-app";
/// The id of the workspace that holds the terminals herdr-app does not show (no labels).
pub const IMPLICIT_SPACE_ID: &str = "herdr-core";
/// The id of the one tab of the implicit workspace.
pub const IMPLICIT_TAB_ID: &str = "herdr-core.1";

/// Everything the mapping needs, borrowed from the watcher.
pub(crate) struct MapInput<'a> {
    /// The connection the machines are read from.
    pub(crate) connection: &'a ConnectionId,
    /// The hello reply: its `core` names this machine.
    pub(crate) hello: &'a Value,
    /// The reply of `machine.list`.
    pub(crate) machines: &'a Value,
    /// The live terminal records of this machine and the connected ones.
    pub(crate) terminals: &'a [Value],
    /// The `herdr-app` document of each machine by name; this machine's under the empty name.
    pub(crate) docs: &'a HashMap<String, Value>,
    /// A label key: terminals with a non-empty value of it are listed apart, in no workspace.
    pub(crate) unplaced_label: Option<&'a str>,
}

/// Builds the machines: this one first, then each added machine in the core's order.
///
/// * `input` - what the core said.
///
/// Returns the machines. An entry of `machine.list` without a name is skipped.
// TEST:herdr_mapping[a_terminal_is_sorted_by_its_labels, machines_come_from_the_list]
pub(crate) fn map_machines(input: &MapInput<'_>) -> Vec<Machine> {
    let local_name = text(&input.hello["core"]["name"]);
    let scope =
        |native: &str| ScopedMachineId::new(input.connection.clone(), MachineId::new(native));
    let mut out = vec![build_machine(
        input,
        None,
        MachineHead {
            id: scope(&local_native_id(input.hello)),
            name: local_name,
            host: None,
            origin: Origin::Host,
            route: None,
            link: LinkState::Connected,
            link_detail: None,
            version: Some(text(&input.hello["version"])).filter(|v| !v.is_empty()),
            temporary: false,
        },
    )];
    for entry in input.machines["machines"].as_array().into_iter().flatten() {
        let Some(name) = entry["name"].as_str().filter(|n| !n.is_empty()) else {
            continue;
        };
        let head = proxied_head(input.connection, entry, name);
        out.push(build_machine(input, Some(name), head));
    }
    out
}

/// The fields of an added machine from one entry of `machine.list` (or from the record `machine.add` returns).
///
/// * `connection` - the connection the machine is read from.
/// * `entry` - the entry.
/// * `name` - the entry's name, already checked to be non-empty.
fn proxied_head(connection: &ConnectionId, entry: &Value, name: &str) -> MachineHead {
    MachineHead {
        id: ScopedMachineId::new(
            connection.clone(),
            MachineId::new(entry_native_id(entry, name)),
        ),
        name: name.to_owned(),
        host: Some(text(&entry["host"])).filter(|h| !h.is_empty()),
        origin: Origin::Proxied,
        route: Some(Route {
            kind: if entry["via"].as_bool().unwrap_or(false) {
                RouteKind::Command
            } else {
                RouteKind::Ssh
            },
            target: text(&entry["target"]),
        }),
        // A record without a line state (the answer of `machine.add`, which has just talked to the machine) counts
        // as connected.
        link: link_state(entry["state"].as_str().unwrap_or("connected")),
        link_detail: Some(text(&entry["why"])).filter(|w| !w.is_empty()),
        version: Some(text(&entry["version"])).filter(|v| !v.is_empty()),
        temporary: entry["temporary"].as_bool().unwrap_or(false),
    }
}

/// An added machine from one entry of `machine.list`, with no terminals (the services do not read them).
///
/// * `connection` - the connection the machine is read from.
/// * `entry` - the entry, or the record `machine.add` returns.
///
/// Returns `None` for an entry without a name.
// TEST:herdr_services[adding_a_machine_returns_it]
pub(crate) fn machine_from_entry(connection: &ConnectionId, entry: &Value) -> Option<Machine> {
    let name = entry["name"].as_str().filter(|n| !n.is_empty())?;
    let head = proxied_head(connection, entry, name);
    Some(Machine {
        id: head.id,
        name: head.name,
        host: head.host,
        origin: head.origin,
        route: head.route,
        link: head.link,
        link_detail: head.link_detail,
        version: head.version,
        temporary: head.temporary,
        workspaces: Vec::new(),
        unplaced: Vec::new(),
    })
}

/// The native id of the machine the core runs on: its persistent core id, else a fixed word.
pub(crate) fn local_native_id(hello: &Value) -> String {
    Some(text(&hello["core"]["id"]))
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| "local".to_owned())
}

/// The native id of an added machine: the persistent id when the core gives one (names can be edited and
/// reused), else its name.
///
/// * `entry` - the entry of `machine.list`.
/// * `name` - the entry's name.
pub(crate) fn entry_native_id(entry: &Value, name: &str) -> String {
    entry["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or(name)
        .to_owned()
}

/// The fields of a machine that do not depend on its terminals.
struct MachineHead {
    id: ScopedMachineId,
    name: String,
    host: Option<String>,
    origin: Origin,
    route: Option<Route>,
    link: LinkState,
    link_detail: Option<String>,
    version: Option<String>,
    temporary: bool,
}

/// Reads the link state from the core's word. A word this build does not know is kept.
fn link_state(state: &str) -> LinkState {
    match state {
        "connected" => LinkState::Connected,
        "connecting" => LinkState::Connecting,
        "needs_login" => LinkState::NeedsLogin,
        "unreachable" => LinkState::Unreachable,
        other => LinkState::Other(other.to_owned()),
    }
}

/// One machine with its workspaces and unplaced terminals.
fn build_machine(input: &MapInput<'_>, name: Option<&str>, head: MachineHead) -> Machine {
    let (workspaces, unplaced) = build_workspaces(
        input,
        &head.id,
        input.docs.get(name.unwrap_or_default()),
        name,
    );
    Machine {
        id: head.id,
        name: head.name,
        host: head.host,
        origin: head.origin,
        route: head.route,
        link: head.link,
        link_detail: head.link_detail,
        version: head.version,
        temporary: head.temporary,
        workspaces,
        unplaced,
    }
}

/// The text of a JSON string, or empty.
fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// The last part of a folder path (`~` for home); empty for an empty path.
fn folder_name(path: &str) -> String {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The two names in a `where` label (`"<space> / <tab>"`); the tab may be empty.
fn where_parts(terminal: &Value) -> (String, String) {
    let place = terminal["labels"][WHERE_LABEL].as_str().unwrap_or_default();
    match place.rsplit_once(" / ") {
        Some((space, tab)) => (space.trim().to_owned(), tab.trim().to_owned()),
        None => (place.trim().to_owned(), String::new()),
    }
}

/// Whether a terminal address belongs to `machine` (`None`: this machine, an address without a slash).
fn on_machine(address: &str, machine: Option<&str>) -> bool {
    match (address.split_once('/'), machine) {
        (None, None) => true,
        (Some((prefix, _)), Some(name)) => prefix == name,
        _ => false,
    }
}

/// Whether a terminal record has a non-empty value of the label.
fn has_label(terminal: &Value, key: &str) -> bool {
    terminal["labels"][key]
        .as_str()
        .is_some_and(|v| !v.is_empty())
}

/// A workspace while the terminals are being sorted into it.
struct Draft<'a> {
    id: String,
    name: String,
    folder: String,
    tabs: Vec<TabDraft<'a>>,
}

/// A tab while the terminals are being sorted into it.
struct TabDraft<'a> {
    id: String,
    name: String,
    terminals: Vec<&'a Value>,
}

/// Reads one terminal record as a pane.
///
/// * `machine` - the machine the terminal lives on.
/// * `terminal` - the record.
fn to_pane(machine: &ScopedMachineId, terminal: &Value) -> Pane {
    let address = text(&terminal["address"]);
    let status = &terminal["status"];
    let state = status["state"].as_str().unwrap_or_default();
    let foreground = &terminal["foreground"];
    let non_empty = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let cwd = non_empty(&foreground["cwd"]).or_else(|| non_empty(&terminal["cwd"]));
    let foreground = foreground.is_object().then(|| Foreground {
        name: non_empty(&foreground["name"]),
        argv: foreground["argv"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str().map(str::to_owned))
            .collect(),
        cwd: non_empty(&foreground["cwd"]),
        pid: foreground["pid"]
            .as_u64()
            .and_then(|p| u32::try_from(p).ok()),
    });
    let cols = terminal["cols"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok());
    let rows = terminal["rows"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok());
    Pane {
        id: PaneId::new(machine.clone(), address),
        name: non_empty(&terminal["name"]),
        title: non_empty(&terminal["title"]),
        cwd,
        program: non_empty(&status["app"]),
        foreground,
        activity: Activity {
            state: activity_state(state),
            failed: state == "error",
            // The core's own sort key (`hc ls` orders by it): the last status change, else the start.
            since: terminal["status_ms"]
                .as_u64()
                .or_else(|| terminal["created_ms"].as_u64()),
            // The core's count of ended turns (a terminal record's `turn`, kept up to date by `turn` events).
            turn: terminal["turn"].as_u64(),
        },
        // A missing, zero or absurd number is not a size.
        size: match (cols, rows) {
            (Some(cols), Some(rows)) if cols > 0 && rows > 0 => Some(Size { cols, rows }),
            _ => None,
        },
        // Who set the size is known only for an attachment, not from a terminal record.
        size_owner: SizeOwner::Unknown,
        exited: None,
        labels: terminal["labels"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect::<BTreeMap<_, _>>(),
    }
}

/// Maps the core's state word. `error` counts as blocked with the `failed` flag: the turn stopped and a person
/// should look.
pub(crate) fn activity_state(state: &str) -> ActivityState {
    match state {
        "idle" => ActivityState::Idle,
        "working" => ActivityState::Working,
        "blocked" | "error" => ActivityState::Blocked,
        "done" => ActivityState::Done,
        _ => ActivityState::Unknown,
    }
}

/// Sorts one machine's terminals into workspaces and tabs.
///
/// Only live terminals of that machine become panes. Workspaces and tabs keep the document's order; ids the document
/// does not know follow in the order the terminals are listed. A workspace or tab with no pane is left out, so every
/// count is a count of what is shown. Terminals without the labels fill one implicit workspace, last.
fn build_workspaces(
    input: &MapInput<'_>,
    machine: &ScopedMachineId,
    layout: Option<&Value>,
    name: Option<&str>,
) -> (Vec<Workspace>, Vec<Pane>) {
    let mut unplaced = Vec::new();
    let mut live: Vec<&Value> = Vec::new();
    for terminal in input.terminals {
        if terminal["state"] != "live"
            || !on_machine(terminal["address"].as_str().unwrap_or_default(), name)
        {
            continue;
        }
        if input
            .unplaced_label
            .is_some_and(|key| has_label(terminal, key))
        {
            unplaced.push(to_pane(machine, terminal));
        } else {
            live.push(terminal);
        }
    }
    let mut spaces: Vec<Draft> = Vec::new();
    let mut by_space: HashMap<String, usize> = HashMap::new();
    for space in layout
        .and_then(|l| l["spaces"].as_array())
        .into_iter()
        .flatten()
    {
        let id = space["id"].as_str().unwrap_or_default();
        if id.is_empty() || by_space.contains_key(id) {
            continue;
        }
        let tabs = space["tabs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| {
                Some(TabDraft {
                    id: t["id"].as_str().filter(|s| !s.is_empty())?.to_owned(),
                    name: text(&t["name"]),
                    terminals: Vec::new(),
                })
            })
            .collect();
        by_space.insert(id.to_owned(), spaces.len());
        spaces.push(Draft {
            id: id.to_owned(),
            name: text(&space["name"]),
            folder: text(&space["folder"]),
            tabs,
        });
    }
    let mut implicit: Option<Draft> = None;
    for terminal in live {
        let space_id = terminal["labels"][SPACE_LABEL].as_str().unwrap_or_default();
        let tab_id = terminal["labels"][TAB_LABEL].as_str().unwrap_or_default();
        if space_id.is_empty() || tab_id.is_empty() {
            implicit
                .get_or_insert_with(|| Draft {
                    id: IMPLICIT_SPACE_ID.to_owned(),
                    name: String::new(),
                    folder: String::new(),
                    tabs: vec![TabDraft {
                        id: IMPLICIT_TAB_ID.to_owned(),
                        name: String::new(),
                        terminals: Vec::new(),
                    }],
                })
                .tabs[0]
                .terminals
                .push(terminal);
            continue;
        }
        let at = *by_space.entry(space_id.to_owned()).or_insert_with(|| {
            spaces.push(Draft {
                id: space_id.to_owned(),
                name: String::new(),
                folder: String::new(),
                tabs: Vec::new(),
            });
            spaces.len() - 1
        });
        let space = &mut spaces[at];
        let tab_at = space
            .tabs
            .iter()
            .position(|t| t.id == tab_id)
            .unwrap_or_else(|| {
                space.tabs.push(TabDraft {
                    id: tab_id.to_owned(),
                    name: String::new(),
                    terminals: Vec::new(),
                });
                space.tabs.len() - 1
            });
        space.tabs[tab_at].terminals.push(terminal);
    }
    spaces.extend(implicit);
    let workspaces = spaces
        .into_iter()
        .filter_map(|draft| finish_workspace(machine, draft))
        .collect();
    (workspaces, unplaced)
}

/// A finished workspace from its draft, or `None` when no tab holds a terminal.
fn finish_workspace(machine: &ScopedMachineId, draft: Draft) -> Option<Workspace> {
    let shown: Vec<&TabDraft> = draft
        .tabs
        .iter()
        .filter(|t| !t.terminals.is_empty())
        .collect();
    let first = *shown.first()?.terminals.first()?;
    let implicit = draft.id == IMPLICIT_SPACE_ID;
    let label = if implicit {
        IMPLICIT_SPACE_ID.to_owned()
    } else if !draft.name.is_empty() {
        draft.name.clone()
    } else if !where_parts(first).0.is_empty() {
        where_parts(first).0
    } else {
        let cwd = match first["foreground"]["cwd"].as_str() {
            Some(c) if !c.is_empty() => c,
            _ => first["cwd"]
                .as_str()
                .filter(|c| !c.is_empty())
                .unwrap_or(&draft.folder),
        };
        let name = folder_name(cwd);
        if name.is_empty() {
            draft.id.clone()
        } else {
            name
        }
    };
    let workspace = WorkspaceId::new(machine.clone(), draft.id.clone());
    let tabs = shown
        .iter()
        .enumerate()
        .map(|(index, tab)| {
            // A tab is shown by its place among the tabs that hold a pane, the way herdr-app numbers them.
            let place = (index + 1).to_string();
            let named = !tab.name.is_empty();
            let label = if named {
                tab.name.clone()
            } else {
                Some(where_parts(tab.terminals[0]).1)
                    .filter(|w| !w.is_empty())
                    .unwrap_or(place)
            };
            Tab {
                id: TabId::new(workspace.clone(), tab.id.clone()),
                name: named.then(|| tab.name.clone()),
                label,
                panes: tab.terminals.iter().map(|t| to_pane(machine, t)).collect(),
                layout: None,
            }
        })
        .collect();
    Some(Workspace {
        id: workspace,
        name: Some(draft.name.clone()).filter(|n| !n.is_empty()),
        label,
        implicit,
        folder: Some(draft.folder).filter(|f| !f.is_empty()),
        tabs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A live terminal record with the two labels that place it.
    fn placed(address: &str, space: &str, tab: &str) -> Value {
        json!({"address": address, "state": "live",
               "labels": {SPACE_LABEL: space, TAB_LABEL: tab}})
    }

    /// The hello reply of a core with a persistent id.
    fn hello() -> Value {
        json!({"version": "1.2.3", "core": {"id": "core-1", "name": "studio"}})
    }

    /// Maps with no added machines and no documents.
    fn local(terminals: Vec<Value>, docs: &HashMap<String, Value>) -> Vec<Machine> {
        map(&hello(), &json!({"machines": []}), &terminals, docs, None)
    }

    /// Runs the mapping with the connection id `c`.
    fn map(
        hello: &Value,
        machines: &Value,
        terminals: &[Value],
        docs: &HashMap<String, Value>,
        unplaced_label: Option<&str>,
    ) -> Vec<Machine> {
        let connection = ConnectionId::new("c");
        map_machines(&MapInput {
            connection: &connection,
            hello,
            machines,
            terminals,
            docs,
            unplaced_label,
        })
    }

    // TEST:herdr_mapping[a_terminal_is_sorted_by_its_labels]
    #[test]
    fn a_terminal_is_sorted_by_its_labels() {
        let terminals = vec![
            placed("t1", "s1", "a"),
            placed("t2", "s1", "a"),
            placed("t3", "s1", "b"),
            placed("t4", "s2", "a"),
            json!({"address": "t5", "state": "finished", "labels": {SPACE_LABEL: "s1", TAB_LABEL: "a"}}),
        ];
        let machines = local(terminals, &HashMap::new());
        assert_eq!(machines.len(), 1);
        let m = &machines[0];
        assert_eq!(m.id.machine.as_str(), "core-1");
        assert_eq!(m.origin, Origin::Host);
        assert_eq!(m.version.as_deref(), Some("1.2.3"));
        let spaces: Vec<_> = m
            .workspaces
            .iter()
            .map(|w| w.id.0.native.as_str())
            .collect();
        assert_eq!(
            spaces,
            ["s1", "s2"],
            "ids the document does not know follow in listing order"
        );
        let s1 = &m.workspaces[0];
        assert_eq!(s1.tabs.len(), 2);
        assert_eq!(
            s1.tabs[0].panes.len(),
            2,
            "a finished terminal is not a pane"
        );
        assert_eq!(s1.tabs[0].id.native, "a");
        assert_eq!(
            s1.tabs[0].label, "1",
            "an unnamed tab is shown by its place"
        );
        assert_eq!(s1.tabs[1].label, "2");
        assert!(!s1.implicit && s1.name.is_none());
    }

    // TEST:herdr_mapping[the_document_gives_names_and_order]
    #[test]
    fn the_document_gives_names_and_order() {
        let mut docs = HashMap::new();
        docs.insert(
            String::new(),
            json!({"spaces": [
                {"id": "s2", "name": "Second", "folder": "/w/two", "tabs": [{"id": "b", "name": "Build"}, {"id": "a"}]},
                {"id": "s1", "name": "First", "tabs": [{"id": "a"}]},
                {"id": "s9", "name": "Empty", "tabs": [{"id": "a"}]},
                {"id": "s1", "name": "Duplicate"},
                {"id": ""}
            ]}),
        );
        let terminals = vec![
            placed("t1", "s1", "a"),
            placed("t2", "s2", "a"),
            placed("t3", "s2", "b"),
        ];
        let machines = local(terminals, &docs);
        let spaces = &machines[0].workspaces;
        assert_eq!(
            spaces.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
            ["Second", "First"],
            "the document's order, and a space with no terminal is left out"
        );
        assert_eq!(spaces[0].name.as_deref(), Some("Second"));
        assert_eq!(spaces[0].folder.as_deref(), Some("/w/two"));
        // The tabs follow the document's order too, and a named tab keeps its name.
        assert_eq!(spaces[0].tabs[0].id.native, "b");
        assert_eq!(spaces[0].tabs[0].name.as_deref(), Some("Build"));
        assert_eq!(spaces[0].tabs[0].label, "Build");
        assert_eq!(spaces[0].tabs[1].label, "2");
        assert!(spaces[0].tabs[1].name.is_none());
    }

    // TEST:herdr_mapping[terminals_without_labels_share_one_implicit_workspace]
    #[test]
    fn terminals_without_labels_share_one_implicit_workspace() {
        let terminals = vec![
            json!({"address": "t1", "state": "live"}),
            placed("t2", "s1", "a"),
            json!({"address": "t3", "state": "live", "labels": {SPACE_LABEL: "s1"}}),
        ];
        let machines = local(terminals, &HashMap::new());
        let spaces = &machines[0].workspaces;
        assert_eq!(spaces.len(), 2);
        assert_eq!(spaces[0].id.0.native, "s1");
        let implicit = &spaces[1];
        assert!(implicit.implicit);
        assert_eq!(implicit.id.0.native, IMPLICIT_SPACE_ID);
        assert_eq!(implicit.label, IMPLICIT_SPACE_ID);
        assert_eq!(implicit.tabs.len(), 1);
        assert_eq!(implicit.tabs[0].id.native, IMPLICIT_TAB_ID);
        assert_eq!(
            implicit.tabs[0].panes.len(),
            2,
            "a terminal with only one of the two labels is not placed"
        );
    }

    // TEST:herdr_mapping[a_space_is_named_by_the_where_label_or_its_folder]
    #[test]
    fn a_space_is_named_by_the_where_label_or_its_folder() {
        let mut with_where = placed("t1", "s1", "a");
        with_where["labels"][WHERE_LABEL] = json!("Work / Tests");
        let mut with_cwd = placed("t2", "s2", "a");
        with_cwd["cwd"] = json!("/home/me/project/");
        let mut with_foreground = placed("t3", "s3", "a");
        with_foreground["cwd"] = json!("/home/me/shell");
        with_foreground["foreground"] = json!({"name": "vim", "cwd": "/home/me/editor"});
        let bare = placed("t4", "s4", "a");
        let machines = local(
            vec![with_where, with_cwd, with_foreground, bare],
            &HashMap::new(),
        );
        let spaces = &machines[0].workspaces;
        assert_eq!(spaces[0].label, "Work");
        assert_eq!(
            spaces[0].tabs[0].label, "Tests",
            "the tab part of the where label"
        );
        assert_eq!(
            spaces[1].label, "project",
            "the folder name, without a trailing slash"
        );
        assert_eq!(
            spaces[2].label, "editor",
            "the program's folder wins over the terminal's"
        );
        assert_eq!(spaces[3].label, "s4", "nothing else to go by: the id");
    }

    // TEST:herdr_mapping[a_pane_reads_the_terminal_record]
    #[test]
    fn a_pane_reads_the_terminal_record() {
        let mut t = placed("t1", "s1", "a");
        t["name"] = json!("main");
        t["title"] = json!("Fixing the build");
        t["cwd"] = json!("/work");
        t["cols"] = json!(120);
        t["rows"] = json!(40);
        t["created_ms"] = json!(100);
        t["status_ms"] = json!(900);
        t["turn"] = json!(3);
        t["status"] = json!({"state": "working", "app": "pi"});
        t["foreground"] =
            json!({"name": "node", "argv": ["node", "x.js"], "cwd": "/work/x", "pid": 77});
        let machines = local(vec![t], &HashMap::new());
        let pane = &machines[0].workspaces[0].tabs[0].panes[0];
        assert_eq!(pane.id.0.native, "t1");
        assert_eq!(pane.name.as_deref(), Some("main"));
        assert_eq!(pane.title.as_deref(), Some("Fixing the build"));
        assert_eq!(
            pane.cwd.as_deref(),
            Some("/work/x"),
            "the program's folder wins"
        );
        assert_eq!(pane.program.as_deref(), Some("pi"));
        assert_eq!(pane.activity.state, ActivityState::Working);
        assert!(!pane.activity.failed);
        assert_eq!(
            pane.activity.since,
            Some(900),
            "the last status change, not the start"
        );
        assert_eq!(
            pane.activity.turn,
            Some(3),
            "the core's count of ended turns"
        );
        assert_eq!(
            pane.size,
            Some(Size {
                cols: 120,
                rows: 40
            })
        );
        assert_eq!(pane.size_owner, SizeOwner::Unknown);
        let fg = pane.foreground.as_ref().unwrap();
        assert_eq!(fg.name.as_deref(), Some("node"));
        assert_eq!(fg.argv, ["node", "x.js"]);
        assert_eq!(fg.pid, Some(77));
    }

    // TEST:herdr_mapping[an_error_is_blocked_and_failed]
    #[test]
    fn an_error_is_blocked_and_failed() {
        let mut t = placed("t1", "s1", "a");
        t["status"] = json!({"state": "error"});
        t["created_ms"] = json!(100);
        t["cols"] = json!(0);
        t["rows"] = json!(24);
        let machines = local(vec![t], &HashMap::new());
        let pane = &machines[0].workspaces[0].tabs[0].panes[0];
        assert_eq!(pane.activity.state, ActivityState::Blocked);
        assert!(pane.activity.failed);
        assert_eq!(pane.activity.since, Some(100), "no status time: the start");
        assert_eq!(pane.size, None, "a zero width is not a size");
        assert!(pane.foreground.is_none());
        for (word, expected) in [
            ("idle", ActivityState::Idle),
            ("blocked", ActivityState::Blocked),
            ("done", ActivityState::Done),
            ("never-seen", ActivityState::Unknown),
        ] {
            assert_eq!(activity_state(word), expected, "{word}");
        }
    }

    // TEST:herdr_mapping[machines_come_from_the_list]
    #[test]
    fn machines_come_from_the_list() {
        let list = json!({"machines": [
            {"id": "m-9", "name": "box", "host": "box.example", "target": "me@box", "state": "connected", "version": "1.0.0"},
            {"name": "gate", "target": "jump", "via": true, "state": "needs_login", "why": "password needed", "temporary": true},
            {"name": "gone", "state": "unreachable"},
            {"name": "odd", "state": "sleeping"},
            {"name": "", "state": "connected"},
            {"state": "connected"}
        ]});
        let terminals = vec![
            placed("t1", "s1", "a"),
            placed("box/t7", "s1", "a"),
            placed("gate/t8", "s1", "a"),
            json!({"address": "box/t9", "state": "finished", "labels": {SPACE_LABEL: "s1", TAB_LABEL: "a"}}),
        ];
        let machines = map(&hello(), &list, &terminals, &HashMap::new(), None);
        let names: Vec<_> = machines.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            ["studio", "box", "gate", "gone", "odd"],
            "nameless entries are skipped"
        );
        let [local, box_, gate, gone, odd] = &machines[..] else {
            panic!("five machines");
        };
        assert_eq!(
            box_.id.machine.as_str(),
            "m-9",
            "the persistent id, not the name"
        );
        assert_eq!(gate.id.machine.as_str(), "gate", "no id: the name");
        assert_eq!(box_.origin, Origin::Proxied);
        assert_eq!(box_.host.as_deref(), Some("box.example"));
        assert_eq!(box_.route.as_ref().unwrap().kind, RouteKind::Ssh);
        assert_eq!(box_.route.as_ref().unwrap().target, "me@box");
        assert_eq!(gate.route.as_ref().unwrap().kind, RouteKind::Command);
        assert_eq!(box_.link, LinkState::Connected);
        assert_eq!(gate.link, LinkState::NeedsLogin);
        assert_eq!(gate.link_detail.as_deref(), Some("password needed"));
        assert!(gate.temporary && !box_.temporary);
        assert_eq!(gone.link, LinkState::Unreachable);
        assert_eq!(odd.link, LinkState::Other("sleeping".to_owned()));
        // Each machine gets only its own terminals; the address prefix names the machine.
        assert_eq!(local.workspaces[0].tabs[0].panes.len(), 1);
        assert_eq!(
            box_.workspaces[0].tabs[0].panes.len(),
            1,
            "a finished one does not count"
        );
        assert_eq!(box_.workspaces[0].tabs[0].panes[0].id.0.native, "box/t7");
        assert_eq!(gate.workspaces[0].tabs[0].panes[0].id.0.native, "gate/t8");
        assert!(gone.workspaces.is_empty());
    }

    // TEST:herdr_mapping[the_local_machine_has_a_fixed_id_without_a_core_id]
    #[test]
    fn the_local_machine_has_a_fixed_id_without_a_core_id() {
        let hello = json!({"core": {"name": "old"}});
        assert_eq!(local_native_id(&hello), "local");
        assert_eq!(
            local_native_id(&json!({"core": {"id": "", "name": "x"}})),
            "local"
        );
        let machines = map(&hello, &json!({}), &[], &HashMap::new(), None);
        assert_eq!(machines.len(), 1);
        assert_eq!(machines[0].id.machine.as_str(), "local");
        assert_eq!(machines[0].version, None);
        assert!(machines[0].workspaces.is_empty());
    }

    // TEST:herdr_mapping[an_added_machine_reads_its_own_document]
    #[test]
    fn an_added_machine_reads_its_own_document() {
        let mut docs = HashMap::new();
        docs.insert(
            "box".to_owned(),
            json!({"spaces": [{"id": "s1", "name": "Remote work", "tabs": [{"id": "a", "name": "Shell"}]}]}),
        );
        let list = json!({"machines": [{"name": "box", "state": "connected"}]});
        let terminals = vec![placed("t1", "s1", "a"), placed("box/t1", "s1", "a")];
        let machines = map(&hello(), &list, &terminals, &docs, None);
        assert_eq!(
            machines[0].workspaces[0].label, "s1",
            "this machine does not read box's document"
        );
        assert_eq!(machines[1].workspaces[0].label, "Remote work");
        assert_eq!(machines[1].workspaces[0].tabs[0].label, "Shell");
    }

    // TEST:herdr_mapping[unplaced_terminals_are_listed_apart]
    #[test]
    fn unplaced_terminals_are_listed_apart() {
        let mut helper = placed("t1", "s1", "a");
        helper["labels"]["dogr.hidden"] = json!("1");
        let mut empty_value = placed("t2", "s1", "a");
        empty_value["labels"]["dogr.hidden"] = json!("");
        let shown = placed("t3", "s1", "a");
        let machines = map(
            &hello(),
            &json!({"machines": []}),
            &[helper, empty_value, shown],
            &HashMap::new(),
            Some("dogr.hidden"),
        );
        let m = &machines[0];
        assert_eq!(m.unplaced.len(), 1);
        assert_eq!(m.unplaced[0].id.0.native, "t1");
        assert_eq!(
            m.unplaced[0].labels.get("dogr.hidden").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            m.workspaces[0].tabs[0].panes.len(),
            2,
            "an empty value does not count"
        );
        // Without the option every live terminal is placed.
        let mut helper = placed("t1", "s1", "a");
        helper["labels"]["dogr.hidden"] = json!("1");
        let machines = map(&hello(), &json!({}), &[helper], &HashMap::new(), None);
        assert!(machines[0].unplaced.is_empty());
    }

    // TEST:herdr_mapping[the_result_is_valid_and_stable]
    #[test]
    fn the_result_is_valid_and_stable() {
        let list = json!({"machines": [{"name": "box", "state": "connected"}]});
        let terminals = vec![
            placed("t1", "s1", "a"),
            placed("box/t1", "s1", "a"),
            json!({"address": "t2", "state": "live"}),
        ];
        let first = map(&hello(), &list, &terminals, &HashMap::new(), None);
        let second = map(&hello(), &list, &terminals, &HashMap::new(), None);
        assert_eq!(first, second, "the same input maps to the same machines");
        let info = crate::model::BackendInfo {
            kind: crate::model::BackendKind::Herdr,
            version: "1.2.3".to_owned(),
            generation: Some(1),
            revision: None,
            capabilities: Vec::new(),
        };
        let world = crate::model::World::new(1, 1, info, first.clone());
        assert!(
            world.validate().is_ok(),
            "the mapped world follows the model's rules"
        );
        // The same native id on two machines stays two panes: ids carry their machine.
        assert_ne!(
            first[0].workspaces[0].tabs[0].panes[0].id,
            first[1].workspaces[0].tabs[0].panes[0].id
        );
    }
}
