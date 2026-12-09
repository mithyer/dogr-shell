//! Live checks of the Rex adapter against a real Rex server.
//!
//! Every other Rex test talks to a scripted fake server, which can be wrong about the details the library depends
//! on. These tests start a server of their own and are ignored by default. Run them with the `rex` program of a
//! Rex installation (the one inside `Rex Server.rex`):
//!
//! ```text
//! DOGR_SHELL_REX="/path/to/Rex Server.rex/Contents/MacOS/rex" \
//!     cargo test --test rex_live -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! Isolation (design section 13): see `tests/rexcommon/isolated.rs`. A scratch folder `/tmp/dsr-<pid>` holds the
//! socket, the state, `HOME`, `ZDOTDIR` and every `XDG_*` folder, the server environment is built from a clean map,
//! and a check at the end that no process of the scratch server is left. No test touches a running Rex.
#![cfg(all(unix, feature = "rex"))]

mod rexcommon;

use std::time::Duration;

use dogr_shell::live::Live;
use dogr_shell::model::{Axis, LayerKind, LayoutNode};
use dogr_shell::rex::{Placement, RexLive, Side};
use dogr_shell::{
    ActionRequired, CallOptions, ConnectionId, ErrorKind, Input, OwnershipOutcome, ResizeOutcome,
    SizeClaim, SizeOwner, StreamItem, World,
};
use rexcommon::isolated::IsolatedRex;
use rexcommon::live::{Reader, STEP, create_session, owner_in, pane_of, watch_of, world_until};

/// The scratch server starts, says who it is, and the watch shows a session's terminal as a pane nobody owns.
// TEST:rex_live[the_first_world_shows_the_terminal]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn the_first_world_shows_the_terminal() {
    let mut rex = IsolatedRex::start();
    {
        let conn = rex.connect("dogr-live");
        assert!(conn.client_id().is_some(), "the welcome names the client");
        let made = create_session(&conn, "first");
        let watch = watch_of(&conn);
        let world = world_until(
            &watch,
            |w| pane_of(w, &made.block).is_some(),
            "the terminal in the world",
        );
        let pane = pane_of(&world, &made.block).unwrap();
        // The creator of a session is not the owner of the blocks it makes.
        assert_eq!(pane.size_owner, SizeOwner::Nobody);
        assert_eq!(world.machines.len(), 1, "the server is one machine");
        assert_eq!(
            watch.session_of(&made.block).as_deref(),
            Some(made.session.as_str())
        );
        drop(watch);
        conn.close();
    }
    assert_eq!(rex.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// A terminal attached as a controller shows its restore first, runs typed input and reports a resize.
// TEST:rex_live[a_shell_echoes_and_resizes]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn a_shell_echoes_and_resizes() {
    let mut rex = IsolatedRex::start();
    {
        let conn = rex.connect("dogr-live");
        let made = create_session(&conn, "echo");
        let mut reader = Reader::attach(&conn, &made);
        let handle = reader.attachment.handle().clone();
        // The first item is the restore, never output.
        match reader.attachment.recv_timeout(STEP) {
            Ok(StreamItem::Restore(_)) => {}
            other => panic!("the first item is the restore, got {other:?}"),
        }
        // The sum is computed by the shell: seeing the answer means the line was run, not just echoed back.
        handle
            .send(Input::Bytes(b"echo dogr-$((20+22))-live\r".to_vec()))
            .expect("send the line");
        reader.until(|r| r.has("dogr-42-live"), "the shell's answer");
        assert_eq!(handle.resize(120, 40), Ok(ResizeOutcome::Accepted));
        reader.until(|r| r.sizes.contains(&(120, 40)), "the new size");
        drop(reader);
        conn.close();
    }
    assert_eq!(rex.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// Claims, releases and the queue of waiting requests change who the world says owns the size.
// TEST:rex_live[the_size_owner_follows_the_claims]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn the_size_owner_follows_the_claims() {
    let mut rex = IsolatedRex::start();
    {
        let a = rex.connect("dogr-live-a");
        let b = rex.connect("dogr-live-b");
        let made = create_session(&a, "owners");
        let watch = watch_of(&a);
        let reader_a = Reader::attach(&a, &made);
        let reader_b = Reader::attach(&b, &made);
        let (ha, hb) = (
            reader_a.attachment.handle().clone(),
            reader_b.attachment.handle().clone(),
        );
        let owner = |expected: SizeOwner, what: &str| {
            world_until(&watch, |w| owner_in(w, &made.block) == expected, what);
        };
        owner(SizeOwner::Nobody, "nobody owning it at the start");

        // A takes it at once.
        assert_eq!(
            ha.claim_size(SizeClaim::Take),
            Ok(OwnershipOutcome::Accepted)
        );
        owner(SizeOwner::Me, "A owning it after a take");

        // B asks politely: A keeps it, and B waits in line.
        assert_eq!(
            hb.claim_size(SizeClaim::Request),
            Ok(OwnershipOutcome::Accepted)
        );
        std::thread::sleep(Duration::from_millis(500));
        watch.refresh();
        owner(SizeOwner::Me, "A still owning it while B waits");

        // A gives it up and the first one in line gets it.
        assert_eq!(ha.release_size(), Ok(OwnershipOutcome::Accepted));
        owner(SizeOwner::Other, "B owning it after A let go");

        // B takes the size it wants, and then A takes it back.
        assert_eq!(hb.resize(90, 25), Ok(ResizeOutcome::Accepted));
        assert_eq!(
            ha.claim_size(SizeClaim::Take),
            Ok(OwnershipOutcome::Accepted)
        );
        owner(SizeOwner::Me, "A owning it after taking it back");

        // Observed on Rex 1.0.1: B, whom the take pushed out, is next in line and gets the size back when A lets go.
        assert_eq!(ha.release_size(), Ok(OwnershipOutcome::Accepted));
        owner(SizeOwner::Other, "B owning it again after A let go");

        // A release with nobody in line leaves the block without an owner.
        assert_eq!(hb.release_size(), Ok(OwnershipOutcome::Accepted));
        owner(SizeOwner::Nobody, "nobody owning it after both let go");

        // The owner leaving the server gives the size back to nobody.
        assert_eq!(
            hb.claim_size(SizeClaim::Take),
            Ok(OwnershipOutcome::Accepted)
        );
        owner(SizeOwner::Other, "B owning it after a take");
        drop(reader_b);
        b.close();
        owner(SizeOwner::Nobody, "nobody owning it after B left");
        drop(reader_a);
        drop(watch);
        a.close();
    }
    assert_eq!(rex.shutdown(), Vec::<u32>::new(), "processes left behind");
}

/// The tiled split tree of the tab that holds `block`, written compactly: a pane is its name, a split is
/// `H<permille>(first,second)` for side by side and `V<permille>(first,second)` for one above the other.
///
/// * `world` - the world to read.
/// * `names` - the block ids the test knows, with the short name to print for each.
/// * `block` - a block of the tab.
///
/// Returns `None` when the world has no such tab or the tab has no tiled tree.
fn shape_of(world: &World, names: &[(&str, &str)], block: &str) -> Option<String> {
    fn write(node: &LayoutNode, names: &[(&str, &str)]) -> String {
        match node {
            LayoutNode::Pane { pane } => names
                .iter()
                .find(|(id, _)| *id == pane.0.native)
                .map_or_else(|| pane.0.native.clone(), |(_, name)| (*name).to_owned()),
            LayoutNode::Split {
                axis,
                first_permille,
                first,
                second,
            } => format!(
                "{}{first_permille}({},{})",
                if *axis == Axis::Horizontal { 'H' } else { 'V' },
                write(first, names),
                write(second, names)
            ),
        }
    }
    let tab = world
        .machines
        .iter()
        .flat_map(|m| &m.workspaces)
        .flat_map(|w| &w.tabs)
        .find(|t| t.panes.iter().any(|p| p.id.0.native == block))?;
    let layer = tab
        .layout
        .as_ref()?
        .layers
        .iter()
        .find(|l| l.kind == LayerKind::Tiled)?;
    layer.tree.as_ref().map(|tree| write(tree, names))
}

/// Every layout call changes the server's layout and the change comes back through the watch: a split, a second
/// split, a swap, a border move, a move into another split, a new window and the server's own refusals.
// TEST:rex_live[layout_edits_come_back_through_the_watch]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn layout_edits_come_back_through_the_watch() {
    let mut rex = IsolatedRex::start();
    {
        let live = RexLive::new(rex.connect("dogr-live"), ConnectionId::new("rex-live"));
        let call = || CallOptions::with_timeout(STEP);
        let made = create_session(live.connection(), "layout");
        let session = made.session.as_str();
        let b1 = made.block.clone();
        let watch = watch_of(live.connection());
        world_until(
            &watch,
            |w| pane_of(w, &b1).is_some(),
            "the first terminal in the world",
        );

        // One block split side by side, then its second part split top and bottom.
        let b2 = live
            .split_block(
                session,
                &b1,
                Placement::even(Axis::Horizontal, Side::After),
                call(),
            )
            .expect("split b1");
        let b3 = live
            .split_block(
                session,
                &b2,
                Placement::even(Axis::Vertical, Side::After).with_ratio(0.3),
                call(),
            )
            .expect("split b2");
        let names = [
            (b1.as_str(), "b1"),
            (b2.as_str(), "b2"),
            (b3.as_str(), "b3"),
        ];
        let expect = |shape: &str| {
            world_until(
                &watch,
                |w| shape_of(w, &names, &b1).as_deref() == Some(shape),
                shape,
            );
        };
        expect("H500(b1,V300(b2,b3))");

        // Two blocks trade places and nothing else changes.
        live.swap_blocks(session, &b1, &b3, call()).expect("swap");
        expect("H500(b3,V300(b2,b1))");

        // The border between the left part and the right part moves; any block of each side names it.
        live.resize_split(session, Axis::Horizontal, &b3, &b1, 0.7, call())
            .expect("resize");
        expect("H700(b3,V300(b2,b1))");

        // A block leaves its split and goes beside another: the split it left collapses.
        live.move_block(
            session,
            &b1,
            &b3,
            Placement::even(Axis::Vertical, Side::Before),
            call(),
        )
        .expect("move");
        expect("H700(V500(b1,b3),b2)");

        // A pair with no split of that direction between it is the server's own refusal.
        let refused = live
            .resize_split(session, Axis::Vertical, &b2, &b3, 0.5, call())
            .unwrap_err();
        assert_eq!(refused.kind, ErrorKind::Protocol);
        assert_eq!(refused.action, Some(ActionRequired::InvalidInput));

        // A new window is one more tab with one shell, and the first tab keeps its shape.
        let window = live.new_window(session, call()).expect("new window");
        let world = world_until(
            &watch,
            |w| pane_of(w, &window.block).is_some(),
            "the new window's terminal in the world",
        );
        let tabs: Vec<_> = world
            .machines
            .iter()
            .flat_map(|m| &m.workspaces)
            .flat_map(|w| &w.tabs)
            .collect();
        assert_eq!(tabs.len(), 2, "one tab per window");
        assert_eq!(
            shape_of(&world, &names, &b1).as_deref(),
            Some("H700(V500(b1,b3),b2)")
        );

        drop(watch);
        live.close();
    }
    assert_eq!(rex.shutdown(), Vec::<u32>::new(), "processes left behind");
}
