//! Runs the real `dogr-shell-bench` binary. Its output is piped here, so it is JSON (design section 11).

use std::process::{Command, Output};

/// Runs the tool with arguments and returns what it did.
fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dogr-shell-bench"))
        .args(args)
        .output()
        .expect("the tool starts")
}

/// Parses the standard output of a run as one JSON value.
fn json(output: &Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(
        text.lines().count(),
        1,
        "one JSON object on one line when piped"
    );
    serde_json::from_str(&text).unwrap()
}

/// `info` prints the backend information as one JSON object.
#[test]
fn info_prints_backend_info() {
    let value = json(&run(&["info"]));
    assert_eq!(value["kind"], "herdr");
    assert!(value["capabilities"].as_array().unwrap().len() > 5);
    let rex = json(&run(&["info", "--stub", "rex"]));
    assert_eq!(rex["kind"], "rex");
    assert_eq!(rex["revision"], 19);
}

/// `world` prints the world and `--redact` hides the personal texts.
#[test]
fn world_prints_world_and_redacts() {
    let plain = json(&run(&["world"]));
    assert_eq!(plain["schema"], "dogr-shell.world/1");
    assert_eq!(plain["machines"][0]["name"], "studio");
    let redacted = run(&["world", "--redact"]);
    let value = json(&redacted);
    assert_eq!(value["machines"][0]["name"], "machine-1");
    let text = String::from_utf8(redacted.stdout).unwrap();
    assert!(!text.contains("studio") && !text.contains("example.invalid"));
}

/// A world file written by `world` can be read back with `--fixture`.
#[test]
fn fixture_file_is_read_back() {
    let golden = concat!(env!("CARGO_MANIFEST_DIR"), "/../tests/golden/rex_like.json");
    let value = json(&run(&["world", "--fixture", golden]));
    assert_eq!(value["backend"]["kind"], "rex");
    assert_eq!(value["seq"], 7);
}

/// A missing or broken file is an error on standard error and a failing exit status, and nothing on standard output.
#[test]
fn bad_fixture_fails_cleanly() {
    let missing = run(&["world", "--fixture", "/nonexistent/world.json"]);
    assert!(!missing.status.success());
    assert!(missing.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.stderr).starts_with("error: "));
    // The source file of the tool is not a world; the error must not repeat its content.
    let source = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    let broken = run(&["world", "--fixture", source]);
    assert!(!broken.status.success());
    let stderr = String::from_utf8_lossy(&broken.stderr);
    assert!(stderr.starts_with("error: ") && !stderr.contains("dogr-shell-bench"));
}
