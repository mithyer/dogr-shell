//! The pure parts of the `ssh` support (design section 8): targets, the arguments of a run and the meaning of a
//! failed run. Nothing here starts a process.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use dogr_shell::ssh::{SshOptions, SshTarget, failure};
use dogr_shell::{ActionRequired, ErrorKind};

/// Turns the arguments of a run into plain text for comparison.
fn text(args: Vec<OsString>) -> Vec<String> {
    args.into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn targets_are_checked() {
    for (input, destination, port) in [
        ("host", "host", None),
        ("alice@build.example.com", "alice@build.example.com", None),
        (
            "alice@build.example.com:2222",
            "alice@build.example.com",
            Some(2222),
        ),
        ("10.0.0.7:22", "10.0.0.7", Some(22)),
        ("my_alias-1", "my_alias-1", None),
        ("::1", "::1", None),
        ("[::1]", "::1", None),
        ("[fe80::1]:2200", "fe80::1", Some(2200)),
    ] {
        let target = SshTarget::parse(input).unwrap_or_else(|e| panic!("{input}: {e}"));
        assert_eq!(target.destination(), destination, "{input}");
        assert_eq!(target.port(), port, "{input}");
    }
    for bad in [
        "",
        "@host",
        "alice@",
        "-oProxyCommand=x",
        "-host",
        "alice@-host",
        "ho st",
        "host\n",
        "host;ls",
        "host:0",
        "host:70000",
        "host:abc",
        "[::1",
        "[::1]x",
        "a@b@c",
        "ssh://host",
    ] {
        let error = SshTarget::parse(bad).expect_err(bad);
        assert_eq!(error.kind, ErrorKind::Unsupported, "{bad:?}");
        assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{bad:?}");
    }
    // Made from parts, the same rules hold.
    assert!(SshTarget::new("host", Some("alice"), Some(22)).is_ok());
    assert!(SshTarget::new("-x", None, None).is_err());
    assert!(SshTarget::new("host", Some("a:b"), None).is_err());
    assert!(SshTarget::new("host", None, Some(0)).is_err());
}

#[test]
fn the_order_and_the_defaults() {
    let target = SshTarget::parse("alice@host:2222").unwrap();
    let args = text(
        SshOptions::default()
            .args(&target, &["-L".into(), "a:b".into()], Some("cat"))
            .unwrap(),
    );
    assert_eq!(
        args,
        [
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-o",
            "LogLevel=ERROR",
            "-p",
            "2222",
            "-T",
            "-L",
            "a:b",
            "--",
            "alice@host",
            "cat",
        ]
    );
    // No remote command: the destination is last.
    let args = text(SshOptions::default().args(&target, &[], None).unwrap());
    assert_eq!(&args[args.len() - 2..], ["--", "alice@host"]);
    // Durations round to whole seconds, never to zero.
    let quick = SshOptions {
        connect_timeout: Duration::from_millis(200),
        alive_interval: Duration::from_millis(0),
        alive_count: 0,
        ..SshOptions::default()
    };
    let args = text(quick.args(&target, &[], None).unwrap());
    for expected in [
        "ConnectTimeout=1",
        "ServerAliveInterval=1",
        "ServerAliveCountMax=1",
    ] {
        assert!(args.contains(&expected.to_owned()), "{expected}: {args:?}");
    }
}

#[test]
fn an_identity_file_keeps_other_keys_out() {
    let target = SshTarget::parse("host").unwrap();
    let options = SshOptions {
        config_file: Some(PathBuf::from("/scratch/ssh_config")),
        identity_file: Some(PathBuf::from("/scratch/key")),
        extra_options: vec![("UserKnownHostsFile".into(), "/scratch/known_hosts".into())],
        ..SshOptions::default()
    };
    let args = text(options.args(&target, &[], None).unwrap());
    // The configuration file is the very first thing, and the identity comes with `IdentitiesOnly`.
    assert_eq!(&args[..2], ["-F", "/scratch/ssh_config"]);
    let at = |needle: &str| {
        args.iter()
            .position(|a| a == needle)
            .unwrap_or_else(|| panic!("{needle}"))
    };
    assert_eq!(args[at("IdentitiesOnly=yes") + 1], "-i");
    assert_eq!(args[at("-i") + 1], "/scratch/key");
    assert!(args.contains(&"UserKnownHostsFile=/scratch/known_hosts".to_owned()));
}

#[test]
fn extra_options_are_checked() {
    let target = SshTarget::parse("host").unwrap();
    for (name, value) in [
        ("", "x"),
        ("Proxy Command", "x"),
        ("A=B", "x"),
        ("Name", "line\nbreak"),
    ] {
        let options = SshOptions {
            extra_options: vec![(name.into(), value.into())],
            ..SshOptions::default()
        };
        let error = options.args(&target, &[], None).expect_err(name);
        assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{name:?}");
    }
}

#[test]
fn failures_are_classified() {
    let case = |stderr: &str, status: Option<i32>| failure(stderr, status);
    for (stderr, kind, action) in [
        (
            "alice@host: Permission denied (publickey,password).",
            ErrorKind::Transport,
            Some(ActionRequired::AuthFailed),
        ),
        (
            "Received disconnect from 10.0.0.1 port 22:2: Too many authentication failures",
            ErrorKind::Transport,
            Some(ActionRequired::AuthFailed),
        ),
        (
            "Host key verification failed.",
            ErrorKind::Transport,
            Some(ActionRequired::HostKey),
        ),
        (
            "@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@\nHost key verification failed.",
            ErrorKind::Transport,
            Some(ActionRequired::HostKey),
        ),
        (
            "ssh: Could not resolve hostname nowhere: nodename nor servname provided, or not known",
            ErrorKind::Transport,
            Some(ActionRequired::Unreachable),
        ),
        (
            "ssh: connect to host 10.0.0.9 port 22: Connection refused",
            ErrorKind::Transport,
            Some(ActionRequired::Unreachable),
        ),
        (
            "ssh: connect to host 10.0.0.9 port 22: Operation timed out",
            ErrorKind::Timeout,
            Some(ActionRequired::Unreachable),
        ),
    ] {
        let error = case(stderr, Some(255));
        assert_eq!((error.kind, error.action), (kind, action), "{stderr}");
        // The message names the class; it never repeats what ssh printed (a host or an account).
        assert!(!error.message.contains("10.0.0"), "{}", error.message);
        assert!(!error.message.contains("alice"), "{}", error.message);
    }
    // The remote command was not found.
    let error = case("sh: rex: command not found", Some(127));
    assert_eq!(error.kind, ErrorKind::NotFound);
    assert_eq!(error.action, Some(ActionRequired::BackendMissing));
    // Anything else keeps the last line, cleaned and cut.
    let long = format!("first line\n{}\u{7}\n\n", "x".repeat(500));
    let error = case(&long, Some(255));
    assert_eq!(error.kind, ErrorKind::Transport);
    assert!(
        error
            .message
            .starts_with("ssh failed (exit status 255): xxx"),
        "{}",
        error.message
    );
    assert!(error.message.len() < 260, "{}", error.message.len());
    assert!(!error.message.contains('\u{7}'));
    assert!(!error.message.contains("first line"));
    let error = case("", Some(3));
    assert_eq!(error.message, "ssh failed (exit status 3)");
    let error = case("", None);
    assert_eq!(error.message, "ssh was ended by a signal");
}
