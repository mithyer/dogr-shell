//! Runs the real `dgrs` binary for the terminal commands and `use`, with a scratch configuration folder each. No
//! backend is started here: what needs one is in `live_terminals.rs`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

mod common;

/// A fresh configuration folder for one test.
fn config(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli-terminals-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs the tool with a configuration folder, and without a backend chosen by the environment.
fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dgrs"))
        .args(common::behind_shell(args))
        .env("DGRS_CONFIG_DIR", dir)
        .env_remove("DGRS_BACKEND")
        .output()
        .expect("the tool starts")
}

/// The standard output as one JSON value (piped output is JSON).
fn json(output: &Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("one JSON value")
}

/// The standard error as text.
fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A terminal command with no backend chosen is refused with status 2 and a message that says how to choose one.
// TEST:cli_terminals[a_terminal_command_with_no_backend_is_refused]
#[test]
fn a_terminal_command_with_no_backend_is_refused() {
    let dir = config("none");
    for args in [
        &["ls"][..],
        &["get", "t1"],
        &["run"],
        &["kill", "t1"],
        &["read", "t1"],
        &["wait", "t1"],
        &["wait", "t1", "--idle", "--timeout", "5"],
        &["layout", "split", "t1"],
        &["layout", "swap", "t1", "t2"],
        &["layout", "new-window", "t1"],
        &["machine", "ls"],
        &["machine", "add", "box", "--ssh", "me@box"],
        &["machine", "rm", "box"],
        &["machine", "connect", "box", "--force"],
        &["machine", "rename", "box", "shelf"],
        &["file", "read", "/etc/motd"],
        &["file", "read", "log.txt", "--on", "box", "--offset", "3"],
        &["file", "write", "/tmp/x", "--stdin", "--replace"],
        &["doc", "get", "notes"],
        &["exec", "--", "true"],
        &["exec", "--line", "ls | wc -l", "--on", "box"],
    ] {
        let output = run(&dir, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let text = stderr(&output);
        assert!(
            text.contains("--herdr") && text.contains("DGRS_BACKEND"),
            "{text}"
        );
        assert!(output.stdout.is_empty(), "no envelope before a connection");
    }
}

/// A stub or a world file is data: terminal commands refuse it and say what to use.
// TEST:cli_terminals[a_stub_has_no_terminals]
#[test]
fn a_stub_has_no_terminals() {
    let dir = config("stub");
    let output = run(&dir, &["--stub", "rex", "ls"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("--dogr-backend"));
}

/// Bad arguments are refused before anything connects: status 2.
// TEST:cli_terminals[bad_arguments_exit_with_2]
#[test]
fn bad_arguments_exit_with_2() {
    let dir = config("bad");
    // clap's own refusals (a missing argument) are status 2 as well.
    assert_eq!(run(&dir, &["label", "t1"]).status.code(), Some(2));
    assert_eq!(run(&dir, &["keys", "t1"]).status.code(), Some(2));
    assert_eq!(run(&dir, &["send", "t1"]).status.code(), Some(2));
    assert_eq!(run(&dir, &["frobnicate"]).status.code(), Some(2));
    // `read` takes a number of lines or the whole scrollback, never both, and a number is a number.
    assert_eq!(
        run(&dir, &["read", "t1", "--lines", "5", "--all"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run(&dir, &["read", "t1", "--lines", "many"]).status.code(),
        Some(2)
    );
    // `wait` needs a terminal, and its limit is a number of seconds.
    assert_eq!(run(&dir, &["wait"]).status.code(), Some(2));
    assert_eq!(
        run(&dir, &["wait", "t1", "--timeout", "soon"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run(&dir, &["wait", "t1", "--output"]).status.code(),
        Some(2)
    );
    // `layout` needs its terminals, a known place, and a resize needs its two words and a share; a share outside 0
    // to 1 is refused before anything connects (here the error is the missing backend, still status 2).
    for args in [
        &["layout"][..],
        &["layout", "split"],
        &["layout", "split", "t1", "--place", "diagonal"],
        &["layout", "split", "t1", "--ratio", "half"],
        &["layout", "move", "t1"],
        &["layout", "swap", "t1"],
        &["layout", "resize", "t1", "t2"],
        &["layout", "resize", "t1", "t2", "--along", "horizontal"],
        &["layout", "resize", "t1", "t2", "--ratio", "0.5"],
        &[
            "layout", "resize", "t1", "t2", "--along", "sideways", "--ratio", "0.5",
        ],
        &["layout", "new-window"],
        // `machine`, `file` and `doc` need their verb; a file read needs a path, and a line count is a positive number.
        &["machine"],
        &["machine", "rm"],
        &["machine", "connect"],
        &["machine", "rename"],
        &["machine", "rename", "box"],
        // An ssh destination and a command are two ways to reach one machine, never both.
        &["machine", "add", "box", "--ssh", "me@box", "--via", "sh -c"],
        &["machine", "add", "box", "--endpoint"],
        &["file"],
        &["file", "read"],
        &["file", "read", "x", "--offset", "0"],
        &["file", "read", "x", "--offset", "first"],
        &["file", "read", "x", "--limit", "-1"],
        &["doc"],
        &["doc", "get"],
        &["doc", "set", "notes"],
        // `exec` takes a line or a program, never both; a limit is a number of seconds; a variable has a value part.
        &["exec", "--line", "ls", "--", "ls"],
        &["exec", "--timeout", "soon", "--", "ls"],
        &["exec", "--timeout"],
        &["exec", "--env"],
    ] {
        assert_eq!(run(&dir, args).status.code(), Some(2), "{args:?}");
    }
}

/// What a terminal shows cannot be made safe to share, so `--redact` with `read` is refused, with the reason, before
/// anything connects.
// TEST:cli_terminals[read_refuses_redaction]
#[test]
fn read_refuses_redaction() {
    let dir = config("redact");
    let output = run(&dir, &["--redact", "read", "t1"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("cannot be redacted"));
    assert!(output.stdout.is_empty());
}

/// `resume-args` wants at least one name, none of them empty, takes a name that begins with dashes, and its answer is
/// not redacted. All of it is said before anything connects.
// TEST:cli_terminals[resume_args_needs_names_and_refuses_redaction]
#[test]
fn resume_args_needs_names_and_refuses_redaction() {
    let dir = config("resume-args");
    let output = run(&dir, &["resume-args", "t1"]);
    assert_eq!(output.status.code(), Some(2));
    let output = run(&dir, &["resume-args", "t1", "--name", ""]);
    assert_eq!(output.status.code(), Some(2));
    let output = run(
        &dir,
        &["--redact", "resume-args", "t1", "--name", "--session"],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("cannot be redacted"));
    assert!(output.stdout.is_empty());
    // A name with dashes is a value of `--name`, not an option of the tool: what is left to say is that no backend
    // was chosen.
    let output = run(&dir, &["resume-args", "t1", "--name", "--session"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("--herdr"), "{}", stderr(&output));
}

/// The lines of a file and the value of a document are the person's own words, so `--redact` is refused for them
/// with the reason, before anything connects. The machine list is the one of the three that can be redacted.
// TEST:cli_terminals[file_and_document_refuse_redaction]
#[test]
fn file_and_document_refuse_redaction() {
    let dir = config("redact-file");
    for args in [
        &["--redact", "file", "read", "/etc/motd"][..],
        &["--redact", "doc", "get", "notes"],
    ] {
        let output = run(&dir, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(stderr(&output).contains("cannot be redacted"), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    // The machine list passes the check and then fails for want of a backend, which is its own message.
    let output = run(&dir, &["--redact", "machine", "ls"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(!stderr(&output).contains("cannot be redacted"));
}

/// What a program writes cannot be made safe to share, so `--redact` with `exec` is refused, with the reason, before
/// anything connects.
// TEST:cli_terminals[exec_refuses_redaction]
#[test]
fn exec_refuses_redaction() {
    let dir = config("redact-exec");
    let output = run(&dir, &["--redact", "exec", "--", "true"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("cannot be redacted"));
    assert!(output.stdout.is_empty());
}

/// The standard input that `exec --stdin` sends is read before any connection and refused when it is longer than the
/// library takes (8 MiB), without reading the rest of a huge pipe; exactly 8 MiB passes this check and then meets the
/// missing backend, which has its own message.
// TEST:cli_terminals[exec_reads_its_input_up_to_the_limit]
#[test]
fn exec_reads_its_input_up_to_the_limit() {
    use std::io::Write;
    use std::process::Stdio;
    let dir = config("exec-input");
    let address = format!("--rex={}", dir.join("missing.sock").display());
    let with_input = |size: usize| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dgrs"))
            .args(common::behind_shell(&[
                &address, "exec", "--stdin", "--", "true",
            ]))
            .env("DGRS_CONFIG_DIR", &dir)
            .env_remove("DGRS_BACKEND")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the tool starts");
        let mut input = child.stdin.take().unwrap();
        // Written from a thread: the tool may stop reading, and a full pipe must not hold this test.
        let writer = std::thread::spawn(move || {
            let _ = input.write_all(&vec![b'x'; size]);
        });
        let output = child.wait_with_output().expect("the tool ends");
        let _ = writer.join();
        output
    };
    let limit = 8 << 20;
    let long = with_input(limit + 1);
    assert_eq!(long.status.code(), Some(2));
    assert!(
        stderr(&long).contains("longer than 8 MiB"),
        "{}",
        stderr(&long)
    );
    let exact = with_input(limit);
    assert_eq!(exact.status.code(), Some(1));
    let text = stderr(&exact);
    assert!(
        text.contains("cannot open the connection") && !text.contains("8 MiB"),
        "{text}"
    );
}

/// A document write cannot be redacted either: what it writes is the person's own value, and the refusal comes before
/// anything connects.
// TEST:cli_terminals[doc_set_refuses_redaction]
#[test]
fn doc_set_refuses_redaction() {
    let dir = config("redact-doc-set");
    let output = run(
        &dir,
        &[
            "--redact",
            "doc",
            "set",
            "notes",
            "--version",
            "0",
            "--value",
            "1",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("cannot be redacted"));
    assert!(output.stdout.is_empty());
}

/// A write needs the version that was read and exactly one place for the value; the command line refuses the rest
/// before anything connects, and a value that is not JSON is refused with status 2.
// TEST:cli_terminals[doc_set_needs_a_version_and_one_value]
#[test]
fn doc_set_needs_a_version_and_one_value() {
    let dir = config("doc-set-usage");
    for args in [
        // No version: a write is never blind.
        &["doc", "set", "notes", "--value", "1"][..],
        // No value at all, and two places for the value.
        &["doc", "set", "notes", "--version", "0"][..],
        &[
            "doc",
            "set",
            "notes",
            "--version",
            "0",
            "--value",
            "1",
            "--stdin",
        ][..],
        // A version that is not a number.
        &["doc", "set", "notes", "--version", "new", "--value", "1"][..],
    ] {
        let output = run(&dir, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

/// The value that `doc set --stdin` reads is held to the core's 1 MiB before any connection; exactly 1 MiB passes this
/// check and then meets the missing backend, which has its own message. The filler is one JSON string of the wanted
/// length: a document is also checked as JSON once it is read and before a backend is looked for (D39), so a filler
/// that is not JSON would stop at that check and never show the size boundary this test is about.
// TEST:cli_terminals[doc_set_reads_its_value_up_to_the_limit]
#[test]
fn doc_set_reads_its_value_up_to_the_limit() {
    use std::io::Write;
    use std::process::Stdio;
    let dir = config("doc-set-input");
    let address = format!("--rex={}", dir.join("missing.sock").display());
    let with_input = |size: usize| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dgrs"))
            .args(common::behind_shell(&[
                &address,
                "doc",
                "set",
                "notes",
                "--version",
                "0",
                "--stdin",
            ]))
            .env("DGRS_CONFIG_DIR", &dir)
            .env_remove("DGRS_BACKEND")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the tool starts");
        let mut input = child.stdin.take().unwrap();
        // Written from a thread: the tool may stop reading, and a full pipe must not hold this test.
        let writer = std::thread::spawn(move || {
            // `"xxx..."`: exactly `size` bytes, and JSON.
            let mut document = vec![b'x'; size];
            document[0] = b'"';
            document[size - 1] = b'"';
            let _ = input.write_all(&document);
        });
        let output = child.wait_with_output().expect("the tool ends");
        let _ = writer.join();
        output
    };
    let limit = 1 << 20;
    let long = with_input(limit + 1);
    assert_eq!(long.status.code(), Some(2));
    assert!(
        stderr(&long).contains("longer than 1 MiB"),
        "{}",
        stderr(&long)
    );
    let exact = with_input(limit);
    assert_eq!(exact.status.code(), Some(1));
    let text = stderr(&exact);
    assert!(
        text.contains("cannot open the connection") && !text.contains("1 MiB"),
        "{text}"
    );
}

/// The path a put gives back cannot be redacted, and the refusal comes before anything connects.
// TEST:cli_terminals[put_refuses_redaction]
#[test]
fn put_refuses_redaction() {
    let dir = config("redact-put");
    let file = dir.join("note.txt");
    std::fs::write(&file, b"x").unwrap();
    let output = run(
        &dir,
        &[
            "--redact",
            "put",
            "herdr:t1",
            "--file",
            file.to_str().unwrap(),
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("cannot be redacted"));
    assert!(output.stdout.is_empty());
}

/// The path a file edit gives back is a folder of the person's machine, so a request to hide it is refused with
/// status 2 before anything is read or connected.
// TEST:cli_terminals[file_edit_refuses_redaction]
#[test]
fn file_edit_refuses_redaction() {
    let dir = config("redact-file-edit");
    let output = run(
        &dir,
        &[
            "--redact",
            "file",
            "edit",
            "/etc/motd",
            "--old",
            "a",
            "--new",
            "b",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("cannot be redacted"));
    assert!(output.stdout.is_empty());
}

/// Every replacement needs its old and its new text: the command line refuses a missing list, and a count that does
/// not match is refused with its own words, all before anything connects. A text that begins with a dash is a text.
// TEST:cli_terminals[file_edit_needs_every_old_text_with_its_new_one]
#[test]
fn file_edit_needs_every_old_text_with_its_new_one() {
    let dir = config("file-edit-usage");
    for args in [
        // No replacement at all, no new text, no old text, no file.
        &["file", "edit", "/x"][..],
        &["file", "edit", "/x", "--old", "a"][..],
        &["file", "edit", "/x", "--new", "b"][..],
        &["file", "edit", "--old", "a", "--new", "b"][..],
    ] {
        let output = run(&dir, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    // Two old texts and one new one: said before a backend is looked for.
    let output = run(
        &dir,
        &[
            "file", "edit", "/x", "--old", "a", "--old", "b", "--new", "c",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("every --old needs its --new: got 2 old and 1 new"),
        "{}",
        stderr(&output)
    );
    // A text with a leading dash is taken as the text, not as an option; the line is whole, so what stops it is the
    // missing backend and not the command line.
    let output = run(&dir, &["file", "edit", "/x", "--old", "-a", "--new", "--b"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        !stderr(&output).contains("unexpected argument"),
        "{}",
        stderr(&output)
    );
}

/// The path a file write gives back is a folder of the person's machine, so a request to hide it is refused with
/// status 2 before the file is read or anything is connected.
// TEST:cli_terminals[file_write_refuses_redaction]
#[test]
fn file_write_refuses_redaction() {
    let dir = config("redact-file-write");
    let file = dir.join("content.txt");
    std::fs::write(&file, b"x").unwrap();
    let output = run(
        &dir,
        &[
            "--redact",
            "file",
            "write",
            "/tmp/x",
            "--from",
            file.to_str().unwrap(),
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("cannot be redacted"));
    assert!(output.stdout.is_empty());
}

/// A file write needs a path and exactly one place for the content (a file of this computer or the pipe); the command
/// line refuses the rest before anything connects. `--replace` is a switch and takes no value.
// TEST:cli_terminals[file_write_needs_a_path_and_one_source]
#[test]
fn file_write_needs_a_path_and_one_source() {
    let dir = config("file-write-usage");
    for args in [
        // No content at all, no path, two places for the content.
        &["file", "write", "/x"][..],
        &["file", "write", "--stdin"][..],
        &["file", "write", "/x", "--from", "a.txt", "--stdin"][..],
        // A switch with a value.
        &["file", "write", "/x", "--stdin", "--replace", "yes"][..],
    ] {
        let output = run(&dir, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    // A whole line passes the command line; what stops it is the missing backend.
    let output = run(&dir, &["file", "write", "/x", "--stdin", "--replace"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        !stderr(&output).contains("unexpected argument"),
        "{}",
        stderr(&output)
    );
}

/// A file for `file write --from` is held to the core's 8 MiB before any connection, a folder or a missing file is
/// refused with its own words, and exactly 8 MiB passes this check and then meets the missing backend.
// TEST:cli_terminals[file_write_reads_a_file_up_to_the_limit]
#[test]
fn file_write_reads_a_file_up_to_the_limit() {
    let dir = config("file-write-file");
    let address = format!("--rex={}", dir.join("missing.sock").display());
    let limit = 8 << 20;
    let write = |path: &Path| {
        run(
            &dir,
            &[
                &address,
                "file",
                "write",
                "/tmp/x",
                "--from",
                path.to_str().unwrap(),
            ],
        )
    };

    let long = dir.join("long.bin");
    std::fs::write(&long, vec![0u8; limit + 1]).unwrap();
    let output = write(&long);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("at most"), "{}", stderr(&output));

    let output = write(&dir);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("not a regular file"),
        "{}",
        stderr(&output)
    );

    let output = write(&dir.join("missing.bin"));
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("cannot read"),
        "{}",
        stderr(&output)
    );

    let exact = dir.join("exact.bin");
    std::fs::write(&exact, vec![0u8; limit]).unwrap();
    let output = write(&exact);
    assert_eq!(output.status.code(), Some(1));
    let text = stderr(&output);
    assert!(
        text.contains("cannot open the connection") && !text.contains("8 MiB"),
        "{text}"
    );
}

/// The content that `file write --stdin` reads is held to 8 MiB before any connection.
// TEST:cli_terminals[file_write_reads_stdin_up_to_the_limit]
#[test]
fn file_write_reads_stdin_up_to_the_limit() {
    use std::io::Write;
    use std::process::Stdio;
    let dir = config("file-write-stdin");
    let address = format!("--rex={}", dir.join("missing.sock").display());
    let limit = 8 << 20;
    let with_input = |size: usize| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dgrs"))
            .args(common::behind_shell(&[
                &address, "file", "write", "/tmp/x", "--stdin",
            ]))
            .env("DGRS_CONFIG_DIR", &dir)
            .env_remove("DGRS_BACKEND")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the tool starts");
        let mut input = child.stdin.take().unwrap();
        // Written from a thread: the tool may stop reading, and a full pipe must not hold this test.
        let writer = std::thread::spawn(move || {
            let _ = input.write_all(&vec![b'x'; size]);
        });
        let output = child.wait_with_output().expect("the tool ends");
        let _ = writer.join();
        output
    };
    let long = with_input(limit + 1);
    assert_eq!(long.status.code(), Some(2));
    assert!(
        stderr(&long).contains("longer than 8 MiB"),
        "{}",
        stderr(&long)
    );
    let exact = with_input(limit);
    assert_eq!(exact.status.code(), Some(1));
    let text = stderr(&exact);
    assert!(
        text.contains("cannot open the connection") && !text.contains("8 MiB"),
        "{text}"
    );
}

/// A put needs exactly one place for the content, and a name when the content comes from the pipe; the command line
/// refuses the rest before anything connects.
// TEST:cli_terminals[put_needs_one_source_and_a_name_for_stdin]
#[test]
fn put_needs_one_source_and_a_name_for_stdin() {
    let dir = config("put-usage");
    for args in [
        // No content at all.
        &["put", "herdr:t1"][..],
        // Two places for the content.
        &[
            "put", "herdr:t1", "--file", "a.txt", "--stdin", "--name", "a",
        ][..],
        // The pipe has no name of its own.
        &["put", "herdr:t1", "--stdin"][..],
    ] {
        let output = run(&dir, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

/// A file for `put --file` is held to the core's 8 MiB before any connection (said from its size, without reading it),
/// a folder or a missing file is refused with its own words, and exactly 8 MiB passes this check and then meets the
/// missing backend, which has its own message.
// TEST:cli_terminals[put_reads_a_file_up_to_the_limit]
#[test]
fn put_reads_a_file_up_to_the_limit() {
    let dir = config("put-file");
    let address = format!("--rex={}", dir.join("missing.sock").display());
    let limit = 8 << 20;
    let put = |path: &Path| {
        run(
            &dir,
            &[
                &address,
                "put",
                "herdr:t1",
                "--file",
                path.to_str().unwrap(),
            ],
        )
    };

    let long = dir.join("long.bin");
    std::fs::write(&long, vec![0u8; limit + 1]).unwrap();
    let output = put(&long);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("at most"), "{}", stderr(&output));

    let output = put(&dir);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("not a regular file"),
        "{}",
        stderr(&output)
    );

    let output = put(&dir.join("missing.bin"));
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).contains("cannot read"),
        "{}",
        stderr(&output)
    );

    let exact = dir.join("exact.bin");
    std::fs::write(&exact, vec![0u8; limit]).unwrap();
    let output = put(&exact);
    assert_eq!(output.status.code(), Some(1));
    let text = stderr(&output);
    assert!(
        text.contains("cannot open the connection") && !text.contains("8 MiB"),
        "{text}"
    );
}

/// The content that `put --stdin` reads is held to 8 MiB before any connection.
// TEST:cli_terminals[put_reads_stdin_up_to_the_limit]
#[test]
fn put_reads_stdin_up_to_the_limit() {
    use std::io::Write;
    use std::process::Stdio;
    let dir = config("put-stdin");
    let address = format!("--rex={}", dir.join("missing.sock").display());
    let limit = 8 << 20;
    let with_input = |size: usize| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dgrs"))
            .args(common::behind_shell(&[
                &address, "put", "herdr:t1", "--stdin", "--name", "a.bin",
            ]))
            .env("DGRS_CONFIG_DIR", &dir)
            .env_remove("DGRS_BACKEND")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the tool starts");
        let mut input = child.stdin.take().unwrap();
        // Written from a thread: the tool may stop reading, and a full pipe must not hold this test.
        let writer = std::thread::spawn(move || {
            let _ = input.write_all(&vec![b'x'; size]);
        });
        let output = child.wait_with_output().expect("the tool ends");
        let _ = writer.join();
        output
    };
    let long = with_input(limit + 1);
    assert_eq!(long.status.code(), Some(2));
    assert!(
        stderr(&long).contains("longer than 8 MiB"),
        "{}",
        stderr(&long)
    );
    let exact = with_input(limit);
    assert_eq!(exact.status.code(), Some(1));
    let text = stderr(&exact);
    assert!(
        text.contains("cannot open the connection") && !text.contains("8 MiB"),
        "{text}"
    );
}

/// A connection is saved, listed, made current, given write permission and forgotten.
// TEST:cli_terminals[a_connection_is_saved_selected_and_forgotten]
#[test]
fn a_connection_is_saved_selected_and_forgotten() {
    let dir = config("saved");
    let list = json(&run(&dir, &["use", "--list"]));
    assert_eq!(list["schema"], "dgr.connections/1");
    assert!(list["current"].is_null());
    assert_eq!(list["connections"].as_object().unwrap().len(), 0);

    let saved = json(&run(
        &dir,
        &["use", "lab", "--rex=unix:///tmp/dgr-cli-lab.sock"],
    ));
    assert_eq!(saved["current"], "lab");
    assert_eq!(saved["connections"]["lab"]["kind"], "rex");
    assert_eq!(saved["connections"]["lab"]["write"], false);
    assert_eq!(
        saved["connections"]["lab"]["address"],
        "unix:///tmp/dgr-cli-lab.sock"
    );

    // A herdr-core is kept by its session name; a bare flag keeps none (decided at every use), and a bare `--rex` is
    // the Rex server of this computer.
    let second = json(&run(&dir, &["use", "core", "--herdr=work"]));
    assert_eq!(second["current"], "core");
    assert_eq!(second["connections"]["core"]["kind"], "herdr");
    assert_eq!(second["connections"]["core"]["address"], "work");
    let third = json(&run(&dir, &["use", "here", "--herdr"]));
    assert_eq!(third["connections"]["here"]["kind"], "herdr");
    assert_eq!(third["connections"]["here"]["address"], "");
    let fourth = json(&run(&dir, &["use", "rx", "--rex"]));
    assert_eq!(fourth["connections"]["rx"]["kind"], "rex");
    assert_eq!(fourth["connections"]["rx"]["address"], "");

    // Selecting by name, and changing the permission without the address.
    assert_eq!(json(&run(&dir, &["use", "lab"]))["current"], "lab");
    let allowed = json(&run(&dir, &["use", "lab", "--write"]));
    assert_eq!(allowed["connections"]["lab"]["write"], true);
    assert_eq!(allowed["connections"]["core"]["write"], false);

    // `--redact` leaves the addresses out.
    let redacted = json(&run(&dir, &["use", "--list", "--redact"]));
    assert!(redacted["connections"]["lab"].get("address").is_none());

    let forgotten = json(&run(&dir, &["use", "lab", "--forget"]));
    assert!(forgotten["connections"].get("lab").is_none());
    assert!(forgotten["current"].is_null());
    // The file is private: it names hosts.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains("connections")
            })
            .expect("the connections file is in the folder");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{file:?} is {mode:o}");
    }
}

/// `use` refuses what does not make sense, with status 2 and a message that lists the forms.
// TEST:cli_terminals[use_refuses_what_does_not_make_sense]
#[test]
fn use_refuses_what_does_not_make_sense() {
    let dir = config("use-bad");
    let refused = |args: &[&str]| {
        let output = run(&dir, args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            stderr(&output)
        );
        stderr(&output)
    };
    // An address with no name, a name that was never saved, a bad name, a relative socket and a stub.
    refused(&["use", "--rex=unix:///tmp/x.sock"]);
    assert!(refused(&["use", "ghost"]).contains("ghost"));
    refused(&["use", "bad name", "--rex=unix:///tmp/x.sock"]);
    refused(&["use", "rel", "--rex=relative.sock"]);
    refused(&["use", "rel", "--herdr=a/b"]);
    refused(&["use", "stub", "--stub", "rex"]);
    refused(&["use", "ghost", "--forget"]);
    refused(&["use", "ghost", "--write"]);
    // Both address kinds at once.
    refused(&["use", "both", "--herdr", "--rex=unix:///tmp/b.sock"]);
    // The old flag is gone.
    refused(&["use", "old", "--socket", "/tmp/a.sock"]);
}

/// A showing command follows the saved connection; a source flag still wins, and so does a named stub. With nothing
/// saved and nothing named it is an error, never sample data.
// TEST:cli_terminals[a_showing_command_follows_the_saved_connection]
#[test]
fn a_showing_command_follows_the_saved_connection() {
    let dir = config("follow");
    // Nothing saved and nothing named: an error that says how to name a backend, not a made-up answer.
    let empty = run(&dir, &["info"]);
    assert_eq!(empty.status.code(), Some(2), "{}", stderr(&empty));
    assert!(empty.stdout.is_empty());
    // The sample data is one flag away.
    assert_eq!(
        json(&run(&dir, &["info", "--stub", "herdr"]))["kind"],
        "herdr"
    );
    run(
        &dir,
        &["use", "lab", "--rex=unix:///tmp/dgr-cli-nobody.sock"],
    );
    // Now `info` goes to the saved Rex, which is not running: a failure of the connection, not sample data.
    let output = run(&dir, &["info"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    // The environment variable beats the saved current connection and a name that does not exist is refused.
    let named = Command::new(env!("CARGO_BIN_EXE_dgrs"))
        .args(common::behind_shell(&["info"]))
        .env("DGRS_CONFIG_DIR", &dir)
        .env("DGRS_BACKEND", "ghost")
        .output()
        .unwrap();
    assert_eq!(named.status.code(), Some(2));
    // A flag beats the saved connection.
    assert_eq!(json(&run(&dir, &["info", "--stub", "rex"]))["kind"], "rex");
}

/// A scratch tree under `/tmp` (short enough for a socket path), emptied first and removed when dropped.
#[cfg(unix)]
struct Tree(PathBuf);

#[cfg(unix)]
impl Tree {
    /// Makes a fresh tree with its own `home`, `state`, `config` and `run` folders.
    ///
    /// * `name` - what the test is about; it keeps the trees of two tests apart.
    fn new(name: &str) -> Tree {
        let root = PathBuf::from(format!("/tmp/dgr-cli-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for folder in ["home", "state", "xdg-config", "run", "dgr-config"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        Tree(root)
    }

    /// A path inside the tree.
    fn path(&self, relative: &str) -> PathBuf {
        self.0.join(relative)
    }

    /// Runs the tool the way a person on a computer with nothing of herdr-core or Rex would: the four places a
    /// herdr-core socket can be named are empty or point into the tree, and the tool's own folder is in the tree.
    ///
    /// * `envs` - what the test sets on top (a `None` value removes the variable).
    /// * `args` - the command line, as the tests write it everywhere (`shell` is put in front when needed).
    fn run(&self, envs: &[(&str, Option<&str>)], args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dgrs"));
        command
            .args(common::behind_shell(args))
            .env("HOME", self.path("home"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_CONFIG_HOME", self.path("xdg-config"))
            .env("DGRS_CONFIG_DIR", self.path("dgr-config"))
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("HC_SOCKET")
            .env_remove("HC_SESSION")
            .env_remove("DGRS_BACKEND")
            .env_remove("DOGR_SHELL_REX");
        for (name, value) in envs {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        command.output().expect("the tool starts")
    }
}

#[cfg(unix)]
impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A Unix socket that accepts a connection and drops it at once: enough for the tool to find "a core" and then fail
/// at the first word, which tells the test that discovery chose this path.
///
/// * `path` - where to bind; its folders are made.
///
/// Returns the listener, which must stay alive while the test runs.
#[cfg(unix)]
fn fake_core(path: &Path) -> std::os::unix::net::UnixListener {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(path).unwrap();
    let accepting = listener.try_clone().unwrap();
    std::thread::spawn(move || {
        for stream in accepting.incoming() {
            drop(stream);
        }
    });
    listener
}

/// `--herdr` finds the herdr-core by the session's name, the way `hc` does. No core there is a clear failure (status
/// one) that names the session and says how to start one. The session comes from the flag, then `HC_SESSION`, then
/// `default`, and a name that could escape its folder is refused (status two).
// TEST:cli_terminals[a_herdr_flag_finds_the_core_by_its_session]
#[cfg(unix)]
#[test]
fn a_herdr_flag_finds_the_core_by_its_session() {
    let tree = Tree::new("herdr");
    let run_dir = tree.path("run");
    let run = run_dir.to_str().unwrap();

    // Nothing listens: the message names the session and the way out, and nothing is written anywhere.
    let missing = tree.run(&[("XDG_RUNTIME_DIR", Some(run))], &["ls", "--herdr=work"]);
    assert_eq!(missing.status.code(), Some(1), "{}", stderr(&missing));
    let text = stderr(&missing);
    assert!(text.contains("session `work`"), "{text}");
    assert!(text.contains("hc server start"), "{text}");
    assert!(missing.stdout.is_empty());

    // A bare flag is the session `default`, and `HC_SESSION` names another one.
    let bare = tree.run(&[("XDG_RUNTIME_DIR", Some(run))], &["ls", "--herdr"]);
    assert!(
        stderr(&bare).contains("session `default`"),
        "{}",
        stderr(&bare)
    );
    let env = tree.run(
        &[("XDG_RUNTIME_DIR", Some(run)), ("HC_SESSION", Some("envs"))],
        &["ls", "--herdr"],
    );
    assert!(stderr(&env).contains("session `envs`"), "{}", stderr(&env));
    // The flag beats the environment.
    let flag = tree.run(
        &[("XDG_RUNTIME_DIR", Some(run)), ("HC_SESSION", Some("envs"))],
        &["ls", "--herdr=work"],
    );
    assert!(
        stderr(&flag).contains("session `work`"),
        "{}",
        stderr(&flag)
    );

    // A name that is a path, or an empty-looking one that is not blank, is a mistake of the person.
    for bad in ["a/b", "..", "x:y"] {
        let arg = format!("--herdr={bad}");
        let output = tree.run(&[("XDG_RUNTIME_DIR", Some(run))], &["ls", &arg]);
        assert_eq!(output.status.code(), Some(2), "{bad}: {}", stderr(&output));
    }

    // A core that listens at `$XDG_RUNTIME_DIR/herdr-core/<session>.sock` is found: the failure is no longer "nobody
    // is listening" (this fake closes the connection, so the first word fails instead).
    let _core = fake_core(&tree.path("run/herdr-core/work.sock"));
    let found = tree.run(&[("XDG_RUNTIME_DIR", Some(run))], &["ls", "--herdr=work"]);
    assert!(
        !stderr(&found).contains("is listening"),
        "{}",
        stderr(&found)
    );
    assert_eq!(found.status.code(), Some(1), "{}", stderr(&found));

    // `HC_SOCKET` wins over the session: it names a place where nobody listens, so the failure is back.
    let socket = tree.path("elsewhere.sock");
    let named = tree.run(
        &[
            ("XDG_RUNTIME_DIR", Some(run)),
            ("HC_SOCKET", Some(socket.to_str().unwrap())),
        ],
        &["ls", "--herdr=work"],
    );
    assert!(
        stderr(&named).contains("is listening"),
        "{}",
        stderr(&named)
    );
    assert!(
        stderr(&named).contains("elsewhere.sock"),
        "{}",
        stderr(&named)
    );
}

/// The socket in `config.toml` (`socket = "..."`, top level) is used when `HC_SOCKET` is not set.
// TEST:cli_terminals[a_herdr_flag_reads_the_config_file_socket]
#[cfg(unix)]
#[test]
fn a_herdr_flag_reads_the_config_file_socket() {
    let tree = Tree::new("herdr-config");
    let socket = tree.path("configured.sock");
    let _core = fake_core(&socket);
    let folder = tree.path("xdg-config/herdr-core");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("config.toml"),
        format!("socket = \"{}\"\n", socket.display()),
    )
    .unwrap();
    let found = tree.run(&[], &["ls", "--herdr"]);
    assert!(
        !stderr(&found).contains("is listening"),
        "{}",
        stderr(&found)
    );
    assert_eq!(found.status.code(), Some(1), "{}", stderr(&found));
}

/// With no runtime folder named, a Mac keeps the socket under the state folder
/// (`$XDG_STATE_HOME/herdr-core/<session>/<session>.sock`). Linux has `/run/user/<uid>` for that, which a test cannot
/// empty, so this one is for a Mac only.
// TEST:cli_terminals[a_herdr_flag_finds_the_state_folder_socket_on_a_mac]
#[cfg(target_os = "macos")]
#[test]
fn a_herdr_flag_finds_the_state_folder_socket_on_a_mac() {
    let tree = Tree::new("herdr-state");
    let _core = fake_core(&tree.path("state/herdr-core/work/work.sock"));
    let found = tree.run(&[], &["ls", "--herdr=work"]);
    assert!(
        !stderr(&found).contains("is listening"),
        "{}",
        stderr(&found)
    );
    assert_eq!(found.status.code(), Some(1), "{}", stderr(&found));
}

/// A saved herdr-core connection keeps the session, not the socket: `-c NAME` and the current choice both ask `hc`'s
/// rules again at every use, `-c` beats `DGRS_BACKEND`, an unknown name is a mistake (status 2), and `-c` counts as a
/// source so it cannot be mixed with another.
// TEST:cli_terminals[a_saved_herdr_connection_follows_its_session]
#[cfg(unix)]
#[test]
fn a_saved_herdr_connection_follows_its_session() {
    let tree = Tree::new("saved-herdr");
    let run_dir = tree.path("run");
    let env = [("XDG_RUNTIME_DIR", Some(run_dir.to_str().unwrap()))];
    let saved = tree.run(&[], &["use", "hc", "--herdr=work", "--write"]);
    assert!(saved.status.success(), "{}", stderr(&saved));

    // The current connection and `-c hc` are the same choice: both look for the session `work`.
    for args in [&["ls"][..], &["-c", "hc", "ls"]] {
        let output = tree.run(&env, args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert!(
            stderr(&output).contains("session `work`"),
            "{args:?}: {}",
            stderr(&output)
        );
    }
    // The saved choice follows the core when it appears, with no new `use`.
    let _core = fake_core(&tree.path("run/herdr-core/work.sock"));
    let found = tree.run(&env, &["-c", "hc", "ls"]);
    assert!(
        !stderr(&found).contains("is listening"),
        "{}",
        stderr(&found)
    );

    // `-c` beats the environment's choice; an unknown name and a second source are refused.
    let beats = tree.run(
        &[
            ("XDG_RUNTIME_DIR", Some(run_dir.to_str().unwrap())),
            ("DGRS_BACKEND", Some("ghost")),
        ],
        &["-c", "hc", "ls"],
    );
    assert!(
        !stderr(&beats).contains("ghost"),
        "-c is stronger than DGRS_BACKEND: {}",
        stderr(&beats)
    );
    let unknown = tree.run(&env, &["-c", "ghost", "ls"]);
    assert_eq!(unknown.status.code(), Some(2), "{}", stderr(&unknown));
    let two = tree.run(&env, &["-c", "hc", "--stub", "rex", "ls"]);
    assert_eq!(two.status.code(), Some(2), "{}", stderr(&two));
    assert!(
        stderr(&two).contains("choose one source"),
        "{}",
        stderr(&two)
    );
}

/// A bare `--rex` asks the `rex` program of this computer where its server listens (`rex server status --json`, with
/// autostart off, so asking never starts a server). `DOGR_SHELL_REX` names the program; it must be an absolute path.
/// No server running, and no program at all, are clear failures.
// TEST:cli_terminals[a_rex_flag_with_no_value_asks_the_rex_program]
#[cfg(unix)]
#[test]
fn a_rex_flag_with_no_value_asks_the_rex_program() {
    use std::os::unix::fs::PermissionsExt;
    let tree = Tree::new("rex-local");
    let socket = tree.path("rex-server.sock");
    let _server = fake_core(&socket);
    let asked = tree.path("asked.txt");
    let script = |name: &str, body: &str| -> PathBuf {
        let path = tree.path(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    // The fake records what it was asked and with which autostart setting, then names the fake server.
    let rex = script(
        "rex",
        &format!(
            "echo \"$* autostart=$REX_AUTOSTART\" > '{}'\ncat <<'EOF'\n{{\"endpoint\": \"unix://{}\", \"listeners\": [{{\"transport\": \"unix\", \"addresses\": [\"{}\"], \"primary\": true}}]}}\nEOF",
            asked.display(),
            socket.display(),
            socket.display()
        ),
    );
    let found = tree.run(&[("DOGR_SHELL_REX", rex.to_str())], &["ls", "--rex"]);
    // The fake server closes the connection, so the failure is the connection's, not the program's or the lookup's.
    assert_eq!(found.status.code(), Some(1), "{}", stderr(&found));
    assert!(
        !stderr(&found).contains("no Rex server") && !stderr(&found).contains("was not found"),
        "{}",
        stderr(&found)
    );
    assert_eq!(
        std::fs::read_to_string(&asked).unwrap().trim(),
        "server status --json autostart=0"
    );

    // No server running.
    let idle = script("rex-idle", "echo 'the server is not running' >&2\nexit 1");
    let output = tree.run(&[("DOGR_SHELL_REX", idle.to_str())], &["ls", "--rex"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("no Rex server is running"),
        "{}",
        stderr(&output)
    );

    // A program named by a relative path is a mistake of the person.
    let relative = tree.run(&[("DOGR_SHELL_REX", Some("rex"))], &["ls", "--rex"]);
    assert_eq!(relative.status.code(), Some(2), "{}", stderr(&relative));

    // No program anywhere: PATH has no `rex` and neither has the scratch home.
    let none = tree.run(&[("PATH", Some("/nonexistent"))], &["ls", "--rex"]);
    assert_eq!(none.status.code(), Some(1), "{}", stderr(&none));
    assert!(
        stderr(&none).contains("`rex` program was not found"),
        "{}",
        stderr(&none)
    );
}
