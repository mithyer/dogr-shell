//! Consistency checks of a world (design section 5.2 and the fixture rules of section 13).
//!
//! A backend adapter builds a world from what the backend says. These checks catch an adapter bug, or a fixture
//! file edited by hand, before a client trusts the ids in it.

use std::collections::HashSet;
use std::fmt;

use super::ids::{PaneId, ScopedMachineId, TabId, WorkspaceId};
use super::world::{Layout, LayoutNode, Machine, Tab, WORLD_SCHEMA, World};

/// One way in which a world breaks the rules. The text of a problem names native ids only, never user text.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
// TEST:model_fixtures[validate_rejects_broken_worlds]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ValidationProblem {
    /// The document names a schema this version does not write.
    UnknownSchema(String),
    /// Two machines have the same id.
    DuplicateMachine(ScopedMachineId),
    /// Two workspaces have the same id.
    DuplicateWorkspace(WorkspaceId),
    /// Two tabs have the same id.
    DuplicateTab(TabId),
    /// Two panes have the same id.
    DuplicatePane(PaneId),
    /// A workspace sits under a machine other than the one its id names.
    WorkspaceOnWrongMachine(WorkspaceId),
    /// A tab sits under a workspace other than the one its id names.
    TabOnWrongWorkspace(TabId),
    /// A pane sits under a machine other than the one its id names.
    PaneOnWrongMachine(PaneId),
    /// A pane reports a grid with a zero side, which is not a size.
    ZeroSize(PaneId),
    /// A layout names a pane that is not in its tab.
    LayoutNamesMissingPane {
        /// The tab with the layout.
        tab: TabId,
        /// The pane that is not in the tab.
        pane: PaneId,
    },
}

impl fmt::Display for ValidationProblem {
    /// Writes a one-line description with native ids only.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownSchema(s) => write!(f, "unknown schema {s:?}"),
            Self::DuplicateMachine(id) => write!(f, "duplicate machine {:?}", id.machine.as_str()),
            Self::DuplicateWorkspace(id) => write!(f, "duplicate workspace {:?}", id.0.native),
            Self::DuplicateTab(id) => write!(f, "duplicate tab {:?}", id.native),
            Self::DuplicatePane(id) => write!(f, "duplicate pane {:?}", id.0.native),
            Self::WorkspaceOnWrongMachine(id) => {
                write!(f, "workspace {:?} is under another machine", id.0.native)
            }
            Self::TabOnWrongWorkspace(id) => {
                write!(f, "tab {:?} is under another workspace", id.native)
            }
            Self::PaneOnWrongMachine(id) => {
                write!(f, "pane {:?} is under another machine", id.0.native)
            }
            Self::ZeroSize(id) => write!(f, "pane {:?} has a zero-sized grid", id.0.native),
            Self::LayoutNamesMissingPane { tab, pane } => {
                write!(
                    f,
                    "layout of tab {:?} names pane {:?} which is not in it",
                    tab.native, pane.0.native
                )
            }
        }
    }
}

impl World {
    /// Checks that a world follows the rules of the model.
    ///
    /// The rules: the schema is the current one; machine, workspace, tab and pane ids are unique; every object sits
    /// under the machine or workspace its id names; a pane's grid has no zero side; a layout names only panes of its
    /// own tab.
    ///
    /// Returns `Ok(())` for a consistent world, else every problem found, in the order of the world.
    pub fn validate(&self) -> Result<(), Vec<ValidationProblem>> {
        let mut problems = Vec::new();
        if self.schema != WORLD_SCHEMA {
            problems.push(ValidationProblem::UnknownSchema(self.schema.clone()));
        }
        let mut machines = HashSet::new();
        let mut workspaces = HashSet::new();
        let mut tabs = HashSet::new();
        let mut panes = HashSet::new();
        for machine in &self.machines {
            if !machines.insert(&machine.id) {
                problems.push(ValidationProblem::DuplicateMachine(machine.id.clone()));
            }
            check_machine(
                machine,
                &mut workspaces,
                &mut tabs,
                &mut panes,
                &mut problems,
            );
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
    }
}

/// Checks one machine and records its ids in the world-wide sets.
///
/// * `machine` - the machine to check.
/// * `workspaces`, `tabs`, `panes` - the ids seen so far in the whole world, to find duplicates.
/// * `problems` - where problems are appended.
fn check_machine<'a>(
    machine: &'a Machine,
    workspaces: &mut HashSet<&'a WorkspaceId>,
    tabs: &mut HashSet<&'a TabId>,
    panes: &mut HashSet<&'a PaneId>,
    problems: &mut Vec<ValidationProblem>,
) {
    for workspace in &machine.workspaces {
        if workspace.id.0.machine != machine.id {
            problems.push(ValidationProblem::WorkspaceOnWrongMachine(
                workspace.id.clone(),
            ));
        }
        if !workspaces.insert(&workspace.id) {
            problems.push(ValidationProblem::DuplicateWorkspace(workspace.id.clone()));
        }
        for tab in &workspace.tabs {
            if tab.id.workspace != workspace.id {
                problems.push(ValidationProblem::TabOnWrongWorkspace(tab.id.clone()));
            }
            if !tabs.insert(&tab.id) {
                problems.push(ValidationProblem::DuplicateTab(tab.id.clone()));
            }
            for pane in &tab.panes {
                check_pane(machine, pane, panes, problems);
            }
            check_layout(tab, problems);
        }
    }
    for pane in &machine.unplaced {
        check_pane(machine, pane, panes, problems);
    }
}

/// Checks one pane: its machine, its uniqueness and its grid.
fn check_pane<'a>(
    machine: &Machine,
    pane: &'a super::world::Pane,
    panes: &mut HashSet<&'a PaneId>,
    problems: &mut Vec<ValidationProblem>,
) {
    if pane.id.0.machine != machine.id {
        problems.push(ValidationProblem::PaneOnWrongMachine(pane.id.clone()));
    }
    if !panes.insert(&pane.id) {
        problems.push(ValidationProblem::DuplicatePane(pane.id.clone()));
    }
    if let Some(size) = pane.size
        && (size.cols == 0 || size.rows == 0)
    {
        problems.push(ValidationProblem::ZeroSize(pane.id.clone()));
    }
}

/// Checks that every pane a tab's layout names is a pane of that tab.
fn check_layout(tab: &Tab, problems: &mut Vec<ValidationProblem>) {
    let Some(layout) = &tab.layout else { return };
    let own: HashSet<&PaneId> = tab.panes.iter().map(|p| &p.id).collect();
    for pane in layout_panes(layout) {
        if !own.contains(pane) {
            problems.push(ValidationProblem::LayoutNamesMissingPane {
                tab: tab.id.clone(),
                pane: pane.clone(),
            });
        }
    }
}

/// Lists every pane a layout names: the tree leaves and the zoomed panes of all layers.
fn layout_panes(layout: &Layout) -> Vec<&PaneId> {
    let mut out = Vec::new();
    for layer in &layout.layers {
        if let Some(zoomed) = &layer.zoomed {
            out.push(zoomed);
        }
        if let Some(tree) = &layer.tree {
            collect_leaves(tree, &mut out);
        }
    }
    out
}

/// Appends the pane of every leaf of a split tree, first child before second.
fn collect_leaves<'a>(node: &'a LayoutNode, out: &mut Vec<&'a PaneId>) {
    match node {
        LayoutNode::Pane { pane } => out.push(pane),
        LayoutNode::Split { first, second, .. } => {
            collect_leaves(first, out);
            collect_leaves(second, out);
        }
    }
}
