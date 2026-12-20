//! A backend that replays a recorded world, and the synthetic worlds that fixtures and the stub are made of.
//!
//! It is the stub of milestone 1 and a test double afterwards. Every text in [`samples`] is made up; nothing here
//! was read from a real computer.

use crate::backend::Backend;
use crate::error::{Error, ErrorKind};
use crate::model::{BackendInfo, World};

/// A backend that always answers with one fixed world.
// TEST:model_fixtures[fixture_backend_reports_bad_json, fixture_backend_replays_world]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixtureBackend {
    /// The world every call returns.
    world: World,
}

impl FixtureBackend {
    /// Makes a fixture backend from a world. The backend information is the world's own `backend` field.
    ///
    /// * `world` - the world to replay.
    ///
    /// Returns the backend.
    pub fn new(world: World) -> Self {
        Self { world }
    }

    /// Makes a fixture backend from the JSON of a world.
    ///
    /// * `json` - a world serialized by this library.
    ///
    /// Returns the backend. Fails with `ErrorKind::Protocol` when the text is not a world, and with
    /// `ErrorKind::Protocol` when the world breaks the rules of [`World::validate`].
    pub fn from_json(json: &str) -> Result<Self, Error> {
        let world: World = serde_json::from_str(json).map_err(|e| {
            // The parser's message names a position and a field, never the document's content.
            Error::new(ErrorKind::Protocol, format!("not a world document: {e}"))
        })?;
        if let Err(problems) = world.validate() {
            let first = problems.first().map(|p| p.to_string()).unwrap_or_default();
            return Err(Error::new(
                ErrorKind::Protocol,
                format!(
                    "invalid world ({} problem(s)); first: {first}",
                    problems.len()
                ),
            ));
        }
        Ok(Self::new(world))
    }
}

impl Backend for FixtureBackend {
    /// Returns the backend information stored in the fixture world.
    fn info(&self) -> Result<BackendInfo, Error> {
        Ok(self.world.backend.clone())
    }

    /// Returns a copy of the fixture world.
    fn world(&self) -> Result<World, Error> {
        Ok(self.world.clone())
    }
}

/// Synthetic worlds that follow the shapes the two backends produce. The golden files in `tests/golden` are
/// written from these builders, and the command-line tool's stub backend serves the first one.
///
/// Host names use the reserved `.invalid` domain and folders use `/work`; none of them exist.
pub mod samples {
    use std::collections::BTreeMap;

    use crate::model::*;

    /// Makes a capability confirmed for the whole connection.
    fn conn(capability: Capability) -> ScopedCapability {
        ScopedCapability {
            capability,
            scope: CapabilityScope::Connection,
        }
    }

    /// Makes a capability confirmed for one attachment only.
    fn attach(capability: Capability) -> ScopedCapability {
        ScopedCapability {
            capability,
            scope: CapabilityScope::Attachment,
        }
    }

    /// Makes an activity with no timestamp.
    fn activity(state: ActivityState) -> Activity {
        Activity {
            state,
            failed: false,
            since: None,
            turn: None,
        }
    }

    /// Makes a plain pane that has only what every pane has.
    ///
    /// * `machine` - the machine the pane lives on.
    /// * `native` - the backend's own id text.
    /// * `state` - the reported activity.
    pub fn pane(machine: &ScopedMachineId, native: &str, state: ActivityState) -> Pane {
        Pane {
            id: PaneId::new(machine.clone(), native),
            name: None,
            title: None,
            cwd: None,
            program: None,
            foreground: None,
            activity: activity(state),
            size: Some(Size { cols: 80, rows: 24 }),
            size_owner: SizeOwner::Unknown,
            exited: None,
            labels: BTreeMap::new(),
        }
    }

    /// Makes a tab that holds some panes and has no layout of its own.
    fn tab(
        workspace: &WorkspaceId,
        native: &str,
        name: Option<&str>,
        label: &str,
        panes: Vec<Pane>,
    ) -> Tab {
        Tab {
            id: TabId::new(workspace.clone(), native),
            name: name.map(str::to_string),
            label: label.to_string(),
            panes,
            layout: None,
        }
    }

    /// Makes a machine with a good link and nothing in it.
    fn machine(id: &ScopedMachineId, name: &str, origin: Origin) -> Machine {
        Machine {
            id: id.clone(),
            name: name.to_string(),
            host: None,
            origin,
            route: None,
            link: LinkState::Connected,
            link_detail: None,
            version: Some("0.0.0-fixture".to_string()),
            temporary: false,
            workspaces: Vec::new(),
            unplaced: Vec::new(),
        }
    }

    /// The information of a herdr-core connection as it is documented today.
    fn herdr_info() -> BackendInfo {
        BackendInfo {
            kind: BackendKind::Herdr,
            version: "0.0.0-fixture".to_string(),
            generation: Some(1),
            revision: None,
            capabilities: vec![
                conn(Capability::TerminalAttach),
                conn(Capability::BinaryInput),
                conn(Capability::ObserveOnly),
                conn(Capability::Documents),
                conn(Capability::MachineAdmin),
                conn(Capability::MachineExec),
                conn(Capability::TerminalAdmin),
                conn(Capability::AgentStatus),
                conn(Capability::FileTransfer),
                attach(Capability::AutomaticReplies),
                attach(Capability::ResizeNotifications),
            ],
        }
    }

    /// A herdr-core connection with its own machine and two it reaches over ssh.
    ///
    /// It shows the hard cases of the model on purpose: the same native workspace id (`herdr-core`) and tab id
    /// (`herdr-core.1`) on two machines, an implicit workspace, a named space next to a derived label, a pane
    /// carrying the float label with a value and one carrying it with an empty value, a proxied terminal named like
    /// `box/t7`, a machine that needs a login and one that cannot be reached.
    ///
    /// Returns a world with epoch 1 and sequence 1.
    // TEST:model_fixtures[repeated_native_ids_stay_distinct, origin_and_route_tell_host_from_proxied, names_and_labels_stay_apart]
    pub fn herdr_like() -> World {
        let conn_id = ConnectionId::new("local");
        let host_id = ScopedMachineId::new(conn_id.clone(), MachineId::new("core-aaaa"));
        let box_id = ScopedMachineId::new(conn_id.clone(), MachineId::new("core-bbbb"));
        let far_id = ScopedMachineId::new(conn_id.clone(), MachineId::new("core-cccc"));
        let off_id = ScopedMachineId::new(conn_id, MachineId::new("core-dddd"));

        // The machine the connection runs on.
        let mut host = machine(&host_id, "studio", Origin::Host);
        let implicit = WorkspaceId::new(host_id.clone(), "herdr-core");
        let mut shell = pane(&host_id, "t1", ActivityState::Idle);
        shell.cwd = Some("/work".to_string());
        shell.foreground = Some(Foreground {
            name: Some("zsh".to_string()),
            argv: vec!["-zsh".to_string()],
            cwd: Some("/work".to_string()),
            pid: Some(1001),
        });
        host.workspaces.push(Workspace {
            id: implicit.clone(),
            name: None,
            label: "herdr-core".to_string(),
            implicit: true,
            folder: None,
            tabs: vec![tab(
                &implicit,
                "herdr-core.1",
                None,
                "herdr-core.1",
                vec![shell],
            )],
        });

        // A named space with two tabs: an agent that is working and a pane with an empty-valued float label.
        let demo = WorkspaceId::new(host_id.clone(), "demo");
        let mut agent = pane(&host_id, "t2", ActivityState::Working);
        agent.name = Some("builder".to_string());
        agent.title = Some("building the demo".to_string());
        agent.cwd = Some("/work/demo".to_string());
        agent.program = Some("agent-x".to_string());
        agent.activity.since = Some(1_700_000_000_000);
        agent.size_owner = SizeOwner::Me;
        agent
            .labels
            .insert("herdr.space".to_string(), "demo".to_string());
        agent
            .labels
            .insert("herdr.tab".to_string(), "main".to_string());
        let mut empty_float = pane(&host_id, "t3", ActivityState::Idle);
        empty_float.cwd = Some("/work/demo".to_string());
        empty_float
            .labels
            .insert("herdr.space".to_string(), "demo".to_string());
        empty_float
            .labels
            .insert("herdr.tab".to_string(), "logs".to_string());
        // An empty value does not count as the float label: this pane stays in its tab.
        empty_float
            .labels
            .insert("dogr.float".to_string(), String::new());
        host.workspaces.push(Workspace {
            id: demo.clone(),
            name: Some("demo".to_string()),
            label: "demo".to_string(),
            implicit: false,
            folder: Some("/work/demo".to_string()),
            tabs: vec![
                tab(&demo, "main", Some("main"), "main", vec![agent]),
                tab(&demo, "logs", Some("logs"), "logs", vec![empty_float]),
            ],
        });

        // A terminal with a non-empty float label sits outside every tab.
        let mut floating = pane(&host_id, "t9", ActivityState::Done);
        floating.title = Some("quick command".to_string());
        floating.exited = Some(Exit {
            exit_code: Some(0),
            signal: None,
        });
        floating
            .labels
            .insert("dogr.float".to_string(), "1".to_string());
        host.unplaced.push(floating);

        // A machine the host reaches over ssh. Its native workspace and tab ids repeat the host's.
        let mut remote = machine(&box_id, "box", Origin::Proxied);
        remote.host = Some("box.example.invalid".to_string());
        remote.route = Some(Route {
            target: "box.example.invalid".to_string(),
            kind: RouteKind::Ssh,
        });
        let remote_ws = WorkspaceId::new(box_id.clone(), "herdr-core");
        let mut remote_pane = pane(&box_id, "box/t7", ActivityState::Blocked);
        remote_pane.activity.failed = true;
        remote_pane.cwd = Some("/srv".to_string());
        remote.workspaces.push(Workspace {
            id: remote_ws.clone(),
            name: None,
            label: "herdr-core".to_string(),
            implicit: true,
            folder: None,
            tabs: vec![tab(
                &remote_ws,
                "herdr-core.1",
                None,
                "herdr-core.1",
                vec![remote_pane],
            )],
        });

        // Machines whose link is not good carry the reason and have no terminals.
        let mut needs_login = machine(&far_id, "far", Origin::Proxied);
        needs_login.host = Some("far.example.invalid".to_string());
        needs_login.route = Some(Route {
            target: "far.example.invalid".to_string(),
            kind: RouteKind::Ssh,
        });
        needs_login.link = LinkState::NeedsLogin;
        needs_login.link_detail = Some("login required".to_string());
        needs_login.version = None;
        let mut off = machine(&off_id, "off", Origin::Proxied);
        off.route = Some(Route {
            target: "tunnel-command --to off".to_string(),
            kind: RouteKind::Command,
        });
        off.link = LinkState::Unreachable;
        off.link_detail = Some("connection refused".to_string());
        off.version = None;
        off.temporary = true;

        let mut info = herdr_info();
        // The remote machine can run commands; the unreachable one cannot, so the scope is the machine, not the
        // connection.
        info.capabilities.push(ScopedCapability {
            capability: Capability::MachineExec,
            scope: CapabilityScope::Machine(box_id),
        });
        World::new(1, 1, info, vec![host, remote, needs_login, off])
    }

    /// A Rex connection with one session whose window has a tiled split, a floating pane and a detached block.
    ///
    /// Rex owns the layout, so the tab carries one. The block ids are `block:<id>` and the layout panes are all in
    /// the tab.
    ///
    /// Returns a world with epoch 1 and sequence 7.
    // TEST:model_fixtures[floating_and_detached_panes_are_kept]
    pub fn rex_like() -> World {
        let conn_id = ConnectionId::new("rex-local");
        let server = ScopedMachineId::new(conn_id, MachineId::new("rex-server-1"));
        let mut host = machine(&server, "studio", Origin::Host);
        let session = WorkspaceId::new(server.clone(), "session:s1");

        let left = pane(&server, "block:b1", ActivityState::Working);
        let mut right = pane(&server, "block:b2", ActivityState::Idle);
        right.cwd = Some("/work".to_string());
        let mut float = pane(&server, "block:b3", ActivityState::Idle);
        float.size = Some(Size { cols: 60, rows: 12 });
        let detached = pane(&server, "block:b4", ActivityState::Unknown);

        let layout = Layout {
            layers: vec![
                Layer {
                    kind: LayerKind::Tiled,
                    minimized: false,
                    zoomed: None,
                    bounds: None,
                    tree: Some(LayoutNode::Split {
                        axis: Axis::Horizontal,
                        first_permille: 500,
                        first: Box::new(LayoutNode::Pane {
                            pane: left.id.clone(),
                        }),
                        second: Box::new(LayoutNode::Pane {
                            pane: right.id.clone(),
                        }),
                    }),
                },
                Layer {
                    kind: LayerKind::Floating,
                    minimized: false,
                    zoomed: None,
                    bounds: Some(Bounds {
                        x: 600,
                        y: 100,
                        width: 300,
                        height: 400,
                    }),
                    tree: Some(LayoutNode::Pane {
                        pane: float.id.clone(),
                    }),
                },
            ],
        };
        let mut window = tab(
            &session,
            "window:w1",
            None,
            "window 1",
            vec![left, right, float],
        );
        window.layout = Some(layout);
        host.workspaces.push(Workspace {
            id: session,
            name: Some("main".to_string()),
            label: "main".to_string(),
            implicit: false,
            folder: None,
            tabs: vec![window],
        });
        host.unplaced.push(detached);

        let info = BackendInfo {
            kind: BackendKind::Rex,
            version: "0.0.0-fixture".to_string(),
            generation: None,
            revision: Some(19),
            capabilities: vec![
                conn(Capability::TerminalAttach),
                conn(Capability::RestoreSnapshot),
                conn(Capability::ObserveOnly),
                conn(Capability::StreamResume),
                conn(Capability::ResizeNotifications),
                conn(Capability::LayoutServerOwned),
                conn(Capability::AgentStatus),
                conn(Capability::FileTransfer),
            ],
        };
        World::new(1, 7, info, vec![host])
    }

    /// The same herdr-core reached over two connections, as when a person adds a machine directly and also through
    /// another computer. The machine ids are equal; the connection ids differ.
    ///
    /// Returns the two worlds, the direct one first.
    // TEST:model_fixtures[same_core_on_two_connections_merges_by_concatenation]
    pub fn same_core_twice() -> Vec<World> {
        let mut direct = herdr_like();
        let mut via = herdr_like();
        direct.machines.truncate(1);
        via.machines.truncate(1);
        let rename = |world: &mut World, connection: &str| {
            // Rebuild every id of the world under the new connection id by round-tripping through JSON text,
            // which keeps this helper free of a second copy of the tree walk.
            let text = serde_json::to_string(world).expect("a world serializes");
            let text = text.replace(
                "\"connection\":\"local\"",
                &format!("\"connection\":\"{connection}\""),
            );
            *world = serde_json::from_str(&text).expect("the renamed world still parses");
        };
        rename(&mut direct, "direct");
        rename(&mut via, "via-ssh");
        vec![direct, via]
    }
}
