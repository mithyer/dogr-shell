//! The cross-backend model fixtures of design section 13. Every world here is synthetic.
//!
//! Set `UPDATE_GOLDEN=1` to rewrite the golden files from the builders after a deliberate model change, then
//! review the diff.

use std::collections::HashSet;
use std::path::PathBuf;

use dogr_shell::change::{Change, ChangeQueue, OwnedActivityChange, activity_changes};
use dogr_shell::fixture::samples;
use dogr_shell::*;

/// Returns the path of a golden file.
fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name)
}

/// Finds a machine by its native id text.
fn machine<'a>(world: &'a World, native: &str) -> &'a Machine {
    world
        .machines
        .iter()
        .find(|m| m.id.machine.as_str() == native)
        .expect("machine exists")
}

/// Finds a pane by its native id text.
fn pane<'a>(world: &'a World, native: &str) -> &'a Pane {
    world
        .panes()
        .find(|p| p.id.0.native == native)
        .expect("pane exists")
}

/// Every sample world is consistent.
#[test]
fn sample_worlds_validate() {
    for world in [samples::herdr_like(), samples::rex_like()] {
        assert_eq!(world.validate(), Ok(()));
    }
}

/// The golden files are exactly what the builders write.
#[test]
fn golden_files_match_builders() {
    for (name, world) in [
        ("herdr_like.json", samples::herdr_like()),
        ("rex_like.json", samples::rex_like()),
    ] {
        let mut text = serde_json::to_string_pretty(&world).unwrap();
        text.push('\n');
        let path = golden_path(name);
        if std::env::var_os("UPDATE_GOLDEN").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &text).unwrap();
        }
        let on_disk = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{name}: {e}; run with UPDATE_GOLDEN=1"));
        assert_eq!(on_disk, text, "{name} differs from the builder");
    }
}

/// Reading a golden file gives back the builder's world.
#[test]
fn golden_files_round_trip() {
    for (name, world) in [
        ("herdr_like.json", samples::herdr_like()),
        ("rex_like.json", samples::rex_like()),
    ] {
        let text = std::fs::read_to_string(golden_path(name)).unwrap();
        let parsed: World = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, world, "{name}");
        // A second round trip through compact JSON changes nothing.
        let again: World = serde_json::from_str(&serde_json::to_string(&parsed).unwrap()).unwrap();
        assert_eq!(again, world);
    }
}

/// An absent value is absent from the JSON; `null` never appears.
#[test]
fn unknown_values_are_absent_not_null() {
    for world in [samples::herdr_like(), samples::rex_like()] {
        let text = serde_json::to_string(&world).unwrap();
        assert!(!text.contains("null"), "a null leaked into the output");
    }
}

/// The same native ids on different machines are different objects.
#[test]
fn repeated_native_ids_stay_distinct() {
    let world = samples::herdr_like();
    let host_ws = &machine(&world, "core-aaaa").workspaces[0];
    let box_ws = &machine(&world, "core-bbbb").workspaces[0];
    // Both machines have a workspace `herdr-core` with a tab `herdr-core.1`.
    assert_eq!(host_ws.id.0.native, box_ws.id.0.native);
    assert_ne!(host_ws.id, box_ws.id);
    assert_eq!(host_ws.tabs[0].id.native, box_ws.tabs[0].id.native);
    assert_ne!(host_ws.tabs[0].id, box_ws.tabs[0].id);
    // A tab id repeats inside different workspaces too: `main` of two workspaces is not one tab.
    let a = TabId::new(
        WorkspaceId::new(host_ws.id.0.machine.clone(), "one"),
        "main",
    );
    let b = TabId::new(
        WorkspaceId::new(host_ws.id.0.machine.clone(), "two"),
        "main",
    );
    assert_ne!(a, b);
    let ids: HashSet<_> = world.panes().map(|p| p.id.clone()).collect();
    assert_eq!(ids.len(), world.panes().count());
}

/// A core that appears on two connections gives two machines; concatenation keeps every id unique.
#[test]
fn same_core_on_two_connections_merges_by_concatenation() {
    let worlds = samples::same_core_twice();
    let (direct, via) = (&worlds[0], &worlds[1]);
    assert_eq!(
        direct.machines[0].id.machine, via.machines[0].id.machine,
        "same core"
    );
    assert_ne!(
        direct.machines[0].id, via.machines[0].id,
        "different connection"
    );
    // Merge by concatenating the machine lists, as the caller does.
    let mut merged = direct.clone();
    merged.machines.extend(via.machines.clone());
    assert_eq!(merged.validate(), Ok(()));
    assert_eq!(merged.machines.len(), 2);
    // The terminals of the two views of one core are not mistaken for one terminal.
    let ids: HashSet<_> = merged.panes().map(|p| p.id.clone()).collect();
    assert_eq!(ids.len(), merged.panes().count());
}

/// `origin` and `route` tell the connection's own host from a machine it reaches, without looking at names.
#[test]
fn origin_and_route_tell_host_from_proxied() {
    let world = samples::herdr_like();
    let host = machine(&world, "core-aaaa");
    assert_eq!(host.origin, Origin::Host);
    assert!(host.route.is_none());
    let remote = machine(&world, "core-bbbb");
    assert_eq!(remote.origin, Origin::Proxied);
    assert_eq!(remote.route.as_ref().unwrap().kind, RouteKind::Ssh);
    // A terminal named like `box/t7` belongs to the proxied machine whatever its text looks like.
    let remote_pane = pane(&world, "box/t7");
    assert_eq!(remote_pane.id.0.machine, remote.id);
    // The link state and its reason are kept apart from the route.
    let far = machine(&world, "core-cccc");
    assert_eq!(far.link, LinkState::NeedsLogin);
    assert_eq!(far.link_detail.as_deref(), Some("login required"));
    let off = machine(&world, "core-dddd");
    assert_eq!(off.route.as_ref().unwrap().kind, RouteKind::Command);
    assert!(off.temporary);
}

/// A name is set only when the backend names the object; the label is always there.
#[test]
fn names_and_labels_stay_apart() {
    let world = samples::herdr_like();
    let host = machine(&world, "core-aaaa");
    let implicit = &host.workspaces[0];
    assert!(implicit.implicit);
    assert_eq!(implicit.name, None);
    assert!(!implicit.label.is_empty());
    let demo = &host.workspaces[1];
    assert!(!demo.implicit);
    assert_eq!(demo.name.as_deref(), Some("demo"));
    assert_eq!(demo.label, "demo");
    // A pane has a name a person gave and a title the program printed; they are different fields.
    let agent = pane(&world, "t2");
    assert_eq!(agent.name.as_deref(), Some("builder"));
    assert_eq!(agent.title.as_deref(), Some("building the demo"));
    assert_eq!(agent.program.as_deref(), Some("agent-x"));
    assert_eq!(
        agent.foreground, None,
        "program and foreground are independent"
    );
    assert_eq!(
        pane(&world, "t1").program,
        None,
        "an unknown program stays unknown"
    );
}

/// Floating layers and detached panes are kept as they are.
#[test]
fn floating_and_detached_panes_are_kept() {
    let world = samples::rex_like();
    let host = &world.machines[0];
    let tab = &host.workspaces[0].tabs[0];
    let layout = tab.layout.as_ref().expect("Rex owns the layout");
    assert_eq!(layout.layers.len(), 2);
    assert_eq!(layout.layers[0].kind, LayerKind::Tiled);
    assert_eq!(layout.layers[1].kind, LayerKind::Floating);
    assert!(layout.layers[1].bounds.is_some());
    // The detached block is in no tab but is still a pane of the world.
    assert_eq!(host.unplaced.len(), 1);
    assert!(world.panes().any(|p| p.id.0.native == "block:b4"));
    assert!(tab.panes.iter().all(|p| p.id.0.native != "block:b4"));
}

/// A label with an empty value does not make a pane unplaced; one with a value does.
#[test]
fn empty_label_value_is_not_a_label() {
    let world = samples::herdr_like();
    let empty = pane(&world, "t3");
    assert!(
        empty.labels.contains_key("dogr.float"),
        "the key is present"
    );
    assert!(
        !empty.has_label("dogr.float"),
        "an empty value is not a label"
    );
    let host = machine(&world, "core-aaaa");
    assert!(
        host.workspaces[1].tabs[1]
            .panes
            .iter()
            .any(|p| p.id == empty.id),
        "it stays in its tab"
    );
    assert!(host.unplaced.iter().all(|p| p.has_label("dogr.float")));
    assert!(!pane(&world, "t1").has_label("dogr.float"));
}

/// Capabilities keep the scope at which the backend confirmed them.
#[test]
fn capability_scopes_are_kept_apart() {
    let world = samples::herdr_like();
    let info = &world.backend;
    assert!(info.supports(Capability::TerminalAttach));
    // Confirmed only for one attachment: not a capability of the whole connection.
    assert!(!info.supports(Capability::AutomaticReplies));
    assert!(info.confirmed(Capability::AutomaticReplies, &CapabilityScope::Attachment));
    // Confirmed in addition for one machine: the connection-level answer is still its own entry.
    let box_scope = CapabilityScope::Machine(machine(&world, "core-bbbb").id.clone());
    assert!(info.confirmed(Capability::MachineExec, &box_scope));
    assert!(info.supports(Capability::MachineExec));
    // Rex does not claim what herdr-core has.
    let rex = samples::rex_like().backend;
    assert!(rex.supports(Capability::RestoreSnapshot));
    assert!(rex.supports(Capability::LayoutServerOwned));
    assert!(!rex.supports(Capability::BinaryInput));
    assert!(!rex.supports(Capability::Documents));
}

/// A Working-to-Done change is delivered through the change queue even when the world slot would skip it.
#[test]
fn working_to_done_is_delivered_through_the_change_queue() {
    let before = samples::herdr_like();
    let mut during = before.clone();
    during.seq = 2;
    set_state(&mut during, "t2", ActivityState::Done);
    let mut after = during.clone();
    after.seq = 3;
    set_state(&mut after, "t2", ActivityState::Working);

    let mut queue = ChangeQueue::new(8);
    for (old, new) in [(&before, &during), (&during, &after)] {
        for change in activity_changes(old, new) {
            queue.push(Change::Activity(OwnedActivityChange::from(change)));
        }
    }
    // A reader of only the newest world sees Working again and no trace of the Done in between.
    assert_eq!(pane(&after, "t2").activity.state, ActivityState::Working);
    let Some(Change::Activity(first)) = queue.pop() else {
        panic!("first change")
    };
    assert_eq!(
        (first.from.state, first.to.state, first.seq),
        (ActivityState::Working, ActivityState::Done, 2)
    );
    let Some(Change::Activity(second)) = queue.pop() else {
        panic!("second change")
    };
    assert_eq!(
        (second.from.state, second.to.state, second.seq),
        (ActivityState::Done, ActivityState::Working, 3)
    );
    assert!(queue.pop().is_none());
}

/// Sets one pane's state in a world.
fn set_state(world: &mut World, native: &str, state: ActivityState) {
    for machine in &mut world.machines {
        for pane in machine
            .workspaces
            .iter_mut()
            .flat_map(|w| w.tabs.iter_mut().flat_map(|t| t.panes.iter_mut()))
            .chain(machine.unplaced.iter_mut())
        {
            if pane.id.0.native == native {
                pane.activity.state = state;
            }
        }
    }
}

/// Worlds of different epochs are never compared, and structure changes are not activity changes.
#[test]
fn changes_ignore_other_epochs_and_structure() {
    let a = samples::herdr_like();
    let mut b = a.clone();
    b.epoch = 2;
    set_state(&mut b, "t2", ActivityState::Done);
    assert!(
        activity_changes(&a, &b).is_empty(),
        "a native id may name another terminal after an epoch change"
    );
    let mut c = a.clone();
    c.machines[0].unplaced.clear();
    assert!(
        activity_changes(&a, &c).is_empty(),
        "a pane that disappears is not an activity change"
    );
}

/// A full queue keeps what it has, adds one gap marker and refuses changes until the marker is taken.
#[test]
fn change_queue_is_bounded_and_marks_the_gap() {
    let world = samples::herdr_like();
    let make = |seq: u64| {
        let mut n = world.clone();
        n.seq = seq;
        set_state(
            &mut n,
            "t2",
            if seq.is_multiple_of(2) {
                ActivityState::Done
            } else {
                ActivityState::Working
            },
        );
        n
    };
    let mut queue = ChangeQueue::new(2);
    let mut previous = world.clone();
    let mut kept = 0;
    for seq in 2..8 {
        let next = make(seq);
        for change in activity_changes(&previous, &next) {
            if queue.push(Change::Activity(OwnedActivityChange::from(change))) {
                kept += 1;
            }
        }
        previous = next;
    }
    assert_eq!(kept, 2, "only the capacity is kept");
    assert_eq!(queue.len(), 3, "two changes and one gap marker");
    assert!(matches!(queue.pop(), Some(Change::Activity(_))));
    assert!(matches!(queue.pop(), Some(Change::Activity(_))));
    assert_eq!(queue.pop(), Some(Change::Gap));
    assert!(queue.is_empty());
    // After the marker is taken the queue accepts changes again.
    assert!(queue.push(Change::Resync));
    assert_eq!(queue.pop(), Some(Change::Resync));
}

/// A world that breaks the rules is reported with every problem.
#[test]
fn validate_rejects_broken_worlds() {
    let mut world = samples::herdr_like();
    world.schema = "other/9".to_string();
    let dup = world.machines[0].clone();
    world.machines.push(dup);
    world.machines[0].workspaces[0].tabs[0].panes[0].size = Some(Size { cols: 0, rows: 24 });
    let problems = world.validate().unwrap_err();
    assert!(
        problems
            .iter()
            .any(|p| matches!(p, ValidationProblem::UnknownSchema(_)))
    );
    assert!(
        problems
            .iter()
            .any(|p| matches!(p, ValidationProblem::DuplicateMachine(_)))
    );
    assert!(
        problems
            .iter()
            .any(|p| matches!(p, ValidationProblem::DuplicatePane(_)))
    );
    assert!(
        problems
            .iter()
            .any(|p| matches!(p, ValidationProblem::ZeroSize(_)))
    );

    // A pane filed under the wrong machine, and a layout that names a pane of another tab.
    let mut moved = samples::herdr_like();
    let stray = moved.machines[1].workspaces[0].tabs[0].panes[0].clone();
    moved.machines[0].unplaced.push(stray);
    let problems = moved.validate().unwrap_err();
    assert!(
        problems
            .iter()
            .any(|p| matches!(p, ValidationProblem::PaneOnWrongMachine(_)))
    );
    let mut rex = samples::rex_like();
    let outsider = rex.machines[0].unplaced[0].id.clone();
    rex.machines[0].workspaces[0].tabs[0]
        .layout
        .as_mut()
        .unwrap()
        .layers[1]
        .tree = Some(LayoutNode::Pane { pane: outsider });
    let problems = rex.validate().unwrap_err();
    assert!(
        problems
            .iter()
            .any(|p| matches!(p, ValidationProblem::LayoutNamesMissingPane { .. }))
    );
    // Problem texts name native ids only.
    for p in problems {
        assert!(!p.to_string().contains("studio"));
    }
}

/// The fixture backend answers from its world and says why a document is bad.
#[test]
fn fixture_backend_replays_world() {
    let world = samples::herdr_like();
    let backend = FixtureBackend::new(world.clone());
    assert_eq!(backend.world().unwrap(), world);
    assert_eq!(backend.info().unwrap(), world.backend);
    // The trait is object safe: a caller can hold the backend chosen at run time.
    let boxed: Box<dyn Backend> = Box::new(backend);
    assert_eq!(boxed.info().unwrap().kind, BackendKind::Herdr);
    let from_json = FixtureBackend::from_json(&serde_json::to_string(&world).unwrap()).unwrap();
    assert_eq!(from_json.world().unwrap(), world);
}

/// A document that is not a world, or a world with broken ids, is a protocol error with no document text in it.
#[test]
fn fixture_backend_reports_bad_json() {
    let error = FixtureBackend::from_json("{\"secret\": \"hunter2\"").unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    assert!(!error.message.contains("hunter2"));
    let mut broken = samples::herdr_like();
    broken.machines.push(broken.machines[0].clone());
    let error = FixtureBackend::from_json(&serde_json::to_string(&broken).unwrap()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Protocol);
    assert!(error.message.contains("invalid world"));
}

/// An error serializes to a stable shape that a client can branch on.
#[test]
fn error_has_a_stable_json_shape() {
    let error = Error::new(ErrorKind::Conflict, "version moved")
        .with_backend_code(-32010)
        .with_backend_kind("version_conflict")
        .with_action(ActionRequired::NameTaken);
    let json = serde_json::to_value(&error).unwrap();
    assert_eq!(json["kind"], "conflict");
    assert_eq!(json["backend_code"], -32010);
    assert_eq!(json["action"], "name_taken");
    let back: Error = serde_json::from_value(json).unwrap();
    assert_eq!(back, error);
    let plain = serde_json::to_value(Error::new(ErrorKind::Closed, "gone")).unwrap();
    assert!(plain.get("backend_code").is_none() && plain.get("action").is_none());
}

/// Redaction hides every personal text, keeps the shape, and gives the same output twice.
#[test]
fn redaction_hides_text_and_keeps_shape() {
    for world in [samples::herdr_like(), samples::rex_like()] {
        let redacted = world.redacted();
        assert_eq!(
            redacted.validate(),
            Ok(()),
            "a redacted world is still consistent"
        );
        let text = serde_json::to_string(&redacted).unwrap();
        // Program names, versions and label keys stay; every text below must be gone.
        for secret in [
            "studio",
            "demo",
            "builder",
            "building",
            "/work",
            "/srv",
            "example.invalid",
            "quick command",
            "login required",
            "connection refused",
            "tunnel-command",
            "core-",
            "-zsh",
            "box/",
            "rex-server",
            "session:",
            "window:",
            "block:",
        ] {
            assert!(!text.contains(secret), "{secret} leaked");
        }
        // Short words are checked as whole JSON strings, so that they cannot match inside a placeholder.
        for secret in ["box", "far", "off", "local", "rex-local", "t1", "t7"] {
            assert!(!text.contains(&format!("\"{secret}\"")), "{secret} leaked");
        }
        // Same input, same output.
        assert_eq!(redacted, world.redacted());
        // The shape is untouched.
        assert_eq!(redacted.panes().count(), world.panes().count());
        let states: Vec<_> = world.panes().map(|p| p.activity).collect();
        assert_eq!(
            states,
            redacted.panes().map(|p| p.activity).collect::<Vec<_>>()
        );
    }
    let world = samples::herdr_like();
    let redacted = world.redacted();
    // A label that equals a name keeps equal; a folder shared by two panes stays shared.
    let demo = &redacted.machines[0].workspaces[1];
    assert_eq!(demo.name.as_deref(), Some(demo.label.as_str()));
    assert_eq!(
        pane(&redacted, "pane-id-2").cwd,
        pane(&redacted, "pane-id-3").cwd
    );
    // The difference between an empty and a non-empty label value survives.
    assert_eq!(pane(&redacted, "pane-id-3").labels["dogr.float"], "");
    assert!(pane(&redacted, "pane-id-3").labels["herdr.space"].starts_with("value-"));
    // Program names are what the agent reports about itself and stay.
    assert_eq!(
        pane(&redacted, "pane-id-2").program.as_deref(),
        Some("agent-x")
    );
    // A machine scope in the capability list follows the id replacement.
    assert!(redacted.backend.capabilities.iter().any(
        |c| matches!(&c.scope, CapabilityScope::Machine(id) if id == &redacted.machines[1].id)
    ));
}

/// The herdr family is told from Rex by the protocol it speaks, not by a name: herdr-core and dogr-backend share one
/// adapter, and Rex has its own.
// TEST:model_fixtures[the_herdr_family_is_told_apart_from_rex]
#[test]
fn the_herdr_family_is_told_apart_from_rex() {
    assert!(BackendKind::Herdr.speaks_herdr());
    assert!(BackendKind::DogrBackend.speaks_herdr());
    assert!(!BackendKind::Rex.speaks_herdr());
    assert_eq!(BackendKind::DogrBackend.as_str(), "dogr_backend");
    // The text form in a fixture or a record is the same snake case.
    assert_eq!(
        serde_json::to_string(&BackendKind::DogrBackend).unwrap(),
        "\"dogr_backend\""
    );
    let back: BackendKind = serde_json::from_str("\"dogr_backend\"").unwrap();
    assert_eq!(back, BackendKind::DogrBackend);
}
