//! Turns what a Rex server answered into the unified world (design section 5.3).
//!
//! DOGR: written from Rex's own documentation (`llms.txt`: `session.view`, `session.list_blocks` and the terminal
//! block's methods) and checked against a real Rex 1.0.1 on an isolated server. The functions are pure: the watch
//! (`watch.rs`) reads the server and hands the answers here, so everything below is tested with plain JSON.
//!
//! The mapping, in short:
//!
//! | Rex | Unified model |
//! |---|---|
//! | the server (its `host_id`) | one [`Machine`], origin `Host`, always `Connected` |
//! | a session | a [`Workspace`] (`name` = the session's label) |
//! | a window | a [`Tab`] (`name` = the window's label) with a [`Layout`] |
//! | a terminal block | a [`Pane`] (`id` = the block id, `name` = the block's label) |
//! | a block that is in no window | a pane in [`Machine::unplaced`] |
//! | a block of another creator (such as the onboarding walkthrough) | left out for now |
//!
//! Rex gives every session, window and block a generated label (`polished-bluff`, `Window 71c4f0a5`, `shell`), so a
//! label that a person chose cannot be told from a generated one. The model's `name` therefore carries the label
//! and a client must not treat `name.is_some()` as "a person named it" for Rex.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::model::{
    Activity, ActivityState, Axis, Bounds, ConnectionId, Exit, Foreground, Layer, LayerKind,
    Layout, LayoutNode, LinkState, Machine, MachineId, Origin, Pane, PaneId, ScopedMachineId, Size,
    SizeOwner, Tab, TabId, Workspace, WorkspaceId,
};

/// The creator whose blocks are terminals. Only these become panes; the others (the onboarding walkthrough) have
/// none of the terminal methods.
pub(crate) const TERMINAL_CREATOR: &str = "com.superlogical.terminal";

/// How deep a layout tree may be before the rest is dropped. Rex nests one split per divided block, so a real
/// window is a few levels deep; the bound only keeps a broken answer from exhausting the stack.
const MAX_LAYOUT_DEPTH: usize = 64;

/// What one session's two structure reads returned.
// TEST:rex_mapping[a_session_becomes_a_workspace_with_tabs_and_panes]
#[derive(Debug, Clone)]
pub(crate) struct SessionRead {
    /// The session's id.
    pub id: String,
    /// The label from `session.list`.
    pub label: String,
    /// The answer of `session.view`: windows, layers, layouts and the blocks that sit in them.
    pub view: Value,
    /// The answer of `session.list_blocks`: every block, detached ones too.
    pub blocks: Value,
}

/// What the methods of one terminal block returned. A field is `None` when that read has not succeeded yet.
// TEST:rex_mapping[a_pane_takes_its_facts_from_the_block_methods]
#[derive(Debug, Clone, Default)]
pub(crate) struct BlockPulls {
    /// The answer of `com.superlogical.terminal.title`.
    pub title: Option<Value>,
    /// The answer of `com.superlogical.terminal.pwd`.
    pub pwd: Option<Value>,
    /// The answer of `com.superlogical.terminal.process`.
    pub process: Option<Value>,
    /// The answer of `com.superlogical.terminal.program_status`.
    pub status: Option<Value>,
    /// The answer of `com.superlogical.terminal.size`.
    pub size: Option<Value>,
}

/// Everything the mapping needs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MapInput<'a> {
    /// The connection the world is read from.
    pub connection: &'a ConnectionId,
    /// The server's `host_id`: the id of its one machine.
    pub host_id: &'a str,
    /// The name shown for the machine (Rex does not report a host name).
    pub machine_name: &'a str,
    /// The server's version, shown as the machine's version when it is not empty.
    pub version: &'a str,
    /// This connection's client id, to tell "this attachment owns the size" from "another client does".
    pub client_id: Option<&'a str>,
    /// The sessions, in the order `session.list` gave.
    pub sessions: &'a [SessionRead],
    /// The block methods' answers by block id.
    pub pulls: &'a HashMap<String, BlockPulls>,
}

/// The result of one mapping.
#[derive(Debug, Clone)]
pub(crate) struct Mapped {
    /// The machines of the world: always exactly one for Rex.
    pub machines: Vec<Machine>,
    /// The session each terminal block belongs to, by block id. Rex needs the session to attach to a block.
    pub session_of: HashMap<String, String>,
}

/// Maps the server's answers to the machine of the world.
///
/// * `input` - the answers and the identity of the connection.
///
/// Returns the one machine and the block-to-session table.
// TEST:rex_mapping[a_session_becomes_a_workspace_with_tabs_and_panes, a_detached_block_is_unplaced, a_block_of_another_creator_is_left_out]
pub(crate) fn map_world(input: &MapInput) -> Mapped {
    let machine_id = ScopedMachineId::new(input.connection.clone(), MachineId::new(input.host_id));
    let mut session_of = HashMap::new();
    let mut workspaces = Vec::new();
    let mut unplaced = Vec::new();
    for session in input.sessions {
        let (workspace, detached) = map_session(input, &machine_id, session, &mut session_of);
        workspaces.push(workspace);
        unplaced.extend(detached);
    }
    let machine = Machine {
        id: machine_id,
        name: input.machine_name.to_owned(),
        host: None,
        origin: Origin::Host,
        route: None,
        link: LinkState::Connected,
        link_detail: None,
        version: Some(input.version.to_owned()).filter(|v| !v.is_empty()),
        temporary: false,
        workspaces,
        unplaced,
    };
    Mapped {
        machines: vec![machine],
        session_of,
    }
}

/// The ids of a session's terminal blocks: those in a window first (in the view's order), then the detached ones.
///
/// The watch asks each of them for its title, folder, process, status and size.
///
/// * `session` - what was read of the session.
// TEST:rex_mapping[the_terminal_blocks_of_a_session_are_listed_once]
pub(crate) fn terminal_blocks(session: &SessionRead) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let in_windows = array(&session.view["windows"])
        .iter()
        .flat_map(|w| array(&w["layers"]))
        .flat_map(|l| array(&l["blocks"]));
    for entry in in_windows.chain(array(&session.blocks["blocks"])) {
        if let Some(id) = entry["block_id"].as_str().filter(|_| is_terminal(entry))
            && seen.insert(id.to_owned())
        {
            out.push(id.to_owned());
        }
    }
    out
}

/// One session's workspace and its detached terminals.
///
/// * `input` - the answers and the identity of the connection.
/// * `machine` - the machine the session lives on.
/// * `session` - what was read of the session.
/// * `session_of` - collects the session of every terminal block that is mapped.
fn map_session(
    input: &MapInput,
    machine: &ScopedMachineId,
    session: &SessionRead,
    session_of: &mut HashMap<String, String>,
) -> (Workspace, Vec<Pane>) {
    let workspace_id = WorkspaceId::new(machine.clone(), session.id.clone());
    // The list is the better source for the owner: it covers every block and moves with `block_owner_changed`.
    let listed: HashMap<&str, &Value> = array(&session.blocks["blocks"])
        .iter()
        .filter_map(|b| Some((b["block_id"].as_str()?, b)))
        .collect();
    let mut seen: HashSet<String> = HashSet::new();
    let tabs = array(&session.view["windows"])
        .iter()
        .filter_map(|window| {
            let window_id = window["window_id"].as_str()?;
            Some(map_window(
                input,
                machine,
                &workspace_id,
                window,
                window_id,
                &listed,
                &mut seen,
            ))
        })
        .collect::<Vec<Tab>>();
    // A terminal that the view does not show is detached (or the two reads raced): it exists but sits in no tab.
    let mut unplaced = Vec::new();
    for (block_id, entry) in array(&session.blocks["blocks"])
        .iter()
        .filter_map(|b| Some((b["block_id"].as_str()?, b)))
    {
        if seen.contains(block_id) || !is_terminal(entry) {
            continue;
        }
        unplaced.push(to_pane(input, machine, block_id, entry, &listed));
    }
    for tab in &tabs {
        for pane in &tab.panes {
            session_of.insert(pane.id.0.native.clone(), session.id.clone());
        }
    }
    for pane in &unplaced {
        session_of.insert(pane.id.0.native.clone(), session.id.clone());
    }
    let name = Some(session.label.clone()).filter(|l| !l.is_empty());
    let label = name.clone().unwrap_or_else(|| session.id.clone());
    (
        Workspace {
            id: workspace_id,
            name,
            label,
            implicit: false,
            folder: None,
            tabs,
        },
        unplaced,
    )
}

/// One window's tab.
///
/// * `input` - the answers and the identity of the connection.
/// * `machine` - the machine the window lives on.
/// * `workspace` - the session's workspace.
/// * `window` - the window's entry of `session.view`.
/// * `window_id` - the window's id.
/// * `listed` - the entries of `session.list_blocks` by block id.
/// * `seen` - collects the id of every terminal block placed in a tab.
fn map_window(
    input: &MapInput,
    machine: &ScopedMachineId,
    workspace: &WorkspaceId,
    window: &Value,
    window_id: &str,
    listed: &HashMap<&str, &Value>,
    seen: &mut HashSet<String>,
) -> Tab {
    let tab_id = TabId::new(workspace.clone(), window_id);
    let tiled_zoomed = window["tiled_zoomed_block_id"].as_str();
    let zoomed = window["zoomed_block_id"].as_str();
    let mut panes = Vec::new();
    let mut layers = Vec::new();
    for layer in array(&window["layers"]) {
        let entries: Vec<&Value> = array(&layer["blocks"])
            .iter()
            .filter(|b| is_terminal(b) && b["block_id"].as_str().is_some())
            .collect();
        let ids: HashSet<&str> = entries
            .iter()
            .filter_map(|b| b["block_id"].as_str())
            .collect();
        for entry in &entries {
            let id = entry["block_id"].as_str().unwrap_or_default();
            // A block shows once even if the server lists it twice.
            if seen.insert(id.to_owned()) {
                panes.push(to_pane(input, machine, id, entry, listed));
            }
        }
        let tiled = layer["kind"].as_str() == Some("tiled");
        // A layer's zoomed block: the tiled layer follows `tiled_zoomed_block_id`; a floating layer holds the
        // window's `zoomed_block_id` when that is neither the tiled one nor outside this layer.
        let zoom = if tiled {
            tiled_zoomed
        } else {
            zoomed.filter(|z| Some(*z) != tiled_zoomed)
        };
        layers.push(Layer {
            kind: if tiled {
                LayerKind::Tiled
            } else {
                LayerKind::Floating
            },
            minimized: layer["state"].as_str() == Some("minimized"),
            zoomed: zoom
                .filter(|z| ids.contains(z))
                .map(|z| PaneId::new(machine.clone(), z)),
            bounds: if tiled {
                None
            } else {
                bounds(&layer["bounds"])
            },
            tree: node(machine, &layer["layout"], &ids, 0),
        });
    }
    let name = Some(text(&window["label"])).filter(|l| !l.is_empty());
    let label = name.clone().unwrap_or_else(|| window_id.to_owned());
    Tab {
        id: tab_id,
        name,
        label,
        panes,
        layout: Some(Layout { layers }),
    }
}

/// Whether a block entry is a terminal.
fn is_terminal(entry: &Value) -> bool {
    entry["creator_name"].as_str() == Some(TERMINAL_CREATOR)
}

/// A layout node as a [`LayoutNode`], keeping only the terminals the tab holds.
///
/// A split with only one surviving side becomes that side, so every pane the tree names is a pane of the tab.
///
/// * `machine` - the machine the layout lives on.
/// * `value` - the node of `session.view`.
/// * `ids` - the terminals of the layer.
/// * `depth` - how deep this node is.
///
/// Returns `None` when no terminal is left under the node.
// TEST:rex_mapping[a_split_tree_keeps_its_shape, a_block_of_another_creator_is_left_out, a_very_deep_tree_is_cut]
fn node(
    machine: &ScopedMachineId,
    value: &Value,
    ids: &HashSet<&str>,
    depth: usize,
) -> Option<LayoutNode> {
    if depth > MAX_LAYOUT_DEPTH || !value.is_object() {
        return None;
    }
    if let Some(block) = value["block_id"].as_str() {
        return ids.contains(block).then(|| LayoutNode::Pane {
            pane: PaneId::new(machine.clone(), block),
        });
    }
    let split = &value["split"];
    if !split.is_object() {
        return None;
    }
    let first = node(machine, &split["before"], ids, depth + 1);
    let second = node(machine, &split["after"], ids, depth + 1);
    match (first, second) {
        (Some(first), Some(second)) => Some(LayoutNode::Split {
            // A direction this library does not know is drawn as `horizontal`, as Rex's own documentation says.
            axis: if split["direction"].as_str() == Some("vertical") {
                Axis::Vertical
            } else {
                Axis::Horizontal
            },
            first_permille: permille(&split["ratio"]),
            first: Box::new(first),
            second: Box::new(second),
        }),
        (Some(only), None) | (None, Some(only)) => Some(only),
        (None, None) => None,
    }
}

/// A fraction as thousandths, rounded and kept between 0 and 1000.
fn permille(value: &Value) -> u16 {
    let fraction = value.as_f64().filter(|f| f.is_finite()).unwrap_or(0.5);
    // The clamp keeps the cast inside `u16`.
    (fraction * 1000.0).round().clamp(0.0, 1000.0) as u16
}

/// A floating layer's `[x, y, w, h]` fractions as [`Bounds`] in thousandths.
fn bounds(value: &Value) -> Option<Bounds> {
    let parts = value.as_array()?;
    if parts.len() != 4 {
        return None;
    }
    Some(Bounds {
        x: permille(&parts[0]),
        y: permille(&parts[1]),
        width: permille(&parts[2]),
        height: permille(&parts[3]),
    })
}

/// One terminal block as a pane.
///
/// * `input` - the answers and the identity of the connection.
/// * `machine` - the machine the pane lives on.
/// * `block_id` - the block's id.
/// * `entry` - the block's entry of the view or the list (it carries the label).
/// * `listed` - the entries of `session.list_blocks`, whose `owner` wins over the view's.
// TEST:rex_mapping[a_pane_takes_its_facts_from_the_block_methods, the_size_owner_follows_the_owner_field]
fn to_pane(
    input: &MapInput,
    machine: &ScopedMachineId,
    block_id: &str,
    entry: &Value,
    listed: &HashMap<&str, &Value>,
) -> Pane {
    let empty = BlockPulls::default();
    let pulls = input.pulls.get(block_id).unwrap_or(&empty);
    let process = pulls.process.as_ref();
    let foreground = process.map(|p| &p["foreground"]).filter(|f| f.is_object());
    // Rex says to read the folder from the processes ("call process instead" of pwd): the foreground process's
    // folder first, then the folder the program reported, then the folder the terminal started in.
    let cwd = foreground
        .map(|f| text(&f["cwd"]))
        .filter(|c| !c.is_empty())
        .or_else(|| {
            pulls
                .pwd
                .as_ref()
                .map(|p| folder_of(&text(&p["pwd"])))
                .filter(|c| !c.is_empty())
        })
        .or_else(|| {
            process
                .map(|p| text(&p["child"]["cwd"]))
                .filter(|c| !c.is_empty())
        });
    let (activity, program) = activity(pulls.status.as_ref());
    let owner_entry = listed.get(block_id).copied().unwrap_or(entry);
    Pane {
        id: PaneId::new(machine.clone(), block_id),
        name: Some(text(&entry["label"])).filter(|l| !l.is_empty()),
        title: pulls
            .title
            .as_ref()
            .map(|t| text(&t["title"]))
            .filter(|t| !t.is_empty()),
        cwd,
        program,
        foreground: foreground.map(to_foreground),
        activity,
        size: pulls.size.as_ref().and_then(size),
        size_owner: size_owner(owner_entry, input.client_id),
        exited: process.and_then(|p| exit(&p["last_exit"])),
        labels: Default::default(),
    }
}

/// The foreground process of a pane.
///
/// Rex never returns more than the first argument and, for an interpreter, the script it runs: the other arguments
/// can hold secrets.
fn to_foreground(process: &Value) -> Foreground {
    let argv = ["argv0", "script"]
        .iter()
        .map(|key| text(&process[*key]))
        .filter(|a| !a.is_empty())
        .collect();
    Foreground {
        name: Some(text(&process["name"])).filter(|n| !n.is_empty()),
        argv,
        cwd: Some(text(&process["cwd"])).filter(|c| !c.is_empty()),
        pid: process["pid"].as_u64().and_then(|p| u32::try_from(p).ok()),
    }
}

/// How urgent a program status record is: the one that needs a person ranks first.
fn rank(state: &str) -> u8 {
    match state {
        "blocked" | "error" => 3,
        "working" => 2,
        "done" => 1,
        _ => 0,
    }
}

/// The activity and the program name from the records of `program_status`.
///
/// The most urgent record counts (blocked or failed over working over done over idle) and the first of equals wins;
/// the root record comes first. Rex reports no state for a terminal whose programs never reported one, which is
/// `Unknown` here and not `Idle`: nobody said it was idle.
///
/// * `status` - the answer of `program_status`, or `None` when it was not read.
///
/// Returns the activity and the name of the program (`effective_app` of the chosen record, else the first name any
/// record has).
// TEST:rex_mapping[the_most_urgent_status_record_decides, no_status_record_is_unknown]
pub(crate) fn activity(status: Option<&Value>) -> (Activity, Option<String>) {
    let records = status.map(|s| array(&s["records"])).unwrap_or(&[]);
    let mut chosen: Option<&Value> = None;
    for record in records {
        let better = match chosen {
            None => true,
            Some(current) => {
                rank(record["state"].as_str().unwrap_or_default())
                    > rank(current["state"].as_str().unwrap_or_default())
            }
        };
        if better {
            chosen = Some(record);
        }
    }
    let name_of = |record: &Value| {
        Some(text(&record["effective_app"]))
            .filter(|n| !n.is_empty())
            .or_else(|| Some(text(&record["app"])).filter(|n| !n.is_empty()))
    };
    let program = chosen
        .and_then(name_of)
        .or_else(|| records.iter().find_map(name_of));
    let Some(chosen) = chosen else {
        return (
            Activity {
                state: ActivityState::Unknown,
                failed: false,
                since: None,
                // Rex does not count turns.
                turn: None,
            },
            program,
        );
    };
    let word = chosen["state"].as_str().unwrap_or_default();
    let state = match word {
        "working" => ActivityState::Working,
        "blocked" | "error" => ActivityState::Blocked,
        "done" => ActivityState::Done,
        // Rex says to treat a state it does not know as idle.
        _ => ActivityState::Idle,
    };
    (
        Activity {
            state,
            failed: word == "error",
            since: chosen["updated_at"].as_str().and_then(parse_time_ms),
            // Rex does not count turns.
            turn: None,
        },
        program,
    )
}

/// A terminal's grid from the answer of `size`; `None` when it has no columns or no rows.
fn size(answer: &Value) -> Option<Size> {
    let cols = u16::try_from(answer["columns"].as_u64()?).ok()?;
    let rows = u16::try_from(answer["rows"].as_u64()?).ok()?;
    (cols > 0 && rows > 0).then_some(Size { cols, rows })
}

/// Who controls the terminal's size, from the block's `owner` field.
///
/// A block with no owner is `Nobody`. An owner equal to this connection's client id is `Me`; any other is `Other`.
/// When the connection does not know its own id the two cannot be told apart, which is `Unknown`.
///
/// * `entry` - the block's entry of the list or the view.
/// * `client_id` - this connection's client id.
// TEST:rex_mapping[the_size_owner_follows_the_owner_field]
fn size_owner(entry: &Value, client_id: Option<&str>) -> SizeOwner {
    match (entry["owner"].as_str().filter(|o| !o.is_empty()), client_id) {
        (None, _) => SizeOwner::Nobody,
        (Some(owner), Some(me)) if owner == me => SizeOwner::Me,
        (Some(_), Some(_)) => SizeOwner::Other,
        (Some(_), None) => SizeOwner::Unknown,
    }
}

/// How the program ended, from `last_exit` of `process`.
///
/// Rex gives -1 when the program has no exit code (a signal ended it) and does not say which signal.
///
/// * `last_exit` - the `last_exit` object, or null while the program runs.
// TEST:rex_mapping[a_pane_takes_its_facts_from_the_block_methods]
fn exit(last_exit: &Value) -> Option<Exit> {
    if !last_exit.is_object() {
        return None;
    }
    let code = last_exit["exit_code"]
        .as_i64()
        .and_then(|c| i32::try_from(c).ok())
        .filter(|c| *c >= 0);
    Some(Exit {
        exit_code: code,
        signal: None,
    })
}

/// A folder from what `pwd` reports: a `file://` URL (OSC 7) or a plain path.
///
/// The host part of a URL is dropped and percent-escapes are decoded.
///
/// * `reported` - the reported text.
///
/// Returns the folder, or an empty text when nothing was reported.
// TEST:rex_mapping[a_reported_folder_is_a_path]
pub(crate) fn folder_of(reported: &str) -> String {
    let Some(rest) = reported.strip_prefix("file://") else {
        return reported.to_owned();
    };
    // `file://host/path`: the path starts at the first slash after the host (the host may be empty).
    let path = rest.find('/').map_or("", |at| &rest[at..]);
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        // Both digits must exist, so `%4` at the very end stays as it is.
        if bytes[at] == b'%'
            && at + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[at + 1]), hex(bytes[at + 2]))
        {
            // Two hex digits always fit one byte.
            out.push((high * 16 + low) as u8);
            at += 3;
            continue;
        }
        out.push(bytes[at]);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// An RFC 3339 time as milliseconds since the Unix epoch.
///
/// Reads `YYYY-MM-DDTHH:MM:SS`, an optional fraction and `Z` or `+HH:MM`/`-HH:MM`. Rex writes exactly this.
///
/// * `text` - the time text.
///
/// Returns `None` for anything else and for a time before 1970.
// TEST:rex_mapping[rfc3339_times_become_milliseconds]
pub(crate) fn parse_time_ms(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    let digits = |from: usize, len: usize| -> Option<i64> {
        let part = bytes.get(from..from + len)?;
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(part).ok()?.parse().ok()
    };
    if bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T' | b't' | b' '))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    let (year, month, day) = (digits(0, 4)?, digits(5, 2)?, digits(8, 2)?);
    let (hour, minute, second) = (digits(11, 2)?, digits(14, 2)?, digits(17, 2)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut at = 19;
    let mut millis = 0i64;
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        let mut scale = 100;
        while let Some(digit) = bytes.get(at).filter(|b| b.is_ascii_digit()) {
            millis += i64::from(digit - b'0') * scale;
            scale /= 10;
            at += 1;
        }
    }
    let offset_seconds = match bytes.get(at) {
        Some(b'Z' | b'z') if at + 1 == bytes.len() => 0,
        Some(sign @ (b'+' | b'-')) if at + 6 == bytes.len() && bytes[at + 3] == b':' => {
            let seconds = digits(at + 1, 2)? * 3600 + digits(at + 4, 2)? * 60;
            if *sign == b'+' { seconds } else { -seconds }
        }
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_seconds;
    u64::try_from(seconds * 1000 + millis).ok()
}

/// The number of days from 1970-01-01 to a calendar date (the proleptic Gregorian calendar).
///
/// * `year` - the year.
/// * `month` - the month, 1 to 12.
/// * `day` - the day of the month.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    // Counting from March makes the leap day the last day of the year.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The text of a JSON string, or an empty text for anything else.
fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// The elements of a JSON array, or none for anything else (a null array is how Rex says "empty").
fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The id of the made-up client.
    const ME: &str = "client:00000000-0000-0000-0000-00000000000a";

    /// A terminal block entry as the view and the list carry it.
    fn block(id: &str, label: &str) -> Value {
        json!({
            "block_id": id, "label": label, "creator_name": TERMINAL_CREATOR,
            "flavor": "com.superlogical.terminal.shell", "host_id": "host-1"
        })
    }

    /// A single-block layout node.
    fn leaf(id: &str) -> Value {
        json!({"rect": [0, 0, 1, 1], "block_id": id})
    }

    /// A split node.
    fn split(direction: &str, ratio: f64, before: Value, after: Value) -> Value {
        json!({"rect": [0, 0, 1, 1], "split": {
            "split_id": "split:1", "direction": direction, "ratio": ratio, "before": before, "after": after
        }})
    }

    /// One session with one window of two blocks side by side, and a detached third block.
    fn session() -> SessionRead {
        let left = block("block:l", "left");
        let right = block("block:r", "right");
        let loose = {
            let mut b = block("block:d", "loose");
            b["placement"] = json!("detached");
            b
        };
        let view = json!({
            "revision": 4, "session_id": "session:1", "label": "work", "active_window_id": "window:1",
            "windows": [{
                "window_id": "window:1", "label": "editor", "focused_block_id": "block:l",
                "layers": [{
                    "layer_id": "layer:1", "kind": "tiled", "bounds": [0, 0, 1, 1],
                    "layout": split("horizontal", 0.4, leaf("block:l"), leaf("block:r")),
                    "blocks": [left, right]
                }]
            }]
        });
        let mut list_left = block("block:l", "left");
        list_left["placement"] = json!("placed");
        list_left["owner"] = json!(ME);
        let mut list_right = block("block:r", "right");
        list_right["placement"] = json!("placed");
        SessionRead {
            id: "session:1".into(),
            label: "work".into(),
            view,
            blocks: json!({"blocks": [list_left, list_right, loose]}),
        }
    }

    /// Maps the sessions with the made-up connection and the given pulls.
    fn map(sessions: &[SessionRead], pulls: &HashMap<String, BlockPulls>) -> Mapped {
        let connection = ConnectionId::new("rex-test");
        map_world(&MapInput {
            connection: &connection,
            host_id: "host-1",
            machine_name: "rex",
            version: "1.0.1",
            client_id: Some(ME),
            sessions,
            pulls,
        })
    }

    // TEST:rex_mapping[a_session_becomes_a_workspace_with_tabs_and_panes]
    #[test]
    fn a_session_becomes_a_workspace_with_tabs_and_panes() {
        let mapped = map(&[session()], &HashMap::new());
        let machine = &mapped.machines[0];
        assert_eq!(machine.id.machine.as_str(), "host-1");
        assert_eq!(machine.origin, Origin::Host);
        assert_eq!(machine.link, LinkState::Connected);
        assert_eq!(machine.version.as_deref(), Some("1.0.1"));
        let workspace = &machine.workspaces[0];
        assert_eq!(workspace.id.0.native, "session:1");
        assert_eq!(workspace.name.as_deref(), Some("work"));
        assert_eq!(workspace.label, "work");
        assert!(!workspace.implicit);
        let tab = &workspace.tabs[0];
        assert_eq!(tab.id.native, "window:1");
        assert_eq!(tab.label, "editor");
        let ids: Vec<&str> = tab.panes.iter().map(|p| p.id.0.native.as_str()).collect();
        assert_eq!(ids, ["block:l", "block:r"]);
        assert_eq!(tab.panes[0].name.as_deref(), Some("left"));
        assert_eq!(mapped.session_of["block:l"], "session:1");
        assert_eq!(mapped.session_of["block:d"], "session:1");
        let world = crate::model::World::new(
            1,
            1,
            crate::model::BackendInfo {
                kind: crate::model::BackendKind::Rex,
                version: "1.0.1".into(),
                generation: None,
                revision: Some(31),
                capabilities: vec![],
            },
            mapped.machines,
        );
        assert!(world.validate().is_ok(), "the mapped world is consistent");
    }

    // TEST:rex_mapping[a_detached_block_is_unplaced]
    #[test]
    fn a_detached_block_is_unplaced() {
        let mapped = map(&[session()], &HashMap::new());
        let machine = &mapped.machines[0];
        assert_eq!(machine.unplaced.len(), 1);
        assert_eq!(machine.unplaced[0].id.0.native, "block:d");
        assert_eq!(machine.unplaced[0].name.as_deref(), Some("loose"));
        // A block that the list calls placed but the view does not show is detached too (the two reads raced).
        let mut raced = session();
        raced.view["windows"] = json!([]);
        let mapped = map(&[raced], &HashMap::new());
        assert_eq!(mapped.machines[0].unplaced.len(), 3);
        assert!(mapped.machines[0].workspaces[0].tabs.is_empty());
    }

    // TEST:rex_mapping[a_split_tree_keeps_its_shape]
    #[test]
    fn a_split_tree_keeps_its_shape() {
        let mapped = map(&[session()], &HashMap::new());
        let tab = &mapped.machines[0].workspaces[0].tabs[0];
        let layout = tab.layout.as_ref().expect("Rex owns the layout");
        assert_eq!(layout.layers.len(), 1);
        let layer = &layout.layers[0];
        assert_eq!(layer.kind, LayerKind::Tiled);
        assert!(!layer.minimized);
        assert_eq!(layer.bounds, None);
        let Some(LayoutNode::Split {
            axis,
            first_permille,
            first,
            second,
        }) = &layer.tree
        else {
            panic!("a split")
        };
        assert_eq!(*axis, Axis::Horizontal);
        assert_eq!(*first_permille, 400);
        assert!(matches!(&**first, LayoutNode::Pane { pane } if pane.0.native == "block:l"));
        assert!(matches!(&**second, LayoutNode::Pane { pane } if pane.0.native == "block:r"));
    }

    // TEST:rex_mapping[a_floating_layer_has_bounds_and_a_zoom]
    #[test]
    fn a_floating_layer_has_bounds_and_a_zoom() {
        let mut read = session();
        let float = block("block:f", "float");
        read.view["windows"][0]["zoomed_block_id"] = json!("block:f");
        read.view["windows"][0]["layers"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "layer_id": "layer:2", "kind": "floating", "state": "minimized",
                "bounds": [0.1, 0.2, 0.5, 0.25], "layout": leaf("block:f"), "blocks": [float]
            }));
        let mapped = map(&[read], &HashMap::new());
        let tab = &mapped.machines[0].workspaces[0].tabs[0];
        let layer = &tab.layout.as_ref().unwrap().layers[1];
        assert_eq!(layer.kind, LayerKind::Floating);
        assert!(layer.minimized);
        assert_eq!(
            layer.bounds,
            Some(Bounds {
                x: 100,
                y: 200,
                width: 500,
                height: 250
            })
        );
        assert_eq!(layer.zoomed.as_ref().unwrap().0.native, "block:f");
        assert_eq!(tab.layout.as_ref().unwrap().layers[0].zoomed, None);
        assert_eq!(tab.panes.len(), 3, "a floating block is a pane of the tab");
    }

    // TEST:rex_mapping[a_block_of_another_creator_is_left_out]
    #[test]
    fn a_block_of_another_creator_is_left_out() {
        let mut read = session();
        let walkthrough = json!({"block_id": "block:o", "label": "tour",
            "creator_name": "com.superlogical.onboarding", "flavor": "com.superlogical.onboarding.onboarding"});
        let layer = &mut read.view["windows"][0]["layers"][0];
        layer["layout"] = split(
            "vertical",
            0.5,
            split("horizontal", 0.4, leaf("block:l"), leaf("block:o")),
            leaf("block:r"),
        );
        layer["blocks"].as_array_mut().unwrap().push(walkthrough);
        let mapped = map(&[read], &HashMap::new());
        let tab = &mapped.machines[0].workspaces[0].tabs[0];
        assert_eq!(tab.panes.len(), 2, "the walkthrough is not a pane");
        // The split that lost one side is that side, so the tree names only panes the tab holds.
        let Some(LayoutNode::Split { axis, first, .. }) =
            &tab.layout.as_ref().unwrap().layers[0].tree
        else {
            panic!("a split")
        };
        assert_eq!(*axis, Axis::Vertical);
        assert!(matches!(&**first, LayoutNode::Pane { pane } if pane.0.native == "block:l"));
        assert!(!mapped.session_of.contains_key("block:o"));
    }

    // TEST:rex_mapping[the_terminal_blocks_of_a_session_are_listed_once]
    #[test]
    fn the_terminal_blocks_of_a_session_are_listed_once() {
        let mut read = session();
        read.blocks["blocks"].as_array_mut().unwrap().push(json!({
            "block_id": "block:o", "label": "tour", "creator_name": "com.superlogical.onboarding"
        }));
        assert_eq!(
            terminal_blocks(&read),
            ["block:l", "block:r", "block:d"],
            "placed blocks first, a detached one last, the walkthrough never, nobody twice"
        );
        let empty = SessionRead {
            id: "s".into(),
            label: String::new(),
            view: Value::Null,
            blocks: Value::Null,
        };
        assert!(terminal_blocks(&empty).is_empty());
    }

    // TEST:rex_mapping[a_very_deep_tree_is_cut]
    #[test]
    fn a_very_deep_tree_is_cut() {
        let mut tree = leaf("block:l");
        for _ in 0..(MAX_LAYOUT_DEPTH + 10) {
            tree = split("horizontal", 0.5, tree, leaf("block:r"));
        }
        let mut read = session();
        read.view["windows"][0]["layers"][0]["layout"] = tree;
        // Must come back instead of overflowing the stack; the cut tree still names real panes only.
        let mapped = map(&[read], &HashMap::new());
        let tab = &mapped.machines[0].workspaces[0].tabs[0];
        assert!(tab.layout.as_ref().unwrap().layers[0].tree.is_some());
    }

    // TEST:rex_mapping[a_pane_takes_its_facts_from_the_block_methods]
    #[test]
    fn a_pane_takes_its_facts_from_the_block_methods() {
        let mut pulls = HashMap::new();
        pulls.insert(
            "block:l".to_owned(),
            BlockPulls {
                title: Some(json!({"title": "vim notes.md"})),
                pwd: Some(json!({"pwd": "file://studio/Users/tester/my%20notes"})),
                process: Some(json!({
                    "last_exit": null,
                    "child": {"pid": 10, "name": "login", "cwd": "/Users/tester/child"},
                    "foreground": {"pid": 11, "name": "node", "argv0": "node", "script": "/Users/tester/app.js",
                                   "cwd": "/Users/tester/app"},
                    "home": "/Users/tester"
                })),
                status: Some(json!({"records": [
                    {"state": "working", "effective_app": "cargo", "updated_at": "2026-12-08T19:41:03.364+08:00"}
                ]})),
                size: Some(json!({"columns": 80, "rows": 24, "owner": null, "desired": []})),
            },
        );
        let mapped = map(&[session()], &pulls);
        let pane = &mapped.machines[0].workspaces[0].tabs[0].panes[0];
        assert_eq!(pane.title.as_deref(), Some("vim notes.md"));
        assert_eq!(
            pane.cwd.as_deref(),
            Some("/Users/tester/app"),
            "the foreground process's folder wins over the reported one"
        );
        assert_eq!(pane.program.as_deref(), Some("cargo"));
        let foreground = pane.foreground.as_ref().unwrap();
        assert_eq!(foreground.name.as_deref(), Some("node"));
        assert_eq!(foreground.argv, ["node", "/Users/tester/app.js"]);
        assert_eq!(foreground.pid, Some(11));
        assert_eq!(pane.activity.state, ActivityState::Working);
        assert_eq!(pane.size, Some(Size { cols: 80, rows: 24 }));
        assert_eq!(pane.exited, None);
        // The other block has no pulls yet: nothing is invented for it.
        let other = &mapped.machines[0].workspaces[0].tabs[0].panes[1];
        assert_eq!(other.title, None);
        assert_eq!(other.cwd, None);
        assert_eq!(other.size, None);
        assert_eq!(other.activity.state, ActivityState::Unknown);

        // Without a foreground process the reported folder comes next, then the child's.
        let mut pulls = HashMap::new();
        pulls.insert(
            "block:l".to_owned(),
            BlockPulls {
                pwd: Some(json!({"pwd": "/Users/tester/plain"})),
                process: Some(json!({
                    "last_exit": {"exit_code": 3, "error": "exit status 3"},
                    "child": {"pid": 10, "name": "login", "cwd": "/Users/tester/child"}
                })),
                ..Default::default()
            },
        );
        let pane = &map(&[session()], &pulls).machines[0].workspaces[0].tabs[0].panes[0];
        assert_eq!(pane.cwd.as_deref(), Some("/Users/tester/plain"));
        assert_eq!(
            pane.exited,
            Some(Exit {
                exit_code: Some(3),
                signal: None
            })
        );
        // -1 means "no exit code": it exited, but not with a code.
        let mut pulls = HashMap::new();
        pulls.insert(
            "block:l".to_owned(),
            BlockPulls {
                process: Some(json!({"last_exit": {"exit_code": -1}, "child": {"cwd": "/c"}})),
                size: Some(json!({"columns": 0, "rows": 24})),
                ..Default::default()
            },
        );
        let pane = &map(&[session()], &pulls).machines[0].workspaces[0].tabs[0].panes[0];
        assert_eq!(pane.cwd.as_deref(), Some("/c"));
        assert_eq!(
            pane.exited,
            Some(Exit {
                exit_code: None,
                signal: None
            })
        );
        assert_eq!(pane.size, None, "a zero is not a size");
    }

    // TEST:rex_mapping[the_most_urgent_status_record_decides]
    #[test]
    fn the_most_urgent_status_record_decides() {
        let status = json!({"records": [
            {"state": "idle", "app": "shell"},
            {"id": "a", "state": "working", "app": "build", "effective_app": "build", "updated_at": "2026-12-08T00:00:00Z"},
            {"id": "a/b", "state": "blocked", "kind": "permission", "effective_app": "claude",
             "updated_at": "2026-12-08T00:00:01Z"},
            {"id": "c", "state": "error", "effective_app": "late"}
        ]});
        let (activity, program) = super::activity(Some(&status));
        assert_eq!(activity.state, ActivityState::Blocked);
        assert!(!activity.failed, "the first of the equally urgent wins");
        assert_eq!(program.as_deref(), Some("claude"));
        assert_eq!(activity.since, parse_time_ms("2026-12-08T00:00:01Z"));

        let failed = json!({"records": [{"state": "error", "app": "make"}]});
        let (activity, program) = super::activity(Some(&failed));
        assert_eq!(activity.state, ActivityState::Blocked);
        assert!(activity.failed);
        assert_eq!(program.as_deref(), Some("make"));

        // A state Rex does not know is idle, as its documentation says.
        let odd = json!({"records": [{"state": "sleeping"}]});
        assert_eq!(super::activity(Some(&odd)).0.state, ActivityState::Idle);
        // The program name falls back to the first record that has one.
        let named_elsewhere =
            json!({"records": [{"state": "idle"}, {"id": "x", "state": "idle", "app": "tool"}]});
        assert_eq!(
            super::activity(Some(&named_elsewhere)).1.as_deref(),
            Some("tool")
        );
    }

    // TEST:rex_mapping[no_status_record_is_unknown]
    #[test]
    fn no_status_record_is_unknown() {
        for status in [None, Some(json!({"records": []})), Some(json!({}))] {
            let (activity, program) = super::activity(status.as_ref());
            assert_eq!(activity.state, ActivityState::Unknown);
            assert_eq!(activity.since, None);
            assert_eq!(program, None);
        }
    }

    // TEST:rex_mapping[the_size_owner_follows_the_owner_field]
    #[test]
    fn the_size_owner_follows_the_owner_field() {
        let mapped = map(&[session()], &HashMap::new());
        let panes = &mapped.machines[0].workspaces[0].tabs[0].panes;
        assert_eq!(
            panes[0].size_owner,
            SizeOwner::Me,
            "the list says this client owns it"
        );
        assert_eq!(panes[1].size_owner, SizeOwner::Nobody, "no owner field");
        let mut other = session();
        other.blocks["blocks"][1]["owner"] = json!("client:someone-else");
        let mapped = map(&[other], &HashMap::new());
        assert_eq!(
            mapped.machines[0].workspaces[0].tabs[0].panes[1].size_owner,
            SizeOwner::Other
        );
        // Without a client id of our own an owner cannot be called ours or another's.
        let connection = ConnectionId::new("rex-test");
        let session = session();
        let mapped = map_world(&MapInput {
            connection: &connection,
            host_id: "host-1",
            machine_name: "rex",
            version: "",
            client_id: None,
            sessions: std::slice::from_ref(&session),
            pulls: &HashMap::new(),
        });
        let machine = &mapped.machines[0];
        assert_eq!(machine.version, None, "an empty version is no version");
        assert_eq!(
            machine.workspaces[0].tabs[0].panes[0].size_owner,
            SizeOwner::Unknown
        );
        assert_eq!(
            machine.workspaces[0].tabs[0].panes[1].size_owner,
            SizeOwner::Nobody
        );
    }

    // TEST:rex_mapping[a_reported_folder_is_a_path]
    #[test]
    fn a_reported_folder_is_a_path() {
        assert_eq!(folder_of("/plain/path"), "/plain/path");
        assert_eq!(folder_of("file:///Users/tester/a%20b"), "/Users/tester/a b");
        assert_eq!(folder_of("file://studio/Users/tester"), "/Users/tester");
        assert_eq!(folder_of("file://studio"), "");
        assert_eq!(folder_of("file:///x/%E4%BD%A0"), "/x/\u{4f60}");
        assert_eq!(
            folder_of("file:///x/%zz%4"),
            "/x/%zz%4",
            "a broken escape stays as it is"
        );
        assert_eq!(folder_of(""), "");
    }

    // TEST:rex_mapping[rfc3339_times_become_milliseconds]
    #[test]
    fn rfc3339_times_become_milliseconds() {
        assert_eq!(parse_time_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time_ms("1970-01-01T00:00:01.5Z"), Some(1500));
        // 2026-12-08 11:41:03.364 UTC; the same instant as +08:00 and -05:00.
        let utc = parse_time_ms("2026-12-08T11:41:03.364856Z").unwrap();
        assert_eq!(utc, 1_796_730_063_364);
        assert_eq!(parse_time_ms("2026-12-08T11:41:03.364Z"), Some(utc));
        assert_eq!(parse_time_ms("2026-12-08T19:41:03.364856+08:00"), Some(utc));
        assert_eq!(parse_time_ms("2026-12-08T06:41:03.364856-05:00"), Some(utc));
        // A leap year's last day, and the day after.
        assert_eq!(
            parse_time_ms("2024-02-29T00:00:00Z"),
            Some(1_709_164_800_000)
        );
        assert_eq!(
            parse_time_ms("2024-03-01T00:00:00Z"),
            Some(1_709_251_200_000)
        );
        for bad in [
            "",
            "yesterday",
            "2026-12-08",
            "2026-13-08T00:00:00Z",
            "2026-12-08T25:00:00Z",
            "2026-12-08T00:00:00",
            "2026-12-08T00:00:00+0800",
            "1969-12-31T23:59:59Z",
        ] {
            assert_eq!(parse_time_ms(bad), None, "{bad}");
        }
    }
}
