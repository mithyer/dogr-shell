//! Redaction of a world so that it can be shared (design section 11, `--redact`).
//!
//! Every text a person wrote or a machine reports about itself becomes a numbered placeholder. The same text
//! always gets the same placeholder inside one call, so the shape of the world (which pane is in which tab, which
//! folder two panes share, which label equals which name) stays readable. Ids are replaced as whole values, because
//! a native id can carry user text (a herdr-core space name, or the `box/` machine prefix of a terminal id).

use std::collections::HashMap;

use super::capability::{BackendInfo, CapabilityScope, ScopedCapability};
use super::ids::{ConnectionId, MachineId, ObjectId, PaneId, ScopedMachineId, TabId, WorkspaceId};
use super::world::{
    Foreground, Layer, Layout, LayoutNode, Machine, Pane, Route, RouteKind, Tab, Workspace, World,
};

impl World {
    /// Makes a copy of the world in which every personal text is a stable placeholder.
    ///
    /// Replaced: connection, machine, workspace, tab and pane ids; names, labels, titles, folders, hosts, route
    /// targets, link details, foreground arguments and label values. Kept: the shape of the world, states, sizes,
    /// times, versions, program names (the program's own reported name, such as an agent's), process names and ids,
    /// label keys, and the empty-versus-not-empty difference of a label value.
    ///
    /// Returns the redacted world. Placeholders are numbered in the order of first appearance, so the same world
    /// always gives the same output.
    // TEST:model_fixtures[redaction_hides_text_and_keeps_shape]
    pub fn redacted(&self) -> World {
        let mut r = Redactor::default();
        World {
            schema: self.schema.clone(),
            epoch: self.epoch,
            seq: self.seq,
            backend: r.backend(&self.backend),
            machines: self.machines.iter().map(|m| r.machine(m)).collect(),
        }
    }
}

/// The state of one redaction: which text got which placeholder.
#[derive(Default)]
pub(crate) struct Redactor {
    /// Placeholder for each `(category prefix, text)` pair.
    texts: HashMap<(&'static str, String), String>,
    /// How many placeholders each category prefix has handed out.
    counters: HashMap<&'static str, usize>,
    /// Placeholder for each whole object id, keyed by the kind of object and the full id.
    ids: HashMap<(&'static str, String), String>,
}

impl Redactor {
    /// Returns the placeholder for a text. An empty text stays empty, so "has a value" stays visible.
    ///
    /// * `prefix` - the category, which also starts the placeholder (`path` gives `path-1`).
    /// * `text` - the original text.
    pub(crate) fn text(&mut self, prefix: &'static str, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        let key = (prefix, text.to_string());
        if let Some(found) = self.texts.get(&key) {
            return found.clone();
        }
        let n = self.counters.entry(prefix).or_insert(0);
        *n += 1;
        let placeholder = format!("{prefix}-{n}");
        self.texts.insert(key, placeholder.clone());
        placeholder
    }

    /// Returns the placeholder for a whole id. The id is keyed by its debug form, which includes every part.
    pub(crate) fn id(&mut self, kind: &'static str, key: String) -> String {
        if let Some(found) = self.ids.get(&(kind, key.clone())) {
            return found.clone();
        }
        let n = self.counters.entry(kind).or_insert(0);
        *n += 1;
        let placeholder = format!("{kind}-{n}");
        self.ids.insert((kind, key), placeholder.clone());
        placeholder
    }

    /// Replaces a scoped machine id by placeholders for its connection and machine parts.
    fn machine_id(&mut self, id: &ScopedMachineId) -> ScopedMachineId {
        let connection = self.id("connection", id.connection.as_str().to_string());
        let machine = self.id("machine-id", id.machine.as_str().to_string());
        ScopedMachineId::new(ConnectionId::new(connection), MachineId::new(machine))
    }

    /// Replaces an object id: the machine part as above, the native text as one placeholder per whole object.
    fn object_id(&mut self, kind: &'static str, id: &ObjectId) -> ObjectId {
        let machine = self.machine_id(&id.machine);
        let key = format!("{:?}/{}", id.machine, id.native);
        ObjectId::new(machine, self.id(kind, key))
    }

    /// Replaces a workspace id.
    fn workspace_id(&mut self, id: &WorkspaceId) -> WorkspaceId {
        WorkspaceId(self.object_id("workspace-id", &id.0))
    }

    /// Replaces a pane id.
    fn pane_id(&mut self, id: &PaneId) -> PaneId {
        PaneId(self.object_id("pane-id", &id.0))
    }

    /// Replaces a tab id, keyed by its workspace and its own native text.
    fn tab_id(&mut self, id: &TabId) -> TabId {
        let workspace = self.workspace_id(&id.workspace);
        let key = format!("{:?}/{}", id.workspace, id.native);
        TabId::new(workspace, self.id("tab-id", key))
    }

    /// Keeps the capability list but replaces machine ids inside the scopes.
    fn backend(&mut self, info: &BackendInfo) -> BackendInfo {
        let capabilities = info
            .capabilities
            .iter()
            .map(|c| ScopedCapability {
                capability: c.capability,
                scope: match &c.scope {
                    CapabilityScope::Machine(id) => CapabilityScope::Machine(self.machine_id(id)),
                    other => other.clone(),
                },
            })
            .collect();
        BackendInfo {
            capabilities,
            ..info.clone()
        }
    }

    /// Redacts one machine and everything under it.
    pub(crate) fn machine(&mut self, m: &Machine) -> Machine {
        Machine {
            id: self.machine_id(&m.id),
            name: self.text("machine", &m.name),
            host: m.host.as_deref().map(|h| self.text("host", h)),
            origin: m.origin,
            route: m.route.as_ref().map(|r| Route {
                target: self.text("route", &r.target),
                kind: match &r.kind {
                    RouteKind::Other(text) => RouteKind::Other(self.text("kind", text)),
                    other => other.clone(),
                },
            }),
            link: m.link.clone(),
            link_detail: m.link_detail.as_deref().map(|d| self.text("detail", d)),
            version: m.version.clone(),
            temporary: m.temporary,
            workspaces: m.workspaces.iter().map(|w| self.workspace(w)).collect(),
            unplaced: m.unplaced.iter().map(|p| self.pane(p)).collect(),
        }
    }

    /// Redacts one workspace. A name and the label that equals it get the same placeholder.
    fn workspace(&mut self, w: &Workspace) -> Workspace {
        Workspace {
            id: self.workspace_id(&w.id),
            name: w.name.as_deref().map(|n| self.text("workspace", n)),
            label: self.text("workspace", &w.label),
            implicit: w.implicit,
            folder: w.folder.as_deref().map(|f| self.text("path", f)),
            tabs: w.tabs.iter().map(|t| self.tab(t)).collect(),
        }
    }

    /// Redacts one tab.
    fn tab(&mut self, t: &Tab) -> Tab {
        Tab {
            id: self.tab_id(&t.id),
            name: t.name.as_deref().map(|n| self.text("tab", n)),
            label: self.text("tab", &t.label),
            panes: t.panes.iter().map(|p| self.pane(p)).collect(),
            layout: t.layout.as_ref().map(|l| self.layout(l)),
        }
    }

    /// Redacts one pane. Program names and process names stay: they are what agents and the shell report.
    pub(crate) fn pane(&mut self, p: &Pane) -> Pane {
        Pane {
            id: self.pane_id(&p.id),
            name: p.name.as_deref().map(|n| self.text("name", n)),
            title: p.title.as_deref().map(|t| self.text("title", t)),
            cwd: p.cwd.as_deref().map(|c| self.text("path", c)),
            program: p.program.clone(),
            foreground: p.foreground.as_ref().map(|f| Foreground {
                name: f.name.clone(),
                argv: f.argv.iter().map(|a| self.text("arg", a)).collect(),
                cwd: f.cwd.as_deref().map(|c| self.text("path", c)),
                pid: f.pid,
            }),
            activity: p.activity,
            size: p.size,
            size_owner: p.size_owner,
            exited: p.exited,
            labels: p
                .labels
                .iter()
                .map(|(k, v)| (k.clone(), self.text("value", v)))
                .collect(),
        }
    }

    /// Redacts the pane ids of a layout.
    fn layout(&mut self, l: &Layout) -> Layout {
        Layout {
            layers: l
                .layers
                .iter()
                .map(|layer| Layer {
                    kind: layer.kind,
                    minimized: layer.minimized,
                    zoomed: layer.zoomed.as_ref().map(|z| self.pane_id(z)),
                    bounds: layer.bounds,
                    tree: layer.tree.as_ref().map(|t| self.node(t)),
                })
                .collect(),
        }
    }

    /// Redacts the pane ids of a split tree.
    fn node(&mut self, n: &LayoutNode) -> LayoutNode {
        match n {
            LayoutNode::Pane { pane } => LayoutNode::Pane {
                pane: self.pane_id(pane),
            },
            LayoutNode::Split {
                axis,
                first_permille,
                first,
                second,
            } => LayoutNode::Split {
                axis: *axis,
                first_permille: *first_permille,
                first: Box::new(self.node(first)),
                second: Box::new(self.node(second)),
            },
        }
    }
}
