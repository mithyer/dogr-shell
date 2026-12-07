//! Table output of the command-line tool (design section 11): plain text for a person at a terminal.

use std::fmt::Write as _;

use dogr_shell::{
    ActivityState, BackendInfo, Capability, CapabilityScope, LinkState, Machine, Origin, Pane,
    RouteKind, SizeOwner, Tab, Workspace, World,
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
        };
        let _ = writeln!(out, "  {:<22} {scope}", capability_name(c.capability));
    }
    out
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

/// Writes the lines of one machine and everything under it.
fn machine_lines(out: &mut String, m: &Machine) {
    let origin = match m.origin {
        Origin::Host => "host",
        Origin::Proxied => "proxied",
    };
    let link = match &m.link {
        LinkState::Connected => "connected".to_string(),
        LinkState::Connecting => "connecting".to_string(),
        LinkState::NeedsLogin => "needs login".to_string(),
        LinkState::Unreachable => "unreachable".to_string(),
        LinkState::Other(text) => format!("other: {text}"),
    };
    let _ = write!(out, "machine {} ({origin}, {link}", m.name);
    if let Some(route) = &m.route {
        let kind = match &route.kind {
            RouteKind::Ssh => "ssh",
            RouteKind::Command => "command",
            RouteKind::Other(text) => text.as_str(),
        };
        let _ = write!(out, ", via {kind} {}", route.target);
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

/// Writes one pane on one line, indented by `indent` spaces.
fn pane_line(out: &mut String, p: &Pane, indent: usize) {
    let state = match p.activity.state {
        ActivityState::Idle => "idle",
        ActivityState::Working => "working",
        ActivityState::Blocked => "blocked",
        ActivityState::Done => "done",
        ActivityState::Unknown => "unknown",
    };
    let failed = if p.activity.failed { " (failed)" } else { "" };
    let size = p
        .size
        .map(|s| format!(" {}x{}", s.cols, s.rows))
        .unwrap_or_default();
    let owner = match p.size_owner {
        SizeOwner::Me => " size:me",
        SizeOwner::Other => " size:other",
        SizeOwner::Nobody => " size:nobody",
        SizeOwner::Unknown => "",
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
    let _ = writeln!(
        out,
        "{:indent$}pane {} {state}{failed}{size}{owner}{program}{cwd}{title}",
        "", p.id.0.native
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use dogr_shell::fixture::samples;

    /// The info table names every capability with its scope.
    #[test]
    fn info_table_lists_scopes() {
        let text = info_table(&samples::herdr_like().backend);
        assert!(text.contains("backend      herdr"));
        assert!(text.contains("automatic_replies"));
        assert!(text.contains("attachment"));
        assert!(text.contains("machine core-bbbb"));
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
}
