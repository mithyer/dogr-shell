//! Runs the real `dgrs` binary. Its output is piped here, so it is JSON (design section 11).

use std::process::{Command, Output};

mod common;

/// Runs the tool with arguments and returns what it did.
fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dgrs"))
        .args(common::behind_shell(args))
        // An empty configuration folder: the saved connections of whoever runs the tests must not change the result.
        .env(
            "DGRS_CONFIG_DIR",
            concat!(env!("CARGO_TARGET_TMPDIR"), "/cli-empty-config"),
        )
        .env_remove("DGRS_BACKEND")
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
    let value = json(&run(&["info", "--stub", "herdr"]));
    assert_eq!(value["kind"], "herdr");
    // Sample data is not a running backend: no commands and no comparison with a tested version.
    assert!(value.get("tested").is_none() && value.get("commands").is_none());
    assert!(value["capabilities"].as_array().unwrap().len() > 5);
    let rex = json(&run(&["info", "--stub", "rex"]));
    assert_eq!(rex["kind"], "rex");
    assert_eq!(rex["revision"], 19);
}

/// `world` prints the world and `--redact` hides the personal texts.
#[test]
fn world_prints_world_and_redacts() {
    let plain = json(&run(&["world", "--stub", "herdr"]));
    assert_eq!(plain["schema"], "dogr-shell.world/1");
    assert_eq!(plain["machines"][0]["name"], "studio");
    let redacted = run(&["world", "--stub", "herdr", "--redact"]);
    let value = json(&redacted);
    assert_eq!(value["machines"][0]["name"], "machine-1");
    let text = String::from_utf8(redacted.stdout).unwrap();
    assert!(!text.contains("studio") && !text.contains("example.invalid"));
}

/// With no source named, the saved connection or `DGRS_BACKEND` the command is an error: sample data has to be asked for,
/// so a person never reads made-up terminals as their own. The message says how to name a backend and where the sample
/// data is.
// TEST:cli[a_command_with_no_source_is_refused]
#[test]
fn a_command_with_no_source_is_refused() {
    for command in ["info", "world", "ls"] {
        let output = run(&[command]);
        assert_eq!(output.status.code(), Some(2), "{command}");
        assert!(output.stdout.is_empty(), "{command}");
        let text = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(text.contains("no backend chosen"), "{text}");
        assert!(text.contains("--stub"), "{text}");
        assert!(text.contains("DGRS_BACKEND"), "{text}");
    }
}

/// `version` needs no backend and no configuration: it prints the tool, the library and what each backend was tested
/// with, as JSON when piped. It stands outside `shell`.
// TEST:cli[version_prints_the_tool_the_library_and_the_tested_backends]
#[test]
fn version_prints_the_tool_the_library_and_the_tested_backends() {
    let value = json(&run(&["version"]));
    assert_eq!(value["tool"]["name"], "dgrs");
    assert_eq!(value["tool"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(value["library"]["name"], "dogr-shell");
    let tested = value["tested"].as_array().unwrap();
    let kinds: Vec<_> = tested.iter().map(|entry| entry["kind"].clone()).collect();
    assert_eq!(kinds, ["herdr", "rex", "dogr_backend"]);
    assert_eq!(tested[0]["generation"], 1);
    assert_eq!(tested[1]["revision"], 31);
    assert_eq!(tested[2]["generation"], 1);
    assert_eq!(tested[2]["version"], "0.1.23-d6");
    assert!(tested.iter().all(|entry| entry["version"].is_string()));
    // `--version` is the short form of the tool's own number.
    let short = Command::new(env!("CARGO_BIN_EXE_dgrs"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&short.stdout).starts_with("dgrs "));
}

/// A backend command typed without `shell` is refused by the parser (status 2), and the error says where it went: the
/// tip is printed for a word that `shell` has, and for no other word.
// TEST:cli[a_backend_command_outside_shell_gets_a_tip]
#[test]
fn a_backend_command_outside_shell_gets_a_tip() {
    let typed = |word: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_dgrs"))
            .arg(word)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{word}");
        assert!(output.stdout.is_empty(), "{word}");
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    for word in ["ls", "run", "info", "machine"] {
        let text = typed(word);
        assert!(text.contains(&format!("dgrs shell {word}")), "{text}");
    }
    let text = typed("nonsense");
    assert!(text.contains("unrecognized subcommand"), "{text}");
    assert!(!text.contains("tip:"), "{text}");
}

/// Options of the program stay valid before `shell`; the source options belong to `shell` and are not accepted at the
/// top, and the tool's own commands do not take a source of a backend they never talk to.
// TEST:cli[source_options_belong_to_shell]
#[test]
fn source_options_belong_to_shell() {
    let at_top = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_dgrs"))
            .args(args)
            .env(
                "DGRS_CONFIG_DIR",
                concat!(env!("CARGO_TARGET_TMPDIR"), "/cli-empty-config"),
            )
            .output()
            .unwrap()
    };
    // A source option is not an option of the program: it is typed after `shell`.
    let output = at_top(&["--stub", "herdr", "shell", "info"]);
    assert_eq!(output.status.code(), Some(2));
    // `--json` and `--redact` are the program's own and may stand first.
    let output = at_top(&["--json", "shell", "info", "--stub", "herdr"]);
    assert!(output.status.success());
    // The address options also stand after the command, as before.
    let output = at_top(&["shell", "info", "--stub", "herdr"]);
    assert!(output.status.success());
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
    assert!(stderr.starts_with("error: ") && !stderr.contains("dgrs"));
}

/// Two sources at once are refused before anything is opened.
// TEST:cli[two_sources_are_refused]
#[test]
fn two_sources_are_refused() {
    let both = run(&["world", "--stub", "rex", "--herdr"]);
    assert!(!both.status.success());
    assert!(both.stdout.is_empty());
    assert!(String::from_utf8_lossy(&both.stderr).contains("choose one source"));
}

/// A herdr-core session name must be a plain name, and a Rex address must be one of the three forms.
// TEST:cli[bad_addresses_are_refused]
#[test]
fn bad_addresses_are_refused() {
    for args in [["world", "--herdr=a/b"], ["world", "--rex=box.example"]] {
        let output = run(&args);
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).starts_with("error: "));
    }
}

/// `watch` on data prints its one world as one line and ends.
// TEST:cli[watch_of_data_prints_one_line]
#[test]
fn watch_of_data_prints_one_line() {
    let value = json(&run(&["watch", "--stub", "rex"]));
    assert_eq!(value["schema"], "dogr-shell.world/1");
    assert_eq!(value["backend"]["kind"], "rex");
}

/// A benchmark needs a backend: with no `--backend` and no running source it explains what to choose, and a running
/// source is refused without `--allow-attach`. Exit status 2 marks a mistake of the person.
// TEST:cli[bench_asks_for_a_backend]
#[test]
fn bench_asks_for_a_backend() {
    let output = run(&["bench", "run", "echo-latency"]);
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("--backend"), "{text}");
    let output = run(&[
        "bench",
        "run",
        "echo-latency",
        "--rex=/nonexistent/dgr.sock",
    ]);
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("--allow-attach"), "{text}");
    // A bad grid is refused before anything starts.
    let output = run(&[
        "bench",
        "run",
        "echo-latency",
        "--backend",
        "herdr",
        "--grid",
        "wide",
    ]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("COLUMNSxROWS"));
}

/// One summary line, as `dgrs bench run` writes it.
///
/// * `kind` - `herdr` or `rex`.
/// * `grid` - the grid text.
/// * `p50` - the median in microseconds.
fn summary_line(kind: &str, grid: &str, p50: u64) -> String {
    serde_json::json!({
        "schema": "dogr-shell.bench/1", "type": "summary", "run_id": format!("run-{kind}"),
        "scenario": "echo_latency", "metric": "echo", "unit": "us",
        "config": {"history_lines": 0, "grid": grid, "credit_policy": "on_take",
                   "hops": 0, "probe": "dgr-probe/1", "settle_ms": 100},
        "backend": {"kind": kind, "version": "1.0", "revision": null},
        "transport": "unix-socket", "env": {"os": "macos", "arch": "aarch64", "cpu": "X"},
        "count": 200, "censored": 0, "p50": p50, "p95": p50 * 2, "p99": p50 * 3,
    })
    .to_string()
}

/// `bench compare` reads two files, prints one JSON document when piped, refuses two runs measured differently
/// (exit status 2) and compares them anyway with `--force`.
// TEST:cli[bench_compare_reads_two_files]
#[test]
fn bench_compare_reads_two_files() {
    let dir = std::env::temp_dir().join(format!("dgr-cli-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: &str, text: String| {
        let path = dir.join(name);
        std::fs::write(&path, text + "\n").unwrap();
        path.to_string_lossy().into_owned()
    };
    let a = write("a.jsonl", summary_line("herdr", "100x30", 1_000));
    let b = write("b.jsonl", summary_line("rex", "100x30", 1_500));
    let other = write("c.jsonl", summary_line("rex", "120x40", 1_500));
    let compared = json(&run(&["bench", "compare", &a, &b]));
    assert_eq!(compared["schema"], "dogr-shell.compare/1");
    assert_eq!(compared["rows"][0]["ratio_p50"], 1.5);
    let refused = run(&["bench", "compare", &a, &other]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--force"));
    let forced = json(&run(&["bench", "compare", &a, &other, "--force"]));
    assert!(!forced["warnings"].as_array().unwrap().is_empty());
    let missing = run(&["bench", "compare", &a, "/nonexistent/x.jsonl"]);
    assert_eq!(missing.status.code(), Some(1));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A host program that carries the command line (design D55) decides by its own name: only the file name `dgrs` counts, in
/// any folder and through a link, and nothing that merely looks like it.
#[test]
fn a_program_started_as_dgrs_is_recognised() {
    use dogr_shell_cli::command::is_program_name;
    use std::ffi::OsStr;
    for yes in [
        "dgrs",
        "./dgrs",
        "/usr/local/bin/dgrs",
        "dgrs.exe",
        "C:/x/dgrs.exe",
    ] {
        assert!(is_program_name(OsStr::new(yes)), "{yes} is dgrs");
    }
    for no in [
        "",
        "dogr-app",
        "dgr-old",
        "mydgr",
        "/Applications/Dogr.app/Contents/MacOS/dogr-app",
        "/dgrs/x",
    ] {
        assert!(!is_program_name(OsStr::new(no)), "{no} is not dgrs");
    }
}
