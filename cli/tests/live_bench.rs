//! Runs `dgrs bench run` on scratch backends that the tool starts and removes itself (design sections 12 and 13).
//!
//! The tests are ignored by default because they need the programs of real backends. Run them with:
//!
//! ```text
//! DOGR_SHELL_HC=/path/to/hc DOGR_SHELL_REX="/path/to/Rex Server.rex/Contents/MacOS/rex" \
//!     cargo test -p dogr-shell-cli --test live_bench -- --ignored --test-threads=1
//! ```
//!
//! Every run uses `--backend`, so the tool starts a scratch instance (a folder under `/tmp/dgr-`, a clean
//! environment) and stops only its own processes; the tool itself fails when a process of the instance is left
//! behind, and these tests also check that no `/tmp/dgr-` folder is left. Nothing here touches a running herdr-core
//! or Rex. The tests use few samples: they check the shape and the honesty of the records, not the speed.
#![cfg(unix)]

use std::collections::BTreeSet;
use std::process::{Command, Output};

use serde_json::Value;

/// The folders under `/tmp` that start with `dgr-`: what a scratch instance leaves when it is not removed.
fn scratch_folders() -> BTreeSet<String> {
    std::fs::read_dir("/tmp")
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("dgr-"))
                .collect()
        })
        .unwrap_or_default()
}

/// What one `dgrs bench run` wrote.
struct Run {
    /// The records, one per line of standard output.
    records: Vec<Value>,
}

impl Run {
    /// The records of one kind and metric.
    ///
    /// * `kind` - `sample`, `summary` or `skipped`.
    /// * `metric` - the metric's name.
    fn of(&self, kind: &str, metric: &str) -> Vec<&Value> {
        self.records
            .iter()
            .filter(|r| r["type"] == kind && r["metric"] == metric)
            .collect()
    }

    /// The one summary of a metric, or a panic that says what was written instead.
    ///
    /// * `metric` - the metric's name.
    fn summary(&self, metric: &str) -> &Value {
        let found = self.of("summary", metric);
        assert_eq!(
            found.len(),
            1,
            "one summary of {metric}: {:?}",
            self.records
        );
        found[0]
    }
}

/// Runs the tool for a scenario on a scratch backend and reads its records.
///
/// * `backend` - `herdr` or `rex`.
/// * `scenario` - the scenario's name.
/// * `extra` - more arguments.
///
/// Panics with the tool's own message when it fails, and when a scratch folder was left behind.
fn bench(backend: &str, scenario: &str, extra: &[&str]) -> Run {
    let before = scratch_folders();
    let output: Output = Command::new(env!("CARGO_BIN_EXE_dgrs"))
        .args(["bench", "run", scenario, "--backend", backend])
        .args(["--samples", "3", "--warmup", "1"])
        .args(extra)
        .env_remove("HC_SESSION")
        .env_remove("HC_SOCKET")
        .output()
        .expect("the tool starts");
    assert!(
        output.status.success(),
        "{backend} {scenario}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let after = scratch_folders();
    assert_eq!(
        after.difference(&before).count(),
        0,
        "a scratch folder was left behind: {:?}",
        after.difference(&before).collect::<Vec<_>>()
    );
    let records = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect();
    Run { records }
}

/// The checks every counted series must pass: all samples counted, none censored or failed, nothing lost.
///
/// * `run` - the run.
/// * `metric` - the metric's name.
/// * `unit` - the unit the summary must carry.
fn assert_clean(run: &Run, metric: &str, unit: &str) {
    let summary = run.summary(metric);
    assert_eq!(summary["unit"], unit, "{metric}");
    assert_eq!(summary["count"], 3, "{metric}: {summary}");
    assert_eq!(summary["censored"], 0, "{metric}: {summary}");
    assert_eq!(summary["failed"], 0, "{metric}: {summary}");
    assert_eq!(summary["loss"]["inputs_rejected"], 0, "{metric}: {summary}");
    assert_eq!(summary["loss"]["input_failed"], 0, "{metric}: {summary}");
    assert_eq!(summary["loss"]["ended_early"], 0, "{metric}: {summary}");
    // The count of refused attaches is always written, also when it is zero (design section 12.3, rule 8).
    assert!(summary["attach_conflicts"].is_u64(), "{metric}: {summary}");
    // One warm-up and three counted samples are written, the warm-up marked.
    let samples = run.of("sample", metric);
    assert_eq!(samples.len(), 4, "{metric}");
    assert_eq!(samples.iter().filter(|s| s["warmup"] == true).count(), 1);
    assert!(samples.iter().all(|s| s["outcome"] == "ok"), "{metric}");
    // Every record says how it was measured, so two files can be compared later.
    assert_eq!(summary["config"]["probe"], "dgr-probe/1");
    assert_eq!(summary["config"]["grid"], "100x30");
    assert!(summary["p50"].as_u64().is_some(), "{metric}");
}

/// First byte and echo latency run on both backends and say how they were measured. The echo path also proves the
/// probe ran inside the terminal and the request and its marker came back.
// TEST:live_bench[first_byte_and_echo_run_on_both_backends]
#[test]
#[ignore = "needs hc and a Rex server: set DOGR_SHELL_HC and DOGR_SHELL_REX"]
fn first_byte_and_echo_run_on_both_backends() {
    for backend in ["herdr", "rex"] {
        let first = bench(backend, "first-byte", &["--history", "0"]);
        assert_clean(&first, "first_byte", "us");
        assert_eq!(first.summary("first_byte")["backend"]["kind"], backend);
        let echo = bench(backend, "echo-latency", &[]);
        assert_clean(&echo, "echo", "us");
    }
}

/// Live-ready runs on both backends, with and without history.
// TEST:live_bench[live_ready_runs_on_both_backends]
#[test]
#[ignore = "needs hc and a Rex server: set DOGR_SHELL_HC and DOGR_SHELL_REX"]
fn live_ready_runs_on_both_backends() {
    for backend in ["herdr", "rex"] {
        let run = bench(backend, "live-ready", &["--history", "0,1000"]);
        // One series per history size.
        let summaries = run.of("summary", "live_ready");
        assert_eq!(summaries.len(), 2, "{backend}");
        let histories: BTreeSet<u64> = summaries
            .iter()
            .map(|s| s["config"]["history_lines"].as_u64().unwrap())
            .collect();
        assert_eq!(histories, BTreeSet::from([0, 1000]), "{backend}");
        assert!(
            summaries
                .iter()
                .all(|s| s["count"] == 3 && s["censored"] == 0)
        );
    }
}

/// The restore snapshot's ready offset exists on Rex and is written as skipped, with the reason, on herdr-core
/// (which sends no snapshot).
// TEST:live_bench[ready_offset_runs_on_rex]
#[test]
#[ignore = "needs hc and a Rex server: set DOGR_SHELL_HC and DOGR_SHELL_REX"]
fn ready_offset_runs_on_rex() {
    let rex = bench("rex", "ready-offset", &["--history", "0"]);
    let summary = rex.summary("ready_offset");
    assert_eq!(summary["unit"], "bytes");
    assert!(summary["p50"].as_u64().unwrap() > 0, "{summary}");
    assert!(rex.of("skipped", "ready_offset").is_empty());
    let herdr = bench("herdr", "ready-offset", &["--history", "0"]);
    let skipped = herdr.of("skipped", "ready_offset");
    assert_eq!(skipped.len(), 1, "{:?}", herdr.records);
    assert!(
        skipped[0]["reason"].as_str().unwrap().contains("snapshot"),
        "{}",
        skipped[0]
    );
}

/// Resizing runs on both backends: the output that shows the new size is always measured; the resize item only where
/// the attachment can receive one, and herdr-core's controlling attachment cannot, so there the series is skipped
/// with the reason instead of waiting for an item that never comes.
// TEST:live_bench[resize_settle_runs_on_both_backends]
#[test]
#[ignore = "needs hc and a Rex server: set DOGR_SHELL_HC and DOGR_SHELL_REX"]
fn resize_settle_runs_on_both_backends() {
    for backend in ["herdr", "rex"] {
        let run = bench(backend, "resize-settle", &[]);
        assert_clean(&run, "size_output", "us");
        if backend == "rex" {
            assert_clean(&run, "resize_item", "us");
        } else {
            let skipped = run.of("skipped", "resize_item");
            assert_eq!(skipped.len(), 1, "{:?}", run.records);
            assert!(
                skipped[0]["reason"]
                    .as_str()
                    .unwrap()
                    .contains("ResizeNotifications"),
                "{}",
                skipped[0]
            );
        }
    }
}

/// World latency runs on both backends: every round starts a terminal and ends it, and each change shows in the
/// world of a steady watch. Nothing is attached to, so no probe runs and the terminal is gone at the end.
// TEST:live_bench[world_latency_runs_on_both_backends]
#[test]
#[ignore = "needs hc and a Rex server: set DOGR_SHELL_HC and DOGR_SHELL_REX"]
fn world_latency_runs_on_both_backends() {
    for backend in ["herdr", "rex"] {
        let run = bench(backend, "world-latency", &[]);
        for metric in ["start_call", "create_visible", "stop_call", "close_visible"] {
            assert_clean(&run, metric, "us");
        }
    }
}

/// Input integrity runs on both backends: every case has its own series, every counted sample ends in exactly one
/// outcome, and the plain cases come through unchanged. What each backend does with the harder cases (control bytes,
/// bytes that are not UTF-8, a split character) is a finding of the run, so the test does not fix it, but a refused
/// or wrong result must say so in the record and a terminal must not be left behind.
// TEST:live_bench[input_integrity_runs_on_both_backends]
#[test]
#[ignore = "needs hc and a Rex server: set DOGR_SHELL_HC and DOGR_SHELL_REX"]
fn input_integrity_runs_on_both_backends() {
    let cases = [
        "ascii",
        "utf8",
        "split_utf8",
        "controls",
        "mouse_x10",
        "high_bytes",
        "large_ascii",
        "paste_line",
    ];
    for backend in ["herdr", "rex"] {
        let run = bench(backend, "input-integrity", &[]);
        for case in cases {
            let summary = run.summary(case);
            assert_eq!(summary["unit"], "us", "{backend} {case}");
            // Every counted sample is exactly one of: measured or censored (`count`), refused, wrong, failed.
            let counted = ["count", "refused", "wrong", "failed"]
                .iter()
                .map(|key| summary[key].as_u64().unwrap())
                .sum::<u64>();
            assert_eq!(counted, 3, "{backend} {case}: {summary}");
            // Every sample says how many bytes it sent, whatever happened to it.
            let samples = run.of("sample", case);
            assert_eq!(samples.len(), 4, "{backend} {case}");
            assert!(
                samples
                    .iter()
                    .all(|s| s["extra"]["bytes_sent"].as_u64().is_some() || s["outcome"] != "ok"),
                "{backend} {case}"
            );
        }
        // The plain path must work, or the scenario itself is broken.
        for case in ["ascii", "utf8", "large_ascii"] {
            let summary = run.summary(case);
            assert_eq!(summary["count"], 3, "{backend} {case}: {summary}");
            assert_eq!(summary["censored"], 0, "{backend} {case}: {summary}");
            assert_eq!(summary["wrong"], 0, "{backend} {case}: {summary}");
            assert_eq!(summary["refused"], 0, "{backend} {case}: {summary}");
            assert_eq!(summary["loss"]["sent"], summary["loss"]["received"]);
        }
    }
}

/// Flood runs on both backends: every case has its own series, every counted sample ends in the end line, and a
/// caller that reads at once, or falls behind with the desktop's extra credit, loses nothing. What a caller that falls
/// behind with no extra credit loses is a finding of the run (herdr-core repaints the screen instead of keeping a
/// backlog more than 4 MiB behind, design section 6), so the test does not fix it, but the record must say what was
/// generated, what came and where the numbers jump.
// TEST:live_bench[flood_runs_on_both_backends]
#[test]
#[ignore = "needs hc and a Rex server: set DOGR_SHELL_HC and DOGR_SHELL_REX"]
fn flood_runs_on_both_backends() {
    for backend in ["herdr", "rex"] {
        let run = bench(backend, "flood", &[]);
        for (case, records) in [
            ("fast_1mib", 16_384u64),
            ("fast_16mib", 262_144),
            ("stalled_16mib", 262_144),
            ("stalled_16mib_credit", 262_144),
        ] {
            let summary = run.summary(case);
            assert_eq!(summary["unit"], "us", "{backend} {case}");
            // The end line arrived in every sample: none was censored, refused or ended early.
            assert_eq!(summary["count"], 3, "{backend} {case}: {summary}");
            assert_eq!(summary["censored"], 0, "{backend} {case}: {summary}");
            assert_eq!(summary["failed"], 0, "{backend} {case}: {summary}");
            assert_eq!(summary["refused"], 0, "{backend} {case}: {summary}");
            let samples = run.of("sample", case);
            assert_eq!(samples.len(), 4, "{backend} {case}");
            for sample in &samples {
                // Every sample says what was generated and what came, whatever happened to the records.
                assert_eq!(sample["loss"]["sent"], records, "{backend} {case}");
                let seen = sample["loss"]["received"].as_u64().unwrap();
                assert!(seen > 0 && seen <= records, "{backend} {case}: {sample}");
                assert_eq!(sample["extra"]["end_reported"], records, "{backend} {case}");
                assert_eq!(sample["extra"]["records_generated"], records);
                assert_eq!(sample["extra"]["records_seen"], seen);
                // A loss shows as a jump in the numbers, and a clean run has none.
                assert_eq!(
                    sample["extra"]["first_break"].is_array(),
                    sample["extra"]["breaks"].as_u64().unwrap() > 0,
                    "{backend} {case}: {sample}"
                );
            }
            // Only a caller that falls behind with no extra credit may lose records (herdr-core repaints instead of
            // keeping the backlog); with the desktop's 32 MiB of credit, or when it reads at once, nothing is lost.
            if case != "stalled_16mib" {
                assert_eq!(
                    summary["loss"]["sent"], summary["loss"]["received"],
                    "{backend} {case}: {summary}"
                );
                assert!(samples.iter().all(|s| s["extra"]["breaks"] == 0));
            }
            if case.starts_with("stalled") {
                // The stalled caller waited, so the time is at least the stall and no rate is given.
                assert!(
                    samples
                        .iter()
                        .all(|s| s["value"].as_u64().unwrap() >= 2_000_000
                            && s["extra"]["bytes_per_s"].is_null()),
                    "{backend} {case}"
                );
            }
        }
    }
}

/// `scale` runs for two counts on both backends: every series of a count is written, the attach rounds and the typed
/// requests are all counted, the other terminals' floods arrive whole when they are read at once, and both sides of
/// the memory are read on a scratch instance (a client and a backend that are not empty).
// TEST:live_bench[scale_runs_on_both_backends]
#[test]
#[ignore = "needs hc and a Rex server: set DOGR_SHELL_HC and DOGR_SHELL_REX"]
fn scale_runs_on_both_backends() {
    for backend in ["herdr", "rex"] {
        let run = bench(backend, "scale", &["--panes", "1,3"]);
        for panes in [1u64, 3] {
            let metric = |name: &str| format!("{name}_n{panes}");
            // The start of the terminals is one sample, and the rounds of attaching are counted like the others.
            let open = run.summary(&metric("open"));
            assert_eq!(open["count"], 1, "{backend} {panes}: {open}");
            assert_clean(&run, &metric("attach_all"), "us");
            assert_clean(&run, &metric("echo_idle"), "us");
            for sample in run.of("sample", &metric("attach_all")) {
                assert_eq!(sample["extra"]["panes"], panes, "{backend} {panes}");
                assert!(sample["extra"]["mean_us"].as_u64().unwrap() > 0);
            }
            if panes > 1 {
                assert_clean(&run, &metric("echo_busy"), "us");
                let records = 1_048_576u64 / 64;
                for sample in run.of("sample", &metric("echo_busy")) {
                    let extra = &sample["extra"];
                    // Each of the others printed 1 MiB, read at once by a thread of its own: all of it came.
                    assert_eq!(extra["others"], panes - 1, "{backend}: {sample}");
                    assert_eq!(extra["others_finished"], panes - 1, "{backend}: {sample}");
                    assert_eq!(extra["records_generated"], (panes - 1) * records);
                    assert_eq!(
                        extra["records_seen"],
                        (panes - 1) * records,
                        "{backend}: {sample}"
                    );
                    assert_eq!(extra["breaks"], 0, "{backend}: {sample}");
                }
            } else {
                assert!(run.of("sample", &metric("echo_busy")).is_empty());
            }
            // Memory: one sample each, in bytes, on both sides, with the steps in between.
            for side in ["rss_client", "rss_server"] {
                let summary = run.summary(&metric(side));
                assert_eq!(summary["unit"], "bytes", "{backend} {side}");
                assert_eq!(summary["count"], 1, "{backend} {side}: {summary}");
                assert!(summary["p50"].as_u64().unwrap() > 0, "{backend} {side}");
                let sample = &run.of("sample", &metric(side))[0];
                assert!(sample["extra"]["after_open"].is_u64(), "{backend} {side}");
                assert!(
                    sample["extra"]["per_pane_attach"].is_u64(),
                    "{backend} {side}"
                );
            }
        }
    }
}

/// `reconnect` runs on both backends through the cutting relay: every link case is usable again on both, the data
/// cases only exist on Rex (herdr-core carries everything on one connection and says so), the output of a cut that
/// lasts a second comes back whole when the caller asks for history (and on Rex whatever it asks for, because the
/// restore holds the whole scrollback), and nothing is repeated or left behind.
// TEST:live_bench[reconnect_runs_on_both_backends]
#[cfg(unix)]
#[test]
#[ignore = "needs hc and a Rex server: set DOGR_SHELL_HC and DOGR_SHELL_REX"]
fn reconnect_runs_on_both_backends() {
    for backend in ["herdr", "rex"] {
        let run = bench(backend, "reconnect", &[]);
        for metric in ["link_cut", "link_cut_1s"] {
            let summaries = run.of("summary", metric);
            let histories: BTreeSet<u64> = summaries
                .iter()
                .map(|s| s["config"]["history_lines"].as_u64().unwrap())
                .collect();
            assert_eq!(histories, BTreeSet::from([0, 2000]), "{backend} {metric}");
            for summary in summaries {
                let history = summary["config"]["history_lines"].as_u64().unwrap();
                assert_eq!(summary["unit"], "us", "{backend} {metric}");
                assert_eq!(summary["count"], 3, "{backend} {metric}: {summary}");
                assert_eq!(summary["censored"], 0, "{backend} {metric}: {summary}");
                assert_eq!(summary["failed"], 0, "{backend} {metric}: {summary}");
                assert_eq!(summary["loss"]["ended_early"], 0, "{backend} {metric}");
                assert_eq!(summary["loss"]["input_failed"], 0, "{backend} {metric}");
                // A cut that lasts a second cannot be answered sooner than the outage.
                if metric == "link_cut_1s" {
                    assert!(
                        summary["p50"].as_u64().unwrap() >= 1_000_000,
                        "{backend} {metric}: {summary}"
                    );
                }
                // What came back: always everything on Rex; on herdr-core everything only with history, and with
                // none it may be the screen alone (an outage of 0 is too short for output to be lost either way).
                let lost = summary["loss"]["sent"] != summary["loss"]["received"];
                if backend == "rex" || history > 0 || metric == "link_cut" {
                    assert!(!lost, "{backend} {metric} {history}: {summary}");
                }
            }
            for sample in run.of("sample", metric) {
                let extra = &sample["extra"];
                assert_eq!(sample["outcome"], "ok", "{backend} {metric}: {sample}");
                assert_eq!(extra["reattached"], true, "{backend} {metric}");
                assert!(extra["detect_us"].is_u64(), "{backend} {metric}: {sample}");
                assert!(extra["reopen_us"].is_u64(), "{backend} {metric}: {sample}");
                assert!(extra["connections_cut"].as_u64().unwrap() >= 1);
                assert_eq!(extra["repeats"], 0, "{backend} {metric}: {sample}");
            }
        }
        for metric in ["data_cut", "data_cut_1s"] {
            if backend == "rex" {
                let summary = run.summary(metric);
                assert_eq!(summary["count"], 3, "{metric}: {summary}");
                assert_eq!(summary["censored"], 0, "{metric}: {summary}");
                assert_eq!(summary["failed"], 0, "{metric}: {summary}");
                // The library resumed the stream by itself: no new attachment, and not one record lost or repeated.
                assert_eq!(
                    summary["loss"]["sent"], summary["loss"]["received"],
                    "{metric}: {summary}"
                );
                assert_eq!(summary["loss"]["ended_early"], 0, "{metric}: {summary}");
                for sample in run.of("sample", metric) {
                    assert_eq!(sample["extra"]["reattached"], false, "{metric}");
                    assert_eq!(sample["extra"]["repeats"], 0, "{metric}: {sample}");
                }
            } else {
                let skipped = run.of("skipped", metric);
                assert_eq!(skipped.len(), 1, "{metric}: {:?}", run.records);
                assert!(
                    skipped[0]["reason"]
                        .as_str()
                        .unwrap()
                        .contains("one connection"),
                    "{}",
                    skipped[0]
                );
            }
        }
    }
}

/// `transport` runs on both backends through forwards of its own: every record says `ssh-forward` with two hops, the
/// forward opens and a request is answered through it, and a killed login is rebuilt by the caller with nothing
/// repeated and nothing left behind (the sshd, the forwards and the backend are all gone afterwards).
// TEST:live_bench[transport_runs_on_both_backends]
#[cfg(unix)]
#[test]
#[ignore = "needs hc, a Rex server and sshd: set DOGR_SHELL_HC and DOGR_SHELL_REX"]
fn transport_runs_on_both_backends() {
    for backend in ["herdr", "rex"] {
        let run = bench(backend, "transport", &[]);
        for metric in ["tunnel_open", "open_ready"] {
            let summary = run.summary(metric);
            assert_eq!(summary["unit"], "us", "{backend} {metric}");
            assert_eq!(summary["count"], 3, "{backend} {metric}: {summary}");
            assert_eq!(summary["censored"], 0, "{backend} {metric}: {summary}");
            assert_eq!(summary["failed"], 0, "{backend} {metric}: {summary}");
            // Whatever the direct connection is, the records say how the measured part was reached.
            assert_eq!(summary["transport"], "ssh-forward", "{backend} {metric}");
            assert_eq!(summary["config"]["hops"], 2, "{backend} {metric}");
        }
        for sample in run.of("sample", "open_ready") {
            let extra = &sample["extra"];
            assert_eq!(sample["outcome"], "ok", "{backend}: {sample}");
            for part in ["tunnel_us", "connect_us", "attach_us"] {
                assert!(extra[part].is_u64(), "{backend} {part}: {sample}");
            }
        }
        let summaries = run.of("summary", "rebuild");
        let histories: BTreeSet<u64> = summaries
            .iter()
            .map(|s| s["config"]["history_lines"].as_u64().unwrap())
            .collect();
        assert_eq!(histories, BTreeSet::from([0, 2000]), "{backend}");
        for summary in summaries {
            let history = summary["config"]["history_lines"].as_u64().unwrap();
            assert_eq!(summary["count"], 3, "{backend}: {summary}");
            assert_eq!(summary["censored"], 0, "{backend}: {summary}");
            assert_eq!(summary["failed"], 0, "{backend}: {summary}");
            assert_eq!(summary["loss"]["ended_early"], 0, "{backend}");
            assert_eq!(summary["loss"]["input_failed"], 0, "{backend}");
            assert_eq!(summary["transport"], "ssh-forward", "{backend}");
            // Everything comes back on Rex (its restore holds the whole scrollback) and, on herdr-core, whenever
            // history is asked for; with none it may be the screen alone, so nothing is claimed there.
            if backend == "rex" || history > 0 {
                assert_eq!(
                    summary["loss"]["sent"], summary["loss"]["received"],
                    "{backend} {history}: {summary}"
                );
            }
        }
        for sample in run.of("sample", "rebuild") {
            let extra = &sample["extra"];
            assert_eq!(sample["outcome"], "ok", "{backend}: {sample}");
            assert_eq!(extra["reattached"], true, "{backend}");
            assert!(extra["connections_cut"].as_u64().unwrap() >= 1);
            assert_eq!(extra["repeats"], 0, "{backend}: {sample}");
            for part in [
                "detect_us",
                "reopen_us",
                "tunnel_us",
                "connect_us",
                "attach_us",
            ] {
                assert!(extra[part].is_u64(), "{backend} {part}: {sample}");
            }
        }
    }
}

/// `--transport ssh` runs another scenario with the forward in the way, says so in its records, and the two files
/// compare only when the person says the transport is the thing compared. `reconnect` is skipped over ssh, because
/// its relay stands in front of a Unix socket, and `transport` itself refuses the option.
// TEST:live_bench[a_run_over_an_ssh_forward_says_so_and_compares_across_transports]
#[cfg(unix)]
#[test]
#[ignore = "needs hc, a Rex server and sshd: set DOGR_SHELL_HC and DOGR_SHELL_REX"]
fn a_run_over_an_ssh_forward_says_so_and_compares_across_transports() {
    let folder = std::env::temp_dir().join(format!("dogr-compare-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for backend in ["herdr", "rex"] {
        let direct = bench(backend, "echo-latency", &[]);
        let forwarded = bench(backend, "echo-latency", &["--transport", "ssh"]);
        assert_clean(&forwarded, "echo", "us");
        let summary = forwarded.summary("echo");
        assert_eq!(summary["transport"], "ssh-forward", "{backend}");
        assert_eq!(summary["config"]["hops"], 2, "{backend}");
        assert_eq!(direct.summary("echo")["transport"], "unix-socket");
        let write = |name: &str, run: &Run| {
            let path = folder.join(format!("{backend}-{name}.jsonl"));
            let lines: Vec<String> = run.records.iter().map(Value::to_string).collect();
            std::fs::write(&path, lines.join("\n") + "\n").unwrap();
            path
        };
        let (a, b) = (write("direct", &direct), write("forwarded", &forwarded));
        let refused = Command::new(env!("CARGO_BIN_EXE_dgrs"))
            .args(["bench", "compare"])
            .args([&a, &b])
            .output()
            .unwrap();
        assert_eq!(refused.status.code(), Some(2), "{backend}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("transport differs"));
        let across = Command::new(env!("CARGO_BIN_EXE_dgrs"))
            .args(["bench", "compare", "--across-transport"])
            .args([&a, &b])
            .output()
            .unwrap();
        assert!(
            across.status.success(),
            "{backend}: {}",
            String::from_utf8_lossy(&across.stderr)
        );
        assert!(String::from_utf8_lossy(&across.stderr).contains("across transports"));
    }
    std::fs::remove_dir_all(&folder).unwrap();

    // The relay of `reconnect` cannot stand in front of a forward: every case is written as skipped, with the reason.
    let run = bench("rex", "reconnect", &["--transport", "ssh"]);
    for metric in ["link_cut", "link_cut_1s", "data_cut", "data_cut_1s"] {
        let skipped = run.of("skipped", metric);
        assert!(!skipped.is_empty(), "{metric}: {:?}", run.records);
        assert!(
            skipped
                .iter()
                .all(|s| s["reason"].as_str().unwrap().contains("over ssh")),
            "{metric}: {skipped:?}"
        );
    }

    // `transport` makes its own forwards, so the option is the person's mistake.
    let refused = Command::new(env!("CARGO_BIN_EXE_dgrs"))
        .args(["bench", "run", "transport", "--backend", "herdr"])
        .args(["--transport", "ssh"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
}

/// `transport` on a backend that is already running has no scratch ssh server to forward through, and says so in
/// its records instead of failing.
// TEST:live_bench[transport_on_a_running_backend_is_skipped_with_the_reason]
#[cfg(unix)]
#[test]
#[ignore = "needs hc: set DOGR_SHELL_HC"]
fn transport_on_a_running_backend_is_skipped_with_the_reason() {
    use dogr_shell_cli::instance::{HC_VARIABLE, Scratch, resolve_program};
    use dogr_shell_cli::source::Source;

    let hc = resolve_program(None, HC_VARIABLE, "hc").unwrap();
    let mut scratch = Scratch::start_herdr(&hc).expect("start the scratch core");
    let Source::Socket(path) = scratch.source().clone() else {
        panic!("a herdr scratch has a socket");
    };
    let path = path.to_string_lossy().into_owned();
    // The scratch core is at an exact path, so it is named the way `hc` is: with `HC_SOCKET`.
    let output = Command::new(env!("CARGO_BIN_EXE_dgrs"))
        .args(["bench", "run", "transport", "--herdr"])
        .args(["--allow-attach", "--samples", "1", "--warmup", "0"])
        .env("HC_SOCKET", &path)
        .env_remove("HC_SESSION")
        .output()
        .unwrap();
    let leftover = scratch.shutdown();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(leftover.is_empty(), "left behind: {leftover:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let skipped: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|record| record["type"] == "skipped")
        .collect();
    // Two series and a rebuild for each history size.
    assert_eq!(skipped.len(), 4, "{text}");
    assert!(
        skipped
            .iter()
            .all(|s| s["reason"].as_str().unwrap().contains("scratch ssh server"))
    );
}

/// A run on a backend that is already running is refused without `--allow-attach`, before anything is attached to,
/// and the refusal is the person's mistake (exit status 2). Uses a scratch instance only to have a real socket.
// TEST:live_bench[a_running_backend_needs_allow_attach]
#[test]
#[ignore = "needs hc: set DOGR_SHELL_HC"]
fn a_running_backend_needs_allow_attach() {
    use dogr_shell_cli::instance::{HC_VARIABLE, Scratch, resolve_program};
    use dogr_shell_cli::source::Source;

    let hc = resolve_program(None, HC_VARIABLE, "hc").unwrap();
    let mut scratch = Scratch::start_herdr(&hc).expect("start the scratch core");
    let Source::Socket(path) = scratch.source().clone() else {
        panic!("a herdr scratch has a socket");
    };
    let path = path.to_string_lossy().into_owned();
    let refused = Command::new(env!("CARGO_BIN_EXE_dgrs"))
        .args(["bench", "run", "echo-latency", "--herdr"])
        .env("HC_SOCKET", &path)
        .env_remove("HC_SESSION")
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    // With the agreement it runs, on the instance that is not the owner's.
    let agreed = Command::new(env!("CARGO_BIN_EXE_dgrs"))
        .args(["bench", "run", "echo-latency", "--herdr"])
        .args(["--allow-attach", "--samples", "3", "--warmup", "1"])
        .env("HC_SOCKET", &path)
        .env_remove("HC_SESSION")
        .output()
        .unwrap();
    let leftover = scratch.shutdown();
    assert!(
        agreed.status.success(),
        "{}",
        String::from_utf8_lossy(&agreed.stderr)
    );
    assert!(leftover.is_empty(), "left behind: {leftover:?}");
}
