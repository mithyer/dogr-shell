//! Table output of the command-line tool (design section 11): plain text for a person at a terminal.

use std::fmt::Write as _;

use dogr_shell::commands::{
    CommandName, LayoutResult, MachineEntry, Reply, TerminalEntry, WaitOutcome, WaitReason,
};
use dogr_shell::{HistoryMetrics, HistoryPage, HistorySearchPage, HistoryState, ResumeArgs};

use crate::saved::{Saved, SavedKind};
use dogr_shell::tested;
use dogr_shell::{
    ActivityState, BackendInfo, Capability, CapabilityScope, Document, FileText, LinkState,
    Machine, Origin, Pane, Route, RouteKind, SizeOwner, Tab, Workspace, World,
};

/// Writes a capability as its snake-case name, the same word the JSON output uses.
///
/// * `capability` - the capability to name.
fn capability_name(capability: Capability) -> String {
    // The serde name is the stable word; going through serde keeps the table and the JSON from drifting apart.
    serde_json::to_value(capability)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{capability:?}"))
}

/// Renders backend information as a short table.
///
/// * `info` - the information to show.
///
/// Returns text that ends with a newline.
// TEST:render[info_table_lists_scopes]
pub fn info_table(info: &BackendInfo) -> String {
    let mut out = String::new();
    let kind = serde_json::to_value(info.kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string));
    let _ = writeln!(out, "backend      {}", kind.unwrap_or_default());
    let _ = writeln!(out, "version      {}", info.version);
    if let Some(generation) = info.generation {
        let _ = writeln!(out, "generation   {generation}");
    }
    if let Some(revision) = info.revision {
        let _ = writeln!(out, "revision     {revision}");
    }
    let _ = writeln!(out, "capabilities");
    for c in &info.capabilities {
        let scope = match &c.scope {
            CapabilityScope::Connection => "connection".to_string(),
            CapabilityScope::Machine(id) => format!("machine {}", id.machine.as_str()),
            CapabilityScope::Attachment => "attachment".to_string(),
            // A scope the library adds later is shown as it is, never hidden.
            _ => "other".to_string(),
        };
        let _ = writeln!(out, "  {:<22} {scope}", capability_name(c.capability));
    }
    out
}

/// What `dgrs version` says as JSON: this tool, the library, and the backend versions the library was tested with.
///
/// * `tool_version` - the version of the `dgrs` program (its own `Cargo.toml`).
///
/// Returns an object with `tool`, `library` and `tested` (one entry per backend kind, as [`dogr_shell::tested::TESTED`]
/// lists them).
// TEST:render[version_lists_the_tool_the_library_and_the_tested_backends]
pub fn version_value(tool_version: &str) -> serde_json::Value {
    serde_json::json!({
        "tool": {"name": "dgrs", "version": tool_version},
        "library": {"name": "dogr-shell", "version": tested::LIBRARY_VERSION},
        "tested": tested::TESTED,
    })
}

/// What `dgrs version` says to a person.
///
/// * `tool_version` - the version of the `dgrs` program.
///
/// Returns text that ends with a newline.
// TEST:render[version_lists_the_tool_the_library_and_the_tested_backends]
pub fn version_table(tool_version: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "dgrs         {tool_version}");
    let _ = writeln!(out, "dogr-shell   {} (library)", tested::LIBRARY_VERSION);
    let _ = writeln!(out, "tested with");
    for entry in &tested::TESTED {
        let protocol = match (entry.generation, entry.revision) {
            (Some(generation), _) => format!("generation {generation}"),
            (None, Some(revision)) => format!("API revision {revision}"),
            (None, None) => String::new(),
        };
        let _ = writeln!(
            out,
            "  {:<13} {:<10} {protocol}",
            entry.kind.as_str(),
            entry.version
        );
    }
    out
}

/// How a connected backend's version stands against the one the library was tested with, as JSON.
///
/// * `info` - what the backend said about itself.
///
/// Returns `None` when the library lists no tested version for this kind of backend. Otherwise an object with the
/// tested `version` (and `generation` or `revision` when there is one) and the `relation` of the running version to it
/// (`same`, `newer`, `older` or `unknown`). Only for a running backend: the version of sample data is made up.
// TEST:render[a_running_backend_is_set_against_the_tested_version]
pub fn tested_value(info: &BackendInfo) -> Option<serde_json::Value> {
    let entry = tested::tested_for(info.kind)?;
    let mut value = serde_json::to_value(entry).ok()?;
    let map = value.as_object_mut()?;
    map.remove("kind");
    map.insert(
        "relation".to_owned(),
        entry.relation_to(info).as_str().into(),
    );
    Some(value)
}

/// The same comparison as one line of the info table.
///
/// * `info` - what the backend said about itself.
///
/// Returns text that ends with a newline, or an empty text when the library lists no tested version for this kind.
// TEST:render[a_running_backend_is_set_against_the_tested_version]
pub fn tested_line(info: &BackendInfo) -> String {
    match tested::tested_for(info.kind) {
        Some(entry) => {
            let stands = match entry.relation_to(info) {
                tested::Relation::Same => "this one is that version",
                tested::Relation::Newer => "this one is newer",
                tested::Relation::Older => "this one is older",
                // `unknown`, and a relation the library adds later: the person is told it was not compared.
                _ => "the versions cannot be compared",
            };
            format!("tested with  {} ({stands})\n", entry.version)
        }
        None => String::new(),
    }
}

/// Renders a world as an indented tree.
///
/// * `world` - the world to show.
///
/// Returns text that ends with a newline. It shows the user's own names and folders unless the world was redacted.
// TEST:render[world_table_shows_the_tree]
pub fn world_table(world: &World) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "epoch {} seq {}", world.epoch, world.seq);
    for machine in &world.machines {
        machine_lines(&mut out, machine);
    }
    out
}

/// The word for where a machine comes from.
fn origin_word(origin: Origin) -> &'static str {
    match origin {
        Origin::Host => "host",
        Origin::Proxied => "proxied",
        Origin::AddressBook => "address book",
        // The enums of the library grow (`non_exhaustive`); a new member reads as "other" until it has a word.
        _ => "other",
    }
}

/// The words for the state of a machine's link.
fn link_word(link: &LinkState) -> String {
    match link {
        LinkState::Connected => "connected".to_string(),
        LinkState::Connecting => "connecting".to_string(),
        LinkState::NeedsLogin => "needs login".to_string(),
        LinkState::Unreachable => "unreachable".to_string(),
        LinkState::Other(text) => format!("other: {text}"),
        _ => "other".to_string(),
    }
}

/// The words for how a machine is reached, such as `via ssh me@box`.
fn route_words(route: &Route) -> String {
    let kind = match &route.kind {
        RouteKind::Ssh => "ssh",
        RouteKind::Command => "command",
        RouteKind::Other(text) => text.as_str(),
        _ => "other",
    };
    format!("via {kind} {}", route.target)
}

/// Writes the lines of one machine and everything under it.
fn machine_lines(out: &mut String, m: &Machine) {
    let _ = write!(
        out,
        "machine {} ({}, {}",
        m.name,
        origin_word(m.origin),
        link_word(&m.link)
    );
    if let Some(route) = &m.route {
        let _ = write!(out, ", {}", route_words(route));
    }
    if let Some(detail) = &m.link_detail {
        let _ = write!(out, ", {detail}");
    }
    let _ = writeln!(out, ")");
    for workspace in &m.workspaces {
        workspace_lines(out, workspace);
    }
    for pane in &m.unplaced {
        out.push_str("  unplaced\n");
        pane_line(out, pane, 4);
    }
}

/// Writes the lines of one workspace.
fn workspace_lines(out: &mut String, w: &Workspace) {
    let implicit = if w.implicit { " [implicit]" } else { "" };
    let named = if w.name.is_some() {
        ""
    } else {
        " [derived label]"
    };
    let _ = writeln!(out, "  workspace {}{implicit}{named}", w.label);
    for tab in &w.tabs {
        tab_lines(out, tab);
    }
}

/// Writes the lines of one tab.
fn tab_lines(out: &mut String, t: &Tab) {
    let layout = t
        .layout
        .as_ref()
        .map(|l| format!(" [{} layer(s)]", l.layers.len()))
        .unwrap_or_default();
    let _ = writeln!(out, "    tab {}{layout}", t.label);
    for pane in &t.panes {
        pane_line(out, pane, 6);
    }
}

/// The word for an activity, as the tables and the JSON write it.
///
/// * `state` - the activity.
fn state_word(state: ActivityState) -> &'static str {
    match state {
        ActivityState::Idle => "idle",
        ActivityState::Working => "working",
        ActivityState::Blocked => "blocked",
        ActivityState::Done => "done",
        // A state the library adds later has no word here yet; the JSON and the tables say "unknown".
        _ => "unknown",
    }
}

/// The facts of one pane on one line, each with a leading space: its state, size, program, folder and title.
///
/// * `p` - the pane.
fn pane_summary(p: &Pane) -> String {
    let state = state_word(p.activity.state);
    let failed = if p.activity.failed { " (failed)" } else { "" };
    let size = p
        .size
        .map(|s| format!(" {}x{}", s.cols, s.rows))
        .unwrap_or_default();
    let owner = match p.size_owner {
        SizeOwner::Me => " size:me",
        SizeOwner::Other => " size:other",
        SizeOwner::Nobody => " size:nobody",
        // Unknown, or an owner the library adds later: nothing is said about it.
        _ => "",
    };
    let program = p
        .program
        .as_deref()
        .map(|x| format!(" program={x}"))
        .unwrap_or_default();
    let cwd = p
        .cwd
        .as_deref()
        .map(|x| format!(" cwd={x}"))
        .unwrap_or_default();
    let title = p
        .title
        .as_deref()
        .map(|x| format!(" title={x:?}"))
        .unwrap_or_default();
    format!(" {state}{failed}{size}{owner}{program}{cwd}{title}")
}

/// Writes one pane on one line, indented by `indent` spaces.
fn pane_line(out: &mut String, p: &Pane, indent: usize) {
    let _ = writeln!(
        out,
        "{:indent$}pane {}{}",
        "",
        p.id.0.native,
        pane_summary(p)
    );
}

/// Renders the answer of `ls`: one line per terminal, starting with the address that every other command accepts.
///
/// * `entries` - the terminals.
///
/// Returns text that ends with a newline (`no terminals` when the list is empty). It shows the user's own folders and
/// titles unless the entries were redacted.
// TEST:render[terminals_are_listed_one_per_line]
pub fn terminals_table(entries: &[TerminalEntry]) -> String {
    if entries.is_empty() {
        return "no terminals\n".to_owned();
    }
    let width = entries.iter().map(|e| e.text.len()).max().unwrap_or(0);
    let mut out = String::new();
    for entry in entries {
        let name = entry
            .pane
            .name
            .as_deref()
            .map(|n| format!(" name={n:?}"))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "{:<width$}{}{name}",
            entry.text,
            pane_summary(&entry.pane)
        );
    }
    out
}

/// Renders the answer of `get`: the address, then one line for each fact.
///
/// * `entry` - the terminal.
///
/// Returns text that ends with a newline.
// TEST:render[a_terminal_is_shown_fact_by_fact]
pub fn entry_table(entry: &TerminalEntry) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "terminal     {}", entry.text);
    if let Some(name) = &entry.pane.name {
        let _ = writeln!(out, "name         {name}");
    }
    let _ = writeln!(out, "status      {}", pane_summary(&entry.pane));
    for (key, value) in &entry.pane.labels {
        let _ = writeln!(out, "label        {key}={value}");
    }
    out
}

/// Renders the answer of `wait` as one line of `key=value` words that a person reads and a script can split.
///
/// * `outcome` - the answer.
///
/// Returns text that ends with a newline: the reason, then the activity, the exit code and the signal when they are
/// known, then how long the wait lasted in seconds.
// TEST:render[a_wait_answer_is_one_line]
pub fn wait_line(outcome: &WaitOutcome) -> String {
    let reason = match outcome.reason {
        WaitReason::Exit => "exit",
        WaitReason::State => "state",
        WaitReason::Output => "output",
        WaitReason::Timeout => "timeout",
        // A reason a newer library adds is shown as what it is called there.
        other => return format!("reason={other:?}\n"),
    };
    let mut line = format!("reason={reason}");
    if let Some(state) = outcome.state {
        let _ = write!(line, " state={}", state_word(state));
    }
    if let Some(code) = outcome.exit_code {
        let _ = write!(line, " exit_code={code}");
    }
    if let Some(signal) = outcome.signal {
        let _ = write!(line, " signal={signal}");
    }
    let _ = writeln!(line, " waited={:.1}s", outcome.waited_ms as f64 / 1000.0);
    line
}

/// Renders the machines of a list, one line each: the name, then in brackets what `--on` also takes (the id), where the
/// machine comes from, its link, how it is reached and its version.
///
/// * `machines` - the entries.
///
/// Returns text that ends with a newline, or `no machines`.
// TEST:render[machines_are_listed_one_per_line]
pub fn machines_table(machines: &[MachineEntry]) -> String {
    if machines.is_empty() {
        return "no machines\n".to_owned();
    }
    let mut out = String::new();
    for m in machines {
        let _ = write!(out, "{} (id {}, {}", m.name, m.id, origin_word(m.origin));
        // An address-book entry has no link: the backend does not connect it, so nothing is said about one.
        if let Some(link) = &m.link {
            let _ = write!(out, ", {}", link_word(link));
        }
        if !m.endpoints.is_empty() {
            let _ = write!(out, ", at {}", m.endpoints.join(", "));
        }
        if let Some(route) = &m.route {
            let _ = write!(out, ", {}", route_words(route));
        }
        if let Some(detail) = &m.link_detail {
            let _ = write!(out, ", {detail}");
        }
        if let Some(version) = &m.version {
            let _ = write!(out, ", version {version}");
        }
        let _ = writeln!(out, ")");
    }
    out
}

/// Renders the lines of a file as they are, with the one newline a terminal expects at the end; an empty answer is
/// nothing at all.
///
/// * `file` - the lines the core gave.
// TEST:render[a_file_text_and_a_document_are_shown_for_a_person]
pub fn file_text(file: &FileText) -> String {
    let mut text = file.text.clone();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// Renders a document: its version, then its value as indented JSON; a document that was never written (or was
/// deleted) says so and keeps the version a write would have to name.
///
/// * `document` - the document.
// TEST:render[a_file_text_and_a_document_are_shown_for_a_person]
pub fn document_text(document: &Document) -> String {
    if !document.exists() {
        return format!("no document (version {})\n", document.version);
    }
    let value = serde_json::to_string_pretty(&document.value).unwrap_or_else(|_| "?".to_owned());
    format!("version {}\n{value}\n", document.version)
}

/// Renders what a command answered, for a person at a terminal.
///
/// * `reply` - the answer.
///
/// Returns text that ends with a newline: the list or the facts for `ls` and `get`, the new terminal's address for
/// `run` and `layout split`, the window and the terminal for `layout new-window`, the text itself for `read`, and
/// `done` for a command with nothing to return.
// TEST:render[a_reply_is_shown_for_a_person]
pub fn reply_table(reply: &Reply) -> String {
    match reply {
        Reply::Ls(entries) => terminals_table(entries),
        Reply::Get(entry) => entry_table(entry),
        Reply::Run(terminal) => format!("{terminal}\n"),
        Reply::Read(out) => {
            // The text as it is, with the one newline a terminal expects at the end.
            let mut text = out.text.clone();
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text
        }
        Reply::Wait(outcome) => wait_line(outcome),
        Reply::HistoryInfo(metrics) => history_info_table(metrics),
        Reply::ResumeArgs { resume } => resume_args_table(resume.as_ref()),
        Reply::History(page) => history_page_text(page),
        // The selected text as it is, with the one newline a terminal expects at the end (like `read`).
        Reply::HistoryCopy(copied) => {
            let mut text = copied.text.clone();
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text
        }
        Reply::HistorySearch(page) => history_search_text(page),
        Reply::MachineLs(machines) => machines_table(machines),
        // The machine an add, a connect or a rename gives back is shown as the one line `machine ls` would show for it.
        Reply::MachineAdd(machine)
        | Reply::MachineConnect(machine)
        | Reply::MachineRename(machine) => machines_table(std::slice::from_ref(machine)),
        Reply::FileRead(file) => file_text(file),
        Reply::DocGet(document) => document_text(document),
        // The value is what the person just wrote; the new version is the news, and the next write must name it.
        Reply::DocSet(document) => format!("version {}\n", document.version),
        // The path is the news: it is what a person pastes into the terminal's program.
        Reply::Put(saved) => format!("{}\n", saved.path),
        // The path and the new size: the person sees which file changed and that it is not empty by accident.
        Reply::FileEdit(saved) | Reply::FileWrite(saved) => {
            format!("{} ({} bytes)\n", saved.path, saved.bytes)
        }
        // The output of the program as text, without a newline added: the person's program decides its own ending.
        // (The tool itself writes the exact bytes, see `write_exec` in the binary.)
        Reply::Exec(outcome) => outcome.stdout.clone(),
        // A split prints the new terminal like `run` does; a new window prints its id first, then the terminal.
        Reply::Layout(LayoutResult::Split { terminal }) => format!("{terminal}\n"),
        Reply::Layout(LayoutResult::NewWindow { window, terminal }) => {
            format!("window {window}\n{terminal}\n")
        }
        _ => "done\n".to_owned(),
    }
}

/// Renders the counts of a terminal's stored history as a short table.
///
/// * `metrics` - what the backend counted.
///
/// Returns text that ends with a newline: the state, the rows at the asked width when they are counted, the oldest
/// readable line and where the live screen begins.
// TEST:render[the_history_replies_are_shown_for_a_person]
pub fn history_info_table(metrics: &HistoryMetrics) -> String {
    let mut out = String::new();
    let state = match metrics.state {
        HistoryState::Ok => "ok",
        HistoryState::Gap => "gap (some lines in between were lost)",
        HistoryState::Disabled => "disabled (the terminal keeps no stored history)",
        HistoryState::Building => "building (ask again in a moment)",
        // A state this tool does not know: say so instead of guessing.
        _ => "unknown",
    };
    let _ = writeln!(out, "state        {state}");
    if let Some(progress) = metrics.progress {
        let _ = writeln!(out, "progress     {:.0}%", progress * 100.0);
    }
    if let Some(rows) = metrics.total_visual_rows {
        let _ = writeln!(out, "rows         {rows}");
    }
    let _ = writeln!(out, "first line   {}", metrics.base_seq);
    let _ = writeln!(out, "live from    {}", metrics.live_start_seq);
    if metrics.alt_screen {
        let _ = writeln!(
            out,
            "alt screen   up (a full-screen program: nothing of it is stored)"
        );
    }
    out
}

/// Renders a page of the stored history: the rows' text one per line, then a trailer that says where the page lies
/// and how to go on.
///
/// * `page` - the page.
///
/// Returns text that ends with a newline. The trailer lines start with `# `, so a person or a script can tell them
/// from rows; they carry the places to pass to `--before` and `--after`.
// TEST:render[the_history_replies_are_shown_for_a_person]
pub fn history_page_text(page: &HistoryPage) -> String {
    let mut out = String::new();
    for row in &page.rows {
        // Trailing blanks are the cells' padding, not the program's output.
        let _ = writeln!(out, "{}", row.text().trim_end());
    }
    if page.rows.is_empty() {
        out.push_str("# no rows\n");
    }
    if page.clamped {
        out.push_str("# the place asked for is older than what is kept: this is the oldest part\n");
    }
    if let Some(first) = page.first_visual_row {
        let last = first + page.rows.len().saturating_sub(1) as u64;
        match page.total_visual_rows {
            Some(total) => {
                let _ = writeln!(out, "# rows {first}..{last} of {total}");
            }
            None => {
                let _ = writeln!(out, "# rows {first}..{last}");
            }
        }
    }
    if page.has_more_before
        && let Some(head) = page.head_anchor
    {
        let _ = writeln!(out, "# older: --before {}.{}", head.seq, head.sub_wrap);
    }
    if page.has_more_after
        && let Some(tail) = page.tail_anchor
    {
        let _ = writeln!(out, "# newer: --after {}.{}", tail.seq, tail.sub_wrap);
    }
    out
}

/// Renders the matches of a history search, newest first, then where the search stopped.
///
/// * `page` - what the call found.
///
/// Returns text that ends with a newline. A match line is `SEQ:BYTE` (the place of the match start, the form
/// `history-copy` and `--before` take apart), the wrapped row when it is known as `row SEQ.SUB`, and the text around
/// the match. A line that starts with `# ` is not a match: it says how to go on (`next`) or that the search is done.
// TEST:render[the_history_replies_are_shown_for_a_person]
pub fn history_search_text(page: &HistorySearchPage) -> String {
    let mut out = String::new();
    for hit in &page.items {
        let _ = write!(out, "{}:{}", hit.seq, hit.byte_start);
        if let Some(sub_wrap) = hit.sub_wrap {
            let _ = write!(out, "  row {}.{}", hit.seq, sub_wrap);
        }
        // A preview is one line: it never holds a newline, but a tab or a control character would break the column.
        let preview: String = hit
            .preview
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let _ = writeln!(out, "  {preview}");
    }
    if let Some(found) = page.found {
        let _ = writeln!(out, "# {found} matches in the lines looked through");
    }
    match (page.done, page.next_before) {
        (true, _) => out.push_str("# done: the oldest line was reached\n"),
        (false, Some(next)) => {
            let _ = writeln!(
                out,
                "# scanned {} lines; next: --before {}:{}",
                page.scanned_lines, next.seq, next.byte_offset
            );
        }
        (false, None) => {
            let _ = writeln!(out, "# scanned {} lines", page.scanned_lines);
        }
    }
    out
}

/// Renders the answer of `resume-args`: one line for the program, one for its folder and one for each value found.
///
/// * `resume` - the answer, `None` when the terminal has no such command.
///
/// Returns text that ends with a newline. The program wrote these texts, so control characters become spaces.
// TEST:render[the_named_arguments_of_a_program_are_listed]
pub fn resume_args_table(resume: Option<&ResumeArgs>) -> String {
    let Some(resume) = resume else {
        return "no resume command\n".to_owned();
    };
    let clean = |text: &str| -> String {
        text.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect()
    };
    let mut out = String::new();
    let _ = writeln!(out, "program      {}", clean(&resume.program));
    if let Some(cwd) = &resume.cwd {
        let _ = writeln!(out, "folder       {}", clean(cwd));
    }
    for (name, value) in &resume.values {
        let _ = writeln!(out, "argument     {}={}", clean(name), clean(value));
    }
    out
}

/// Says in words how a program ended when that was not a plain success, for the error stream of `exec`.
///
/// * `outcome` - what the program left behind.
///
/// Returns `None` for a program that ended with code 0 and whose output was whole; otherwise one line for the way it
/// ended and, when the backend cut the output, one more line for that. The lines are not ended with a newline.
// TEST:render[an_exec_note_says_how_the_program_ended]
pub fn exec_note(outcome: &dogr_shell::commands::ExecOutcome) -> Option<String> {
    let mut lines = Vec::new();
    if outcome.timed_out {
        lines.push(format!(
            "note: the program ran past its time limit and was ended after {} ms",
            outcome.elapsed_ms
        ));
    } else if let Some(signal) = outcome.signal {
        lines.push(format!("note: the program was ended by signal {signal}"));
    } else if let Some(code) = outcome.code.filter(|code| *code != 0) {
        lines.push(format!("note: the program ended with exit code {code}"));
    } else if outcome.code.is_none() {
        // Neither a code nor a signal nor a time limit: say so instead of leaving the failure status unexplained.
        lines.push("note: the program ended without an exit code".to_owned());
    }
    if outcome.truncated {
        lines.push("note: the backend cut the output (it keeps the first 8 MiB of the standard output and 1 MiB of the error output)".to_owned());
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Writes what a program left behind: its output as it is, its error output to the error stream, and one line about
/// how it ended when that was not a plain success.
///
/// * `outcome` - what the program left behind.
/// * `out` - where the standard output goes.
/// * `err` - where the error output and the note go.
///
/// Returns an error when writing fails.
// TEST:render[exec_writes_the_program_streams_as_they_are]
pub fn write_exec(
    outcome: &dogr_shell::commands::ExecOutcome,
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> std::io::Result<()> {
    // The exact bytes, so a program that prints binary data is not damaged; damaged base64 falls back to the text.
    out.write_all(
        &outcome
            .stdout_bytes()
            .unwrap_or_else(|| outcome.stdout.clone().into_bytes()),
    )?;
    err.write_all(
        &outcome
            .stderr_bytes()
            .unwrap_or_else(|| outcome.stderr.clone().into_bytes()),
    )?;
    if let Some(note) = exec_note(outcome) {
        writeln!(err, "{note}")?;
    }
    Ok(())
}

/// Renders the commands a connection supports, as one line.
///
/// * `commands` - the names.
///
/// Returns text that ends with a newline.
pub fn commands_line(commands: &[CommandName]) -> String {
    let names: Vec<&str> = commands.iter().map(|c| c.as_str()).collect();
    format!("commands     {}\n", names.join(" "))
}

/// The saved connections as JSON: which one is current, and each one's kind, permission and (unless redacted) address.
///
/// * `saved` - the saved connections.
/// * `redact` - leave the addresses out so the output can be shared.
// TEST:render[connections_are_shown_with_a_star_on_the_current_one]
pub fn connections_value(saved: &Saved, redact: bool) -> serde_json::Value {
    let connections: serde_json::Map<String, serde_json::Value> = saved
        .connections
        .iter()
        .map(|(name, connection)| {
            let mut value =
                serde_json::json!({ "kind": connection.kind, "write": connection.write });
            if !redact {
                value["address"] = serde_json::json!(connection.address);
            }
            (name.clone(), value)
        })
        .collect();
    serde_json::json!({
        "schema": "dgr.connections/1",
        "current": saved.current,
        "connections": connections,
    })
}

/// The saved connections for a person: one line each, the current one marked with a star.
///
/// * `saved` - the saved connections.
/// * `redact` - leave the addresses out.
///
/// Returns text that ends with a newline (`no saved connections` when there are none).
// TEST:render[connections_are_shown_with_a_star_on_the_current_one]
pub fn connections_table(saved: &Saved, redact: bool) -> String {
    if saved.connections.is_empty() {
        return "no saved connections\n".to_owned();
    }
    let width = saved.connections.keys().map(String::len).max().unwrap_or(0);
    let mut out = String::new();
    for (name, connection) in &saved.connections {
        let star = if saved.current.as_deref() == Some(name.as_str()) {
            '*'
        } else {
            ' '
        };
        let kind = match connection.kind {
            SavedKind::Socket => "socket",
            SavedKind::Herdr => "herdr",
            SavedKind::Rex => "rex",
            SavedKind::DogrBackend => "dogr",
        };
        let write = if connection.write {
            "write"
        } else {
            "read-only"
        };
        // No address kept means "this computer's, found again at every use" (a session name or a path is kept as is).
        let address = if redact {
            ""
        } else if connection.address.is_empty() {
            "(this computer)"
        } else {
            connection.address.as_str()
        };
        let _ = writeln!(out, "{star} {name:<width$}  {kind:<6} {write:<9} {address}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dogr_shell::fixture::samples;

    /// The program, its folder and the values are listed, a missing command is said, and control characters a program
    /// put into its own command do not reach the terminal of the person.
    // TEST:render[the_named_arguments_of_a_program_are_listed]
    #[test]
    fn the_named_arguments_of_a_program_are_listed() {
        let resume: ResumeArgs = serde_json::from_value(serde_json::json!({
            "program": "pi",
            "cwd": "/w",
            "values": {"--session": "a\u{1b}[2Jb"},
        }))
        .unwrap();
        assert_eq!(
            resume_args_table(Some(&resume)),
            "program      pi\nfolder       /w\nargument     --session=a [2Jb\n"
        );
        assert_eq!(resume_args_table(None), "no resume command\n");
    }

    /// A machine of a list shows its name first, then its id, where it comes from, its link, how it is reached and
    /// its version; what is not known is left out.
    // TEST:render[machines_are_listed_one_per_line]
    #[test]
    fn machines_are_listed_one_per_line() {
        assert_eq!(machines_table(&[]), "no machines\n");
        let host = MachineEntry {
            id: "core-1".into(),
            name: "laptop".into(),
            host: None,
            origin: Origin::Host,
            route: None,
            endpoints: Vec::new(),
            link: Some(LinkState::Connected),
            link_detail: None,
            version: None,
            temporary: false,
        };
        let boxed = MachineEntry {
            id: "box-id".into(),
            name: "box".into(),
            host: Some("box.example.test".into()),
            origin: Origin::Proxied,
            route: Some(Route {
                target: "me@box.example.test".into(),
                kind: RouteKind::Ssh,
            }),
            endpoints: Vec::new(),
            link: Some(LinkState::Unreachable),
            link_detail: Some("no route".into()),
            version: Some("1.2.3".into()),
            temporary: false,
        };
        // A Rex host-list entry has addresses and no link, and the line says nothing about a link.
        let listed = MachineEntry {
            id: "host:a".into(),
            name: "studio".into(),
            host: None,
            origin: Origin::AddressBook,
            route: None,
            endpoints: vec!["studio.example.test".into(), "unix:///tmp/x.sock".into()],
            link: None,
            link_detail: None,
            version: None,
            temporary: false,
        };
        assert_eq!(
            machines_table(&[host, boxed, listed]),
            "laptop (id core-1, host, connected)\n\
             box (id box-id, proxied, unreachable, via ssh me@box.example.test, no route, version 1.2.3)\n\
             studio (id host:a, address book, at studio.example.test, unix:///tmp/x.sock)\n"
        );
        // The machine that an add or a connect answers is one such line, and a removal says only that it is done.
        let line = machines_table(std::slice::from_ref(&listed_copy()));
        assert_eq!(reply_table(&Reply::MachineAdd(listed_copy())), line);
        assert_eq!(reply_table(&Reply::MachineConnect(listed_copy())), line);
        assert_eq!(reply_table(&Reply::MachineRename(listed_copy())), line);
        assert_eq!(reply_table(&Reply::MachineRm), "done\n");
    }

    /// The address-book machine of the tests above, made again for the replies of an add and a connect.
    fn listed_copy() -> MachineEntry {
        MachineEntry {
            id: "host:a".into(),
            name: "studio".into(),
            host: None,
            origin: Origin::AddressBook,
            route: None,
            endpoints: vec!["studio.example.test".into()],
            link: None,
            link_detail: None,
            version: None,
            temporary: false,
        }
    }

    /// A file is printed as it is, with one newline at the end and nothing at all for an empty one; a document shows
    /// its version and its value, or says that it does not exist.
    // TEST:render[a_file_text_and_a_document_are_shown_for_a_person]
    #[test]
    fn a_file_text_and_a_document_are_shown_for_a_person() {
        let file = |text: &str| {
            file_text(&FileText {
                text: text.to_owned(),
                first: 1,
                last: 2,
                lines: 2,
            })
        };
        assert_eq!(file("a\nb\n"), "a\nb\n");
        assert_eq!(file("a\nb"), "a\nb\n");
        assert_eq!(file(""), "");
        // The same text through the reply, as `file read` prints it.
        assert_eq!(
            reply_table(&Reply::FileRead(FileText {
                text: "x".into(),
                first: 1,
                last: 1,
                lines: 1
            })),
            "x\n"
        );
        let doc = |version, value| Document { version, value };
        assert_eq!(
            document_text(&doc(3, serde_json::json!({"a": 1}))),
            "version 3\n{\n  \"a\": 1\n}\n"
        );
        assert_eq!(
            document_text(&doc(0, serde_json::Value::Null)),
            "no document (version 0)\n"
        );
        // A deleted document keeps the version a write must name.
        assert_eq!(
            reply_table(&Reply::DocGet(doc(7, serde_json::Value::Null))),
            "no document (version 7)\n"
        );
    }

    /// The note on the error stream says how a program ended when that was not a plain success, and says when the
    /// backend cut the output; a plain success has no note. The table shows the program's own text without an added
    /// newline.
    // TEST:render[an_exec_note_says_how_the_program_ended]
    #[test]
    fn an_exec_note_says_how_the_program_ended() {
        use dogr_shell::commands::ExecOutcome;
        let ended = |code, signal, timed_out, truncated| ExecOutcome {
            code,
            signal,
            timed_out,
            truncated,
            elapsed_ms: 1_500,
            ..ExecOutcome::default()
        };
        assert_eq!(exec_note(&ended(Some(0), None, false, false)), None);
        assert_eq!(
            exec_note(&ended(Some(3), None, false, false)).as_deref(),
            Some("note: the program ended with exit code 3")
        );
        assert_eq!(
            exec_note(&ended(None, Some(9), false, false)).as_deref(),
            Some("note: the program was ended by signal 9")
        );
        assert_eq!(
            exec_note(&ended(None, None, true, false)).as_deref(),
            Some("note: the program ran past its time limit and was ended after 1500 ms")
        );
        assert_eq!(
            exec_note(&ended(None, None, false, false)).as_deref(),
            Some("note: the program ended without an exit code")
        );
        // A cut output is told even when the program succeeded, on a line of its own.
        let note = exec_note(&ended(Some(1), None, false, true)).unwrap();
        assert_eq!(note.lines().count(), 2, "{note}");
        assert!(note.lines().nth(1).unwrap().contains("cut the output"));
        let cut = exec_note(&ended(Some(0), None, false, true)).unwrap();
        assert_eq!(cut.lines().count(), 1, "{cut}");
        // The table is what the program wrote.
        let wrote = ExecOutcome {
            stdout: "one\ntwo".into(),
            ..ExecOutcome::default()
        };
        assert_eq!(reply_table(&Reply::Exec(wrote)), "one\ntwo");
    }

    /// The program's streams are written as they are: the output to the output, the error output and the note to the
    /// error stream, and bytes that are not text keep their exact values.
    // TEST:render[exec_writes_the_program_streams_as_they_are]
    #[test]
    fn exec_writes_the_program_streams_as_they_are() {
        use dogr_shell::commands::ExecOutcome;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let raw = ExecOutcome {
            code: Some(4),
            stdout: "a\u{fffd}b".into(),
            stdout_base64: Some("Yf9i".into()),
            stderr: "bad\n".into(),
            ..ExecOutcome::default()
        };
        write_exec(&raw, &mut out, &mut err).unwrap();
        assert_eq!(out, vec![b'a', 0xff, b'b']);
        assert_eq!(
            String::from_utf8(err).unwrap(),
            "bad\nnote: the program ended with exit code 4\n"
        );
        // A plain success writes the output alone, with no newline added and nothing on the error stream.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let plain = ExecOutcome {
            code: Some(0),
            stdout: "x".into(),
            ..ExecOutcome::default()
        };
        write_exec(&plain, &mut out, &mut err).unwrap();
        assert_eq!((out, err), (b"x".to_vec(), Vec::new()));
        // Damaged base64 falls back to the text instead of failing or writing nothing.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let damaged = ExecOutcome {
            code: Some(0),
            stdout: "text".into(),
            stdout_base64: Some("***".into()),
            ..ExecOutcome::default()
        };
        write_exec(&damaged, &mut out, &mut err).unwrap();
        assert_eq!(out, b"text");
    }

    /// The info table names every capability with its scope.
    #[test]
    fn info_table_lists_scopes() {
        let text = info_table(&samples::herdr_like().backend);
        assert!(text.contains("backend      herdr"));
        assert!(text.contains("automatic_replies"));
        assert!(text.contains("attachment"));
        assert!(text.contains("machine core-bbbb"));
    }

    /// `version` names the tool, the library and every tested backend, and the JSON has the same three parts.
    #[test]
    fn version_lists_the_tool_the_library_and_the_tested_backends() {
        let text = version_table("9.9.9");
        assert!(text.contains("dgrs         9.9.9"), "{text}");
        assert!(text.contains("dogr-shell   "), "{text}");
        assert!(
            text.contains("herdr         0.1.23     generation 1"),
            "{text}"
        );
        assert!(
            text.contains("rex           1.0.1      API revision 31"),
            "{text}"
        );
        assert!(
            text.contains("dogr_backend  0.1.23-d5  generation 1"),
            "{text}"
        );
        let value = version_value("9.9.9");
        assert_eq!(value["tool"]["version"], "9.9.9");
        assert_eq!(value["library"]["name"], "dogr-shell");
        assert_eq!(value["tested"][0]["kind"], "herdr");
        assert_eq!(value["tested"][0]["generation"], 1);
        assert_eq!(value["tested"][1]["revision"], 31);
        // A backend has either a generation or a revision, never an empty field.
        assert!(value["tested"][1].get("generation").is_none());
    }

    /// A running backend is set against the tested version; the word is the relation, and the kind is not repeated.
    #[test]
    fn a_running_backend_is_set_against_the_tested_version() {
        let mut info = samples::herdr_like().backend;
        info.version = "0.1.23".to_owned();
        let value = tested_value(&info).unwrap();
        assert_eq!(value["relation"], "same");
        assert_eq!(value["version"], "0.1.23");
        assert!(value.get("kind").is_none());
        assert!(tested_line(&info).contains("this one is that version"));
        info.version = "0.1.30".to_owned();
        assert_eq!(tested_value(&info).unwrap()["relation"], "newer");
        assert!(tested_line(&info).contains("this one is newer"));
        info.version = "0.1.2".to_owned();
        assert_eq!(tested_value(&info).unwrap()["relation"], "older");
        assert!(tested_line(&info).contains("this one is older"));
        info.version = "unknown".to_owned();
        assert_eq!(tested_value(&info).unwrap()["relation"], "unknown");
        assert!(tested_line(&info).contains("cannot be compared"));
    }

    /// The world table shows the tree with the flags that matter to a client.
    #[test]
    fn world_table_shows_the_tree() {
        let text = world_table(&samples::herdr_like());
        assert!(text.contains("machine studio (host, connected)"));
        assert!(text.contains("machine box (proxied, connected, via ssh box.example.invalid)"));
        assert!(text.contains("workspace herdr-core [implicit] [derived label]"));
        assert!(text.contains("workspace demo\n"));
        assert!(text.contains("unplaced"));
        assert!(text.contains("pane t9 done"));
        assert!(text.contains("(failed)"));
    }

    /// A pane for the terminal tables.
    fn entry(text: &str, name: &str) -> TerminalEntry {
        let mut pane = samples::herdr_like().machines[0].workspaces[0].tabs[0].panes[0].clone();
        pane.name = Some(name.to_owned());
        pane.labels.insert("dgr.made".to_owned(), "1".to_owned());
        let mut entry =
            TerminalEntry::new(dogr_shell::live::Terminal::Herdr(pane.id.clone()), pane);
        entry.text = text.to_owned();
        entry
    }

    /// `ls` shows one line per terminal with the address first, and says so when there is none.
    // TEST:render[terminals_are_listed_one_per_line]
    #[test]
    fn terminals_are_listed_one_per_line() {
        assert_eq!(terminals_table(&[]), "no terminals\n");
        let text = terminals_table(&[entry("herdr:t1", "a"), entry("rex:s/b-long", "b")]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("herdr:t1     idle"), "{}", lines[0]);
        assert!(lines[1].starts_with("rex:s/b-long idle"), "{}", lines[1]);
        assert!(lines[0].ends_with("name=\"a\""), "{}", lines[0]);
    }

    /// `get` shows the address, the name, the status and each label.
    // TEST:render[a_terminal_is_shown_fact_by_fact]
    #[test]
    fn a_terminal_is_shown_fact_by_fact() {
        let text = entry_table(&entry("herdr:t1", "build"));
        assert!(text.contains("terminal     herdr:t1\n"));
        assert!(text.contains("name         build\n"));
        assert!(text.contains("label        dgr.made=1\n"));
    }

    /// A wait answer is one line of words: the reason first, then what the backend knew, then the time.
    // TEST:render[a_wait_answer_is_one_line]
    #[test]
    fn a_wait_answer_is_one_line() {
        let line = |reason, state, exit_code, signal| {
            wait_line(&WaitOutcome {
                reason,
                state,
                exit_code,
                signal,
                waited_ms: 1_234,
            })
        };
        assert_eq!(
            line(WaitReason::Exit, None, Some(7), None),
            "reason=exit exit_code=7 waited=1.2s\n"
        );
        assert_eq!(
            line(WaitReason::Exit, Some(ActivityState::Idle), None, Some(9)),
            "reason=exit state=idle signal=9 waited=1.2s\n"
        );
        assert_eq!(
            line(WaitReason::State, Some(ActivityState::Blocked), None, None),
            "reason=state state=blocked waited=1.2s\n"
        );
        assert_eq!(
            line(WaitReason::Output, None, None, None),
            "reason=output waited=1.2s\n"
        );
    }

    /// Each kind of answer has a plain form: the list, the facts, the new address, or `done`.
    // TEST:render[a_reply_is_shown_for_a_person]
    /// The history replies read as plain text: the counts as a table, a page as its rows with a trailer of places to
    /// go on from, a copy as the text, a search as one line per match with where it stopped.
    // TEST:render[the_history_replies_are_shown_for_a_person]
    #[test]
    fn the_history_replies_are_shown_for_a_person() {
        use dogr_shell::{HistoryAnchor, HistoryCursor, HistoryHit, HistoryRow, HistoryRun};
        let metrics = |state, rows| HistoryMetrics {
            alt_screen: false,
            base_seq: 3,
            live_start_seq: 90,
            progress: None,
            state,
            total_visual_rows: rows,
        };
        let info = history_info_table(&metrics(HistoryState::Ok, Some(412)));
        assert!(info.contains("state        ok\n"), "{info}");
        assert!(info.contains("rows         412\n"), "{info}");
        assert!(info.contains("first line   3\n"), "{info}");
        assert!(info.contains("live from    90\n"), "{info}");
        let building = HistoryMetrics {
            progress: Some(0.25),
            ..metrics(HistoryState::Building, None)
        };
        let info = history_info_table(&building);
        assert!(info.contains("progress     25%"), "{info}");
        assert!(!info.contains("rows "), "{info}");
        let alt = HistoryMetrics {
            alt_screen: true,
            ..metrics(HistoryState::Disabled, None)
        };
        assert!(history_info_table(&alt).contains("alt screen"));
        // A page: the padding of a row is not printed, and the trailer says where to go on.
        let row = |seq, sub_wrap, text: &str| HistoryRow {
            seq,
            sub_wrap,
            wrapped_next: false,
            cells: text.len() as u32,
            runs: vec![HistoryRun {
                text: text.to_owned(),
                style: 0,
                link: None,
            }],
        };
        let page = HistoryPage {
            rows: vec![row(10, 0, "one   "), row(11, 0, "two")],
            styles: Vec::new(),
            links: Vec::new(),
            clamped: false,
            has_more_before: true,
            has_more_after: true,
            head_anchor: Some(HistoryAnchor {
                seq: 10,
                sub_wrap: 0,
            }),
            tail_anchor: Some(HistoryAnchor {
                seq: 11,
                sub_wrap: 0,
            }),
            first_visual_row: Some(20),
            total_visual_rows: Some(100),
            live_start_seq: 90,
        };
        assert_eq!(
            history_page_text(&page),
            "one\ntwo\n# rows 20..21 of 100\n# older: --before 10.0\n# newer: --after 11.0\n"
        );
        let empty = HistoryPage {
            rows: Vec::new(),
            clamped: true,
            has_more_before: false,
            has_more_after: false,
            head_anchor: None,
            tail_anchor: None,
            first_visual_row: None,
            total_visual_rows: None,
            ..page
        };
        let text = history_page_text(&empty);
        assert!(text.starts_with("# no rows\n"), "{text}");
        assert!(text.contains("oldest part"), "{text}");
        // A copy is printed like a read: the text with one newline at the end.
        let copied = |text: &str| {
            reply_table(&Reply::HistoryCopy(dogr_shell::commands::HistoryCopied {
                text: text.to_owned(),
            }))
        };
        assert_eq!(copied("a\nb"), "a\nb\n");
        assert_eq!(copied("a\n"), "a\n");
        // A search: one line per match, a control character in the preview does not break the line, and the end of the
        // window says how to go on or that the oldest line was reached.
        let hit = |seq, byte_start, sub_wrap, preview: &str| HistoryHit {
            seq,
            byte_start,
            byte_end: byte_start + 5,
            preview: preview.to_owned(),
            preview_start: 0,
            preview_end: 5,
            sub_wrap,
            visual_row: None,
        };
        let found = HistorySearchPage {
            items: vec![
                hit(50, 7, Some(1), "an error\there"),
                hit(40, 0, None, "error"),
            ],
            done: false,
            next_before: Some(HistoryCursor {
                seq: 40,
                byte_offset: 0,
            }),
            found: None,
            scanned_lines: 200,
        };
        assert_eq!(
            history_search_text(&found),
            "50:7  row 50.1  an error here\n40:0  error\n# scanned 200 lines; next: --before 40:0\n"
        );
        let last = HistorySearchPage {
            items: Vec::new(),
            done: true,
            next_before: None,
            found: Some(3),
            scanned_lines: 10,
        };
        assert_eq!(
            history_search_text(&last),
            "# 3 matches in the lines looked through\n# done: the oldest line was reached\n"
        );
    }

    #[test]
    fn a_reply_is_shown_for_a_person() {
        let terminal = dogr_shell::live::Terminal::Rex {
            session: "s".into(),
            block: "b".into(),
        };
        assert_eq!(reply_table(&Reply::Run(terminal)), "rex:s/b\n");
        assert_eq!(reply_table(&Reply::Kill), "done\n");
        assert_eq!(reply_table(&Reply::Ls(Vec::new())), "no terminals\n");
        // A text read from a terminal is printed as it is, with exactly one newline at the end.
        let read = |text: &str| {
            reply_table(&Reply::Read(dogr_shell::commands::ReadOutput {
                text: text.to_owned(),
                kind: dogr_shell::commands::ReadKind::Screen,
                complete: true,
                note: None,
            }))
        };
        assert_eq!(read("a\nb"), "a\nb\n");
        assert_eq!(read("a\n"), "a\n");
        assert_eq!(read(""), "\n");
        // A wait is one line (see `a_wait_answer_is_one_line`).
        assert_eq!(
            reply_table(&Reply::Wait(WaitOutcome {
                reason: WaitReason::Timeout,
                state: None,
                exit_code: None,
                signal: None,
                waited_ms: 1_500
            })),
            "reason=timeout waited=1.5s\n"
        );
        // A split prints the new terminal, a new window its id and its terminal, the rest is `done`.
        let rex = |block: &str| dogr_shell::live::Terminal::Rex {
            session: "s".to_owned(),
            block: block.to_owned(),
        };
        assert_eq!(
            reply_table(&Reply::Layout(LayoutResult::Split { terminal: rex("n") })),
            "rex:s/n\n"
        );
        assert_eq!(
            reply_table(&Reply::Layout(LayoutResult::NewWindow {
                window: "w".to_owned(),
                terminal: rex("m")
            })),
            "window w\nrex:s/m\n"
        );
        assert_eq!(reply_table(&Reply::Layout(LayoutResult::Swap)), "done\n");
        assert_eq!(
            commands_line(&[CommandName::Ls, CommandName::Kill]),
            "commands     ls kill\n"
        );
    }

    /// The current connection has a star; a redacted list has no addresses; `write` and `read-only` are shown.
    // TEST:render[connections_are_shown_with_a_star_on_the_current_one]
    #[test]
    fn connections_are_shown_with_a_star_on_the_current_one() {
        use crate::saved::SavedConnection;
        let mut saved = Saved::default();
        let make = |address: &str, write: bool| SavedConnection {
            kind: SavedKind::Rex,
            address: address.to_owned(),
            ssh_config: None,
            ssh_identity: None,
            write,
        };
        assert_eq!(connections_table(&saved, false), "no saved connections\n");
        saved.save("a", make("/tmp/a.sock", false)).unwrap();
        saved.save("lab", make("ssh://me@box", true)).unwrap();
        saved.select("a").unwrap();
        let text = connections_table(&saved, false);
        assert!(
            text.contains("* a    rex    read-only /tmp/a.sock"),
            "{text}"
        );
        assert!(
            text.contains("  lab  rex    write     ssh://me@box"),
            "{text}"
        );
        // A connection that keeps no address is the one of this computer.
        let mut here = make("", false);
        here.kind = SavedKind::Herdr;
        saved.save("hc", here).unwrap();
        saved.select("a").unwrap();
        let text = connections_table(&saved, false);
        assert!(text.contains("herdr  read-only (this computer)"), "{text}");
        let redacted = connections_table(&saved, true);
        assert!(!redacted.contains("box") && !redacted.contains("a.sock"));
        let value = connections_value(&saved, true);
        assert_eq!(value["current"], "a");
        assert_eq!(value["connections"]["lab"]["write"], true);
        assert!(value["connections"]["lab"].get("address").is_none());
        assert_eq!(
            connections_value(&saved, false)["connections"]["a"]["address"],
            "/tmp/a.sock"
        );
    }
}
