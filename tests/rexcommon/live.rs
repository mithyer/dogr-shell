//! What the live Rex tests share: the helpers that make a session, read the watch and read an attachment.
//!
//! Used by `tests/rex_live.rs` (a scratch server on a local socket) and `tests/rex_ssh_live.rs` (the same server
//! behind a scratch `sshd`), so both check the same behavior through different paths.
#![cfg(unix)]

use std::time::{Duration, Instant};

use dogr_shell::rex::{RexConnection, Watch, WatchConfig};
use dogr_shell::{
    AckMode, AttachOptions, Attachment, CallOptions, ConnectionId, Pane, Size, SizeOwner,
    StreamItem, World,
};
use serde_json::{Value, json};

/// How long a step may take before a test gives up.
pub const STEP: Duration = Duration::from_secs(20);
/// The terminal creator's shell flavor.
pub const SHELL: &str = "com.superlogical.terminal.shell";
/// The size every attach asks for.
pub const START: Size = Size {
    cols: 100,
    rows: 30,
};

/// A session the test made: its id and the id of its one terminal block.
pub struct Made {
    /// The session id.
    pub session: String,
    /// The block id of the terminal.
    pub block: String,
}

/// Creates a session with one window that holds one shell terminal.
///
/// * `conn` - the connection to create it on.
/// * `label` - the session label.
pub fn create_session(conn: &RexConnection, label: &str) -> Made {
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
pub fn watch_of(conn: &RexConnection) -> Watch {
    let mut config = WatchConfig::new(ConnectionId::new("rex-live"), 1);
    config.machine_name = "scratch".to_owned();
    Watch::start(conn, config).expect("start the watch")
}

/// Waits until a world satisfies `done`.
///
/// * `watch` - the watch to read.
/// * `done` - the condition on the world.
/// * `what` - what is waited for, for the failure message.
pub fn world_until(watch: &Watch, done: impl Fn(&World) -> bool, what: &str) -> World {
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
pub fn pane_of<'a>(world: &'a World, block: &str) -> Option<&'a Pane> {
    world.panes().find(|p| p.id.0.native == block)
}

/// Who the world says owns the size of a block, `Unknown` when the world has no such pane.
///
/// * `world` - the world to look in.
/// * `block` - the block id.
pub fn owner_in(world: &World, block: &str) -> SizeOwner {
    pane_of(world, block).map_or(SizeOwner::Unknown, |p| p.size_owner)
}

/// What a test reads off an attachment: the output and the size changes so far.
pub struct Reader {
    /// The attachment being read.
    pub attachment: Attachment,
    /// All output bytes received so far.
    pub output: Vec<u8>,
    /// The size changes received so far, in order.
    pub sizes: Vec<(u16, u16)>,
}

impl Reader {
    /// Attaches to a block as a controller, like the desktop does.
    ///
    /// * `conn` - the connection to attach through.
    /// * `made` - the session and block.
    pub fn attach(conn: &RexConnection, made: &Made) -> Reader {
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
    pub fn until(&mut self, done: impl Fn(&Reader) -> bool, what: &str) {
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
    pub fn has(&self, needle: &str) -> bool {
        String::from_utf8_lossy(&self.output).contains(needle)
    }
}
