//! Runs the real `dgrs` binary for `scratch` without starting a backend: what asks for a program, a name or a source is
//! refused first, and nothing is started. The real start and stop are in `live_scratch.rs`.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A fresh configuration folder for one test.
fn config(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-scratch-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs the tool with a configuration folder, and with no program and no backend named by the environment: a start
/// can never find a real one.
fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dgrs"))
        .args(args)
        .env("DGRS_CONFIG_DIR", dir)
        .env_remove("DGRS_BACKEND")
        .env_remove("DOGR_SHELL_HC")
        .env_remove("DOGR_SHELL_REX")
        .output()
        .expect("the tool starts")
}

/// The standard error as text.
fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A start with no program named, a program that is not an absolute file, or a bad connection name is refused before a
/// process starts, and the saved file is not touched.
// TEST:cli_scratch[scratch_commands_ask_for_what_they_need]
#[test]
fn scratch_commands_ask_for_what_they_need() {
    let dir = config("needs");
    // No program: there is no default, so the error names the flag and the variable.
    for (backend, variable) in [("herdr", "DOGR_SHELL_HC"), ("rex", "DOGR_SHELL_REX")] {
        let output = run(&dir, &["scratch", "start", backend]);
        assert_eq!(output.status.code(), Some(1), "{backend}");
        assert!(stderr(&output).contains(variable), "{}", stderr(&output));
        assert!(output.stdout.is_empty());
    }
    // A relative program is refused: it could be anything on the path.
    let output = run(&dir, &["scratch", "start", "herdr", "--hc", "relative/hc"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("absolute"), "{}", stderr(&output));
    // A bad name is the person's to change (status 2), and is checked before anything starts.
    let output = run(
        &dir,
        &[
            "scratch", "start", "herdr", "--hc", "/bin/sh", "--use", "Bad Name",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("connection name"),
        "{}",
        stderr(&output)
    );
    assert!(!dir.join("connections.json").exists());
    // A backend that is not one is refused by the parser.
    assert_eq!(
        run(&dir, &["scratch", "start", "tmux"]).status.code(),
        Some(2)
    );
}

/// A source option makes no sense for `scratch`: it makes its own backend, so the parser does not know the options
/// there (status 2, an unknown option), whether they stand before the command or after it.
// TEST:cli_scratch[scratch_takes_no_source]
#[test]
fn scratch_takes_no_source() {
    let dir = config("source");
    for args in [
        &["scratch", "list", "--herdr=work"][..],
        &["scratch", "stop", "--rex=/tmp/none.sock"],
        &["scratch", "list", "--stub", "rex"],
        &["--herdr", "scratch", "list"],
        &["-c", "lab", "scratch", "list"],
    ] {
        let output = run(&dir, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(
            stderr(&output).contains("unexpected argument"),
            "{}",
            stderr(&output)
        );
    }
}

/// An unknown instance is not found (status 1), and `list` prints one JSON value with an `instances` array. What the
/// array holds depends on what is kept on this machine, so only its shape is checked.
// TEST:cli_scratch[list_and_stop_know_their_shape]
#[test]
fn list_and_stop_know_their_shape() {
    let dir = config("list");
    let output = run(&dir, &["scratch", "list"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).expect("one JSON value");
    assert_eq!(value["schema"], "dgr.scratch/1");
    assert!(value["instances"].is_array(), "{value}");

    let output = run(&dir, &["scratch", "stop", "s0-nothing"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("no kept scratch instance"),
        "{}",
        stderr(&output)
    );
}
