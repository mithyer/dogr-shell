//! Runs the real `dgrs` binary against scratch backends it did not start itself (design section 13).
//!
//! The tests are ignored by default because they need the programs of real backends. Run them with:
//!
//! ```text
//! DOGR_SHELL_HC=/path/to/hc DOGR_SHELL_REX="/path/to/Rex Server.rex/Contents/MacOS/rex" \
//!     cargo test -p dogr-shell-cli --test live_cli -- --ignored --test-threads=1
//! ```
//!
//! Each test starts its own instance through `dogr_shell_cli::instance::Scratch` (a folder under `/tmp/dgr-`, a clean
//! environment, only its own processes stopped) and checks at the end that nothing is left behind. Nothing here
//! touches a running herdr-core or Rex.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Command, Output};

mod common;

use dogr_shell_cli::instance::{HC_VARIABLE, REX_VARIABLE, Scratch, resolve_program};
use dogr_shell_cli::source::{RexAddress, Source};

/// One run of the tool: the arguments, and the herdr-core socket to put in `HC_SOCKET` (there is no flag for a socket
/// path: a core at an exact path is reached the way `hc` reaches it).
struct Call {
    /// The arguments after the program name.
    args: Vec<String>,
    /// The value of `HC_SOCKET`, when the run is meant for a herdr-core at that path.
    hc_socket: Option<String>,
}

/// Runs the tool with arguments and returns what it did.
fn run(call: &Call) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dgrs"));
    command
        .args(common::behind_shell(&call.args))
        // The tool must not depend on the caller's environment.
        .env_remove("HC_SESSION")
        .env_remove("HC_SOCKET");
    if let Some(socket) = &call.hc_socket {
        command.env("HC_SOCKET", socket);
    }
    command.output().expect("the tool starts")
}

/// The path a source points at.
fn path_of(scratch: &Scratch) -> PathBuf {
    match scratch.source() {
        Source::Socket(path) | Source::Rex(RexAddress::Unix(path)) => path.clone(),
        other => panic!("not a socket source: {other:?}"),
    }
}

/// The flags that point the tool at a scratch backend, then the command.
///
/// * `scratch` - the instance.
/// * `command` - the command and its own arguments.
fn args_for(scratch: &Scratch, command: &[&str]) -> Call {
    let path = path_of(scratch).to_string_lossy().into_owned();
    let mut args: Vec<String> = command.iter().map(|s| (*s).to_owned()).collect();
    match scratch.source() {
        // The scratch core is at an exact path, so it is named as `hc` is: with `HC_SOCKET`.
        Source::Socket(_) => {
            args.push("--herdr".to_owned());
            Call {
                args,
                hc_socket: Some(path),
            }
        }
        _ => {
            args.push(format!("--rex={path}"));
            Call {
                args,
                hc_socket: None,
            }
        }
    }
}

/// Parses a run's standard output as lines of JSON.
fn json_lines(output: &Output) -> Vec<serde_json::Value> {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect()
}

/// A scratch herdr-core is shown by `info` and `world`, and `watch --count 1` prints exactly one world.
// TEST:live_cli[a_scratch_core_is_shown_and_watched]
#[test]
#[ignore = "needs an hc program: set DOGR_SHELL_HC"]
fn a_scratch_core_is_shown_and_watched() {
    let hc = resolve_program(None, HC_VARIABLE, "hc").unwrap();
    let mut scratch = Scratch::start_herdr(&hc).expect("start the scratch core");
    let info = json_lines(&run(&args_for(&scratch, &["info"])));
    assert_eq!(info.len(), 1);
    assert_eq!(info[0]["kind"], "herdr");
    // A running backend is set against the version the library was tested with. The scratch core is the program the
    // person named, so only the shape is checked: it may be a newer one than the tested one.
    assert_eq!(info[0]["tested"]["version"], "0.1.23");
    assert!(info[0]["tested"]["relation"].is_string(), "{}", info[0]);
    let world = json_lines(&run(&args_for(&scratch, &["world"])));
    assert_eq!(world[0]["schema"], "dogr-shell.world/1");
    assert_eq!(world[0]["backend"]["kind"], "herdr");
    let watched = json_lines(&run(&args_for(&scratch, &["watch", "--count", "1"])));
    assert_eq!(watched.len(), 1, "one world, then the command ends");
    assert_eq!(
        scratch.shutdown(),
        Vec::<u32>::new(),
        "processes left behind"
    );
}

/// A scratch Rex server is shown by `info` and `world`, and `watch --count 1` prints exactly one world.
// TEST:live_cli[a_scratch_rex_is_shown_and_watched]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn a_scratch_rex_is_shown_and_watched() {
    let rex = resolve_program(None, REX_VARIABLE, "rex").unwrap();
    let mut scratch = Scratch::start_rex(&rex).expect("start the scratch Rex server");
    let info = json_lines(&run(&args_for(&scratch, &["info"])));
    assert_eq!(info[0]["kind"], "rex");
    assert_eq!(info[0]["tested"]["version"], "1.0.1");
    assert_eq!(info[0]["tested"]["revision"], 31);
    assert!(info[0]["tested"]["relation"].is_string(), "{}", info[0]);
    let world = json_lines(&run(&args_for(&scratch, &["world"])));
    assert_eq!(world[0]["backend"]["kind"], "rex");
    assert_eq!(world[0]["machines"].as_array().unwrap().len(), 1);
    let watched = json_lines(&run(&args_for(&scratch, &["watch", "--count", "1"])));
    assert_eq!(watched.len(), 1);
    assert_eq!(
        scratch.shutdown(),
        Vec::<u32>::new(),
        "processes left behind"
    );
}

/// A socket nobody listens on is a failure with a message, and no output.
// TEST:live_cli[a_dead_socket_is_a_clean_failure]
#[test]
fn a_dead_socket_is_a_clean_failure() {
    let output = run(&Call {
        args: vec!["world".into(), "--herdr".into()],
        hc_socket: Some("/tmp/dgr-no-such-socket.sock".into()),
    });
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).starts_with("error: "));
}
