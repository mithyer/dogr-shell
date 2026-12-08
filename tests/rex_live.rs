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

use std::time::{Duration, Instant};

use dogr_shell::rex::{RexConnection, Watch, WatchConfig};
use dogr_shell::{
    AckMode, AttachOptions, Attachment, CallOptions, ConnectionId, Input, OwnershipOutcome, Pane,
    ResizeOutcome, Size, SizeClaim, SizeOwner, StreamItem, World,
};
use rexcommon::isolated::IsolatedRex;
use serde_json::{Value, json};

/// How long a step may take before a test gives up.
const STEP: Duration = Duration::from_secs(20);
/// The terminal creator's shell flavor.
const SHELL: &str = "com.superlogical.terminal.shell";
/// The size every attach asks for.
const START: Size = Size {
    cols: 100,
    rows: 30,
};

/// A session the test made: its id and the id of its one terminal block.
struct Made {
    /// The session id.
    session: String,
    /// The block id of the terminal.
    block: String,
}

/// Creates a session with one window that holds one shell terminal.
///
/// * `conn` - the connection to create it on.
/// * `label` - the session label.
fn create_session(conn: &RexConnection, label: &str) -> Made {
    let result = conn
        .call(
            "session.create",
            json!({
                "label": label,
                "initial_windows": [{
                    "window_label": "live",
                    "layout": {"block": {"flavor": SHELL}}
                }]
            }),
            CallOptions::with_timeout(STEP),
        )
        .expect("session.create");
    let text = |value: &Value| value.as_str().expect("an id is text").to_owned();
    Made {
        session: text(&result["session_id"]),
        block: text(&result["initial_windows"][0]["block_ids"][0]),
    }
}

/// Starts the watch of a connection with the settings the desktop will use.
///
/// * `conn` - an open connection to the scratch server.
fn watch_of(conn: &RexConnection) -> Watch {
    let mut config = WatchConfig::new(ConnectionId::new("rex-live"), 1);
    config.machine_name = "scratch".to_owned();
    Watch::start(conn, config).expect("start the watch")
}

/// Waits until a world satisfies `done`.
///
/// * `watch` - the watch to read.
/// * `done` - the condition on the world.
/// * `what` - what is waited for, for the failure message.
fn world_until(watch: &Watch, done: impl Fn(&World) -> bool, what: &str) -> World {
    let end = Instant::now() + STEP;
    let mut seen = None;
    let mut last = watch.world();
    loop {
        if done(&last) {
            return last;
        }
        assert!(
            Instant::now() < end,
            "timed out waiting for {what}; last world: {}",
            serde_json::to_string(&last).unwrap()
        );
        if let Some(world) = watch.wait_newer(seen, Duration::from_millis(500)) {
            seen = Some((world.epoch, world.seq));
            last = world;
        }
    }
}

/// The pane of a block, when the world holds it.
///
/// * `world` - the world to look in.
/// * `block` - the block id.
fn pane_of<'a>(world: &'a World, block: &str) -> Option<&'a Pane> {
    world.panes().find(|p| p.id.0.native == block)
}

/// Who the world says owns the size of a block, `Unknown` when the world has no such pane.
///
/// * `world` - the world to look in.
/// * `block` - the block id.
fn owner_in(world: &World, block: &str) -> SizeOwner {
    pane_of(world, block).map_or(SizeOwner::Unknown, |p| p.size_owner)
}

/// What a test reads off an attachment: the output and the size changes so far.
struct Reader {
    /// The attachment being read.
    attachment: Attachment,
    /// All output bytes received so far.
    output: Vec<u8>,
    /// The size changes received so far, in order.
    sizes: Vec<(u16, u16)>,
}

impl Reader {
    /// Attaches to a block as a controller, like the desktop does.
    ///
    /// * `conn` - the connection to attach through.
    /// * `made` - the session and block.
    fn attach(conn: &RexConnection, made: &Made) -> Reader {
        let options = AttachOptions {
            ack: AckMode::Explicit,
            ..AttachOptions::default()
        };
        let attachment = conn
            .attach_block(
                &made.session,
                &made.block,
                START,
                &options,
                CallOptions::with_timeout(STEP),
            )
            .expect("attach to the block");
        Reader {
            attachment,
            output: Vec::new(),
            sizes: Vec::new(),
        }
    }

    /// Reads items until `done` is true of what was read, acknowledging every output item as the desktop does
    /// after its parser has taken it.
    ///
    /// * `done` - the condition on the reader.
    /// * `what` - what is waited for, for the failure message.
    fn until(&mut self, done: impl Fn(&Reader) -> bool, what: &str) {
        let end = Instant::now() + STEP;
        while !done(self) {
            assert!(
                Instant::now() < end,
                "timed out waiting for {what}; output so far: {:?}, sizes: {:?}",
                String::from_utf8_lossy(&self.output),
                self.sizes
            );
            match self.attachment.recv_timeout(Duration::from_millis(200)) {
                Ok(StreamItem::Output(bytes)) => {
                    self.attachment.handle().acknowledge(bytes.len());
                    self.output.extend_from_slice(&bytes);
                }
                Ok(StreamItem::Resize { cols, rows, .. }) => self.sizes.push((cols, rows)),
                Ok(StreamItem::Ended(reason)) => {
                    panic!("the stream ended while waiting for {what}: {reason:?}")
                }
                Ok(_) | Err(_) => {}
            }
        }
    }

    /// Whether the output holds this text.
    ///
    /// * `needle` - the text to look for.
    fn has(&self, needle: &str) -> bool {
        String::from_utf8_lossy(&self.output).contains(needle)
    }
}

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
