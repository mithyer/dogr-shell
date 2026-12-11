//! Live checks of Rex over SSH: the real `ssh` program and a real `sshd`, in front of a real Rex server.
//!
//! The pieces are the same scratch ones the other live tests use, plus a scratch `sshd` (see
//! `tests/rexcommon/sshd.rs`): a server of an ordinary user on a spare loopback port, its own keys, its own client
//! configuration, and a login wrapper that runs every command in the scratch environment. Nothing of the owner's
//! `~/.ssh` or running `sshd` is read or touched. The tests are ignored by default; run them with the `rex` program
//! of a Rex installation (the one inside `Rex Server.rex`):
//!
//! ```text
//! DOGR_SHELL_REX="/path/to/Rex Server.rex/Contents/MacOS/rex" \
//!     cargo test --test rex_ssh_live -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! Every test ends with the same check as the other live tests: no process of the scratch folders is left.
#![cfg(all(unix, feature = "rex"))]

mod rexcommon;

use std::time::{Duration, Instant};

use dogr_shell::rex::{LocalEnd, RemoteSocket, open_over_ssh};
use dogr_shell::{ActionRequired, ErrorKind, Input, ResizeOutcome, StreamItem};
use rexcommon::isolated::{IsolatedRex, RemoteEnv};
use rexcommon::live::{Reader, STEP, create_session, pane_of, watch_of, world_until};
use rexcommon::sshd::ScratchSshd;

/// What a stop of the scratch pieces must report: nothing left behind.
const NOTHING: Vec<u32> = Vec::new();

/// The whole world through a forward that ends in a Unix socket: a session, a watch, a shell that runs what is typed
/// and a resize, all over the tunnel; then the tunnel ends and nothing is left.
// TEST:rex_ssh_live[the_world_through_a_forward]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn the_world_through_a_forward() {
    world_through_a_forward(LocalEnd::Auto);
}

/// The same through a forward that ends in a port of `127.0.0.1`, which is what Windows uses (no Unix sockets there).
/// Run here with the real `ssh` and `sshd` of this system; the Windows `ssh` itself is not covered by it.
// TEST:rex_ssh_live[the_world_through_a_port_forward]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn the_world_through_a_port_forward() {
    world_through_a_forward(LocalEnd::Tcp);
}

/// The body of the two tests above.
///
/// # Parameters
/// - `end`: what the forward ends in on this computer.
fn world_through_a_forward(end: LocalEnd) {
    let mut rex = IsolatedRex::start();
    let mut sshd = ScratchSshd::start(&rex.remote_env());
    {
        let mut opts = sshd.tunnel_options(
            RemoteSocket::Path(rex.socket.to_string_lossy().into_owned()),
            sshd.ssh_options(),
        );
        opts.local_end = end;
        let over =
            open_over_ssh(&sshd.target(), opts, Default::default()).expect("open Rex over ssh");
        assert!(over.tunnel.is_up());
        assert!(
            over.connection.client_id().is_some(),
            "the welcome names the client"
        );

        let conn = &over.connection;
        let made = create_session(conn, "through-ssh");
        let watch = watch_of(conn);
        let world = world_until(
            &watch,
            |w| pane_of(w, &made.block).is_some(),
            "the terminal in the world",
        );
        assert_eq!(world.machines.len(), 1, "the server is one machine");

        let mut reader = Reader::attach(conn, &made);
        let handle = reader.attachment.handle().clone();
        match reader.attachment.recv_timeout(STEP) {
            Ok(StreamItem::Restore(_)) => {}
            other => panic!("the first item is the restore, got {other:?}"),
        }
        handle
            .send(Input::Bytes(b"echo dogr-$((20+22))-ssh\r".to_vec()))
            .expect("send the line");
        reader.until(
            |r| r.has("dogr-42-ssh"),
            "the shell's answer through the tunnel",
        );
        assert_eq!(handle.resize(120, 40), Ok(ResizeOutcome::Accepted));
        reader.until(|r| r.sizes.contains(&(120, 40)), "the new size");

        drop(reader);
        drop(watch);
        let socket = over.tunnel.local_socket().map(std::path::Path::to_owned);
        let port = over.tunnel.local_addr();
        assert_eq!(
            (socket.is_some(), port.is_some()),
            (end != LocalEnd::Tcp, end == LocalEnd::Tcp),
            "the forward ends where it was asked to"
        );
        over.close();
        if let Some(socket) = socket {
            assert!(!socket.exists(), "the local socket is removed");
        }
        if let Some(port) = port {
            // The listener went with `ssh`: nothing answers on the port any more.
            let end = Instant::now() + Duration::from_secs(5);
            while std::net::TcpStream::connect_timeout(&port, Duration::from_millis(200)).is_ok()
                && Instant::now() < end
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(
                std::net::TcpStream::connect_timeout(&port, Duration::from_millis(200)).is_err(),
                "the local port still answers"
            );
        }
    }
    assert_eq!(sshd.tunnel_folders(), Vec::<String>::new());
    assert_eq!(sshd.shutdown(), NOTHING, "sshd processes left behind");
    assert_eq!(rex.shutdown(), NOTHING, "rex processes left behind");
}

/// With no socket given, the status question of the other computer finds the server.
// TEST:rex_ssh_live[discovery_finds_the_scratch_socket]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn discovery_finds_the_scratch_socket() {
    let mut rex = IsolatedRex::start();
    let mut sshd = ScratchSshd::start(&rex.remote_env());
    {
        let opts = sshd.tunnel_options(RemoteSocket::Discover, sshd.ssh_options());
        let over =
            open_over_ssh(&sshd.target(), opts, Default::default()).expect("open Rex over ssh");
        // `/tmp` is a link on macOS: both sides are compared by their real place.
        let found = std::fs::canonicalize(over.tunnel.remote_socket()).expect("the socket exists");
        assert_eq!(found, std::fs::canonicalize(&rex.socket).unwrap());
        assert!(over.connection.client_id().is_some());
        over.close();
    }
    assert_eq!(sshd.shutdown(), NOTHING, "sshd processes left behind");
    assert_eq!(rex.shutdown(), NOTHING, "rex processes left behind");
}

/// Rex is installed on the other computer but no server runs: a typed answer, and discovery never starts one.
// TEST:rex_ssh_live[no_server_is_not_found]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn no_server_is_not_found() {
    let mut sshd = {
        // The remote folders live inside the sshd folder, which is removed with it. The sshd folder is made by
        // `start`, which also needs the remote home, so the remote one is made first next to it.
        let remote = RemoteEnv::without_server(&std::path::PathBuf::from(format!(
            "/tmp/dss-{}-remote",
            std::process::id()
        )));
        let sshd = ScratchSshd::start(&remote);
        let opts = sshd.tunnel_options(RemoteSocket::Discover, sshd.ssh_options());
        let error = open_over_ssh(&sshd.target(), opts, Default::default())
            .err()
            .expect("there is no server to find");
        assert_eq!(error.kind, ErrorKind::NotFound, "{error}");
        assert_eq!(error.action, None, "{error}");
        // The question did not start a server: no socket in the remote runtime folder.
        assert!(!remote.root.join("run/server.sock").exists());
        let _ = std::fs::remove_dir_all(&remote.root);
        sshd
    };
    assert_eq!(sshd.tunnel_folders(), Vec::<String>::new());
    assert_eq!(sshd.shutdown(), NOTHING, "sshd processes left behind");
}

/// A key the server does not know, and a host key that is not the one remembered: both are typed answers the
/// application can show, and neither leaves anything behind.
// TEST:rex_ssh_live[a_refused_login_has_a_typed_answer]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn a_refused_login_has_a_typed_answer() {
    let mut rex = IsolatedRex::start();
    let mut sshd = ScratchSshd::start(&rex.remote_env());
    {
        let path = RemoteSocket::Path(rex.socket.to_string_lossy().into_owned());
        // An unknown key.
        let opts = sshd.tunnel_options(path.clone(), sshd.ssh_options_with_key("stranger_key"));
        let error = open_over_ssh(&sshd.target(), opts, Default::default())
            .err()
            .expect("the key is not known");
        assert_eq!(error.action, Some(ActionRequired::AuthFailed), "{error}");
        // A different host key than the one remembered for that address.
        sshd.plant_wrong_host_key();
        let opts = sshd.tunnel_options(path.clone(), sshd.ssh_options());
        let error = open_over_ssh(&sshd.target(), opts, Default::default())
            .err()
            .expect("the host key changed");
        assert_eq!(error.action, Some(ActionRequired::HostKey), "{error}");
        // Neither message repeats the address, the account or the port.
        let text = error.to_string();
        assert!(!text.contains("127.0.0.1"), "{text}");
        assert!(!text.contains(&sshd.user), "{text}");
    }
    assert_eq!(sshd.tunnel_folders(), Vec::<String>::new());
    assert_eq!(sshd.shutdown(), NOTHING, "sshd processes left behind");
    assert_eq!(rex.shutdown(), NOTHING, "rex processes left behind");
}

/// A dropped link: the logins end under the tunnel, the tunnel notices, the connection closes, and a new tunnel to
/// the same server works.
// TEST:rex_ssh_live[a_lost_link_is_seen_and_a_new_one_works]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn a_lost_link_is_seen_and_a_new_one_works() {
    let mut rex = IsolatedRex::start();
    let mut sshd = ScratchSshd::start(&rex.remote_env());
    {
        let path = RemoteSocket::Path(rex.socket.to_string_lossy().into_owned());
        let opts = sshd.tunnel_options(path.clone(), sshd.ssh_options());
        let over =
            open_over_ssh(&sshd.target(), opts, Default::default()).expect("open Rex over ssh");
        assert!(over.tunnel.is_up());
        sshd.drop_logins();
        let closed = over
            .connection
            .wait_closed(Duration::from_secs(30))
            .expect("the connection learns that the link is gone");
        eprintln!("closed: {closed:?}");
        let end = Instant::now() + Duration::from_secs(10);
        while over.tunnel.is_up() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!over.tunnel.is_up(), "the tunnel notices that ssh ended");
        let dialer = over.tunnel.dialer();
        assert!(dialer.dial().is_err(), "a dead tunnel is not dialed");
        over.close();

        // The server did not notice anything: a new tunnel works at once.
        let opts = sshd.tunnel_options(path, sshd.ssh_options());
        let again = open_over_ssh(&sshd.target(), opts, Default::default()).expect("open it again");
        assert!(again.connection.client_id().is_some());
        again.close();
    }
    assert_eq!(sshd.tunnel_folders(), Vec::<String>::new());
    assert_eq!(sshd.shutdown(), NOTHING, "sshd processes left behind");
    assert_eq!(rex.shutdown(), NOTHING, "rex processes left behind");
}
