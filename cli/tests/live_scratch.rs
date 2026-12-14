//! Starts a kept scratch backend with the real `dgrs` binary, uses it from separate commands, and stops it by name
//! (design D30, safety).
//!
//! The tests are ignored by default because they need the programs of real backends. Run them with:
//!
//! ```text
//! DOGR_SHELL_HC=/path/to/hc DOGR_SHELL_REX="/path/to/Rex Server.rex/Contents/MacOS/rex" \
//!     cargo test -p dogr-shell-cli --test live_scratch -- --ignored --test-threads=1
//! ```
//!
//! Each test makes its own instance, names it by its id, and checks at the end that its folder and its processes are
//! gone. Nothing here touches a running herdr-core or Rex.
#![cfg(unix)]

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;

/// A program that stays when it is told to stop (it ignores the stop key and waits).
const STAYS: &str = "trap '' INT; while :; do sleep 1; done";

/// A fresh configuration folder for one test.
fn config(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("live-scratch-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs the tool with a configuration folder. The program variables of the caller stay, so a start finds the programs
/// that the person who runs the test named.
fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dgrs"))
        .args(common::behind_shell(args))
        .env("DGRS_CONFIG_DIR", dir)
        .env_remove("DGRS_BACKEND")
        .output()
        .expect("the tool starts")
}

/// The standard output of a command that worked, as one JSON value.
fn json(output: &Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("one JSON value")
}

/// The processes whose command line names a folder.
fn processes_naming(root: &str) -> Vec<String> {
    let out = Command::new("ps")
        .args(["-axo", "pid=,command="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.contains(root))
        .map(str::to_owned)
        .collect()
}

/// Starts a kept instance, uses it from separate commands and stops it by name.
///
/// * `backend` - `herdr` or `rex`.
/// * `name` - a name for the configuration folder.
// TEST:live_scratch[a_kept_core_outlives_its_starter_and_is_stopped_by_name, a_kept_rex_outlives_its_starter_and_is_stopped_by_name]
fn walk(backend: &str, name: &str) {
    let dir = config(name);
    let started = json(&run(&dir, &["scratch", "start", backend, "--use", "lab"]));
    assert_eq!(started["schema"], "dgr.scratch/1");
    assert_eq!(started["connection"], "lab");
    let id = started["id"].as_str().unwrap().to_owned();
    let root = started["root"].as_str().unwrap().to_owned();
    let socket = started["socket"].as_str().unwrap().to_owned();
    assert!(root.starts_with("/tmp/dgr-s"), "{root}");

    // The command that started it has ended; the backend has not.
    assert!(
        UnixStream::connect(&socket).is_ok(),
        "the instance outlives its starter"
    );
    let listed = json(&run(&dir, &["scratch", "list"]));
    let mine = listed["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id.as_str())
        .expect("listed");
    assert_eq!(mine["running"], true, "{mine}");

    // Separate commands use it with no flag: the saved connection is current and allows changes.
    let start: Vec<&str> = if backend == "herdr" {
        vec!["run", "--", "sh", "-c", STAYS]
    } else {
        vec!["run"]
    };
    json(&run(&dir, &start));
    let ls = json(&run(&dir, &["ls"]));
    let terminals = ls["result"].as_array().unwrap();
    assert_eq!(terminals.len(), 1, "{ls}");
    let address = terminals[0]["text"].as_str().unwrap().to_owned();
    json(&run(&dir, &["kill", &address]));
    json(&run(&dir, &["rm", &address]));

    // Stopping it by name ends the backend, removes the folder and forgets the connection that pointed at it.
    let stopped = json(&run(&dir, &["scratch", "stop", &id]));
    assert_eq!(stopped["stopped"], id.as_str(), "{stopped}");
    assert_eq!(stopped["forgotten"][0], "lab", "{stopped}");
    assert_eq!(stopped["left"].as_array().unwrap().len(), 0, "{stopped}");
    assert!(!Path::new(&root).exists(), "the folder is removed");
    assert!(UnixStream::connect(&socket).is_err(), "nothing listens");
    assert!(
        processes_naming(&root).is_empty(),
        "{:?}",
        processes_naming(&root)
    );
    let saved = std::fs::read_to_string(dir.join("connections.json")).unwrap();
    assert!(!saved.contains("lab"), "{saved}");
    // It is gone from the list too, and stopping it again is an error that says so.
    let listed = json(&run(&dir, &["scratch", "list"]));
    assert!(
        listed["instances"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["id"] != id.as_str())
    );
    assert_eq!(run(&dir, &["scratch", "stop", &id]).status.code(), Some(1));
}

/// A kept scratch herdr-core outlives the command that started it and is stopped by name.
// TEST:live_scratch[a_kept_core_outlives_its_starter_and_is_stopped_by_name]
#[test]
#[ignore = "needs an hc program: set DOGR_SHELL_HC"]
fn a_kept_core_outlives_its_starter_and_is_stopped_by_name() {
    walk("herdr", "core");
}

/// A kept scratch Rex outlives the command that started it and is stopped by name.
// TEST:live_scratch[a_kept_rex_outlives_its_starter_and_is_stopped_by_name]
#[test]
#[ignore = "needs a Rex server program: set DOGR_SHELL_REX"]
fn a_kept_rex_outlives_its_starter_and_is_stopped_by_name() {
    walk("rex", "rex");
}
