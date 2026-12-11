//! A scratch `sshd` for the live tests of the SSH support (design sections 8 and 13).
//!
//! The server is an ordinary user's `sshd -D` on a spare loopback port, with its own host key, its own
//! `authorized_keys` and its own client configuration, so a test goes through the real `ssh` program and a real
//! server without touching the owner's `~/.ssh` (`known_hosts`, keys, configuration, agent) or any running `sshd`.
//!
//! Every login runs a `ForceCommand` wrapper. It throws the inherited environment away and runs the command that
//! was asked for with the scratch environment of a [`RemoteEnv`], and `~/.local/bin/rex` of the scratch home is the
//! `rex` the other computer "has". The owner's `rex` is never found, and no remote login shell setup of the owner
//! decides anything.
#![cfg(unix)]

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dogr_shell::rex::{LocalEnd, RemoteSocket, TunnelOptions};
use dogr_shell::ssh::{SshOptions, SshTarget};

use super::isolated::{IsolatedRex, RemoteEnv, environment};

/// The program that is run. A full path is required by `sshd` itself.
const SSHD: &str = "/usr/sbin/sshd";
/// The key generator.
const KEYGEN: &str = "/usr/bin/ssh-keygen";

/// Live tests of one process share a scratch folder name, so they run one after the other.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// A scratch `sshd` and the client files that go with it.
///
/// Dropping it stops the server and removes the folder, also when a test fails.
pub struct ScratchSshd {
    /// The scratch folder, `/tmp/dss-<pid>`.
    pub root: PathBuf,
    /// The loopback port the server listens on.
    pub port: u16,
    /// The account the server logs in (the current user: `sshd` cannot switch to another).
    pub user: String,
    /// The `sshd` process.
    child: Child,
    /// Keeps other tests of this process out while this one runs.
    _turn: MutexGuard<'static, ()>,
}

/// Runs a program and panics with its output when it fails.
///
/// * `program` - the program to run.
/// * `args` - its arguments.
fn run(program: &str, args: &[&str]) {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("run {program}: {e}"));
    assert!(
        out.status.success(),
        "{program} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Makes a key pair without a passphrase.
///
/// * `file` - the private key file; the public one is `file` plus `.pub`.
fn make_key(file: &Path) {
    run(
        KEYGEN,
        &[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            "dogr-shell-test",
            "-f",
            &file.to_string_lossy(),
        ],
    );
}

impl ScratchSshd {
    /// Makes the folder and the keys, starts the server and waits until it accepts a connection.
    ///
    /// * `remote` - the scratch environment every login command runs in.
    ///
    /// # Panics
    /// When `sshd` is not where it is expected, or does not come up.
    pub fn start(remote: &RemoteEnv) -> ScratchSshd {
        let turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            Path::new(SSHD).is_file(),
            "{SSHD} is needed for the SSH live tests"
        );
        let root = PathBuf::from(format!("/tmp/dss-{}", std::process::id()));
        // A folder left by a killed run with the same pid is ours: nothing of it is reused.
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("t")).expect("create the scratch folder");
        let user = std::env::var("USER").expect("USER names the account the scratch sshd logs in");
        let at = |name: &str| root.join(name);

        // The program the other computer "has": `~/.local/bin/rex` of its home, where the library looks.
        let bin = remote.root.join("home/.local/bin");
        std::fs::create_dir_all(&bin).expect("create the scratch bin folder");
        std::fs::write(
            bin.join("rex"),
            format!("#!/bin/sh\nexec '{}' \"$@\"\n", remote.program.display()),
        )
        .unwrap();
        make_executable(&bin.join("rex"));

        // Every login runs the command that was asked for in the scratch environment, nothing else.
        let vars: String = environment(&remote.root)
            .iter()
            .map(|(k, v)| format!(" {k}='{v}'"))
            .collect();
        std::fs::write(
            at("force.sh"),
            format!("#!/bin/sh\nexec /usr/bin/env -i{vars} /bin/sh -c \"$SSH_ORIGINAL_COMMAND\"\n"),
        )
        .unwrap();
        make_executable(&at("force.sh"));

        // Keys: the server's own, the one the client logs in with and one the server does not know.
        make_key(&at("host_key"));
        make_key(&at("other_host_key"));
        make_key(&at("client_key"));
        make_key(&at("stranger_key"));
        std::fs::copy(at("client_key.pub"), at("authorized_keys")).unwrap();

        // A spare port: bind to port 0, read it and let go. A race with another program is possible but rare, and
        // the wait below would then fail loudly.
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("find a spare port")
            .port();
        std::fs::write(
            at("sshd_config"),
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {host}\nPidFile {pid}\nAuthorizedKeysFile {keys}\n\
                 PasswordAuthentication no\nKbdInteractiveAuthentication no\nPubkeyAuthentication yes\nUsePAM no\n\
                 StrictModes no\nAllowStreamLocalForwarding yes\nAllowTcpForwarding yes\n\
                 PermitUserEnvironment no\nForceCommand {force}\nLogLevel ERROR\n",
                host = at("host_key").display(),
                pid = at("sshd.pid").display(),
                keys = at("authorized_keys").display(),
                force = at("force.sh").display(),
            ),
        )
        .unwrap();
        // The client's own configuration: nothing of the owner's `~/.ssh` is read (`-F` replaces both the user's
        // and the system's files), the known hosts are the scratch ones, and no agent is asked.
        std::fs::write(
            at("ssh_config"),
            format!(
                "Host *\n  UserKnownHostsFile {known}\n  GlobalKnownHostsFile /dev/null\n  \
                 StrictHostKeyChecking accept-new\n  CheckHostIP no\n  IdentityAgent none\n  \
                 PasswordAuthentication no\n  ForwardAgent no\n  ForwardX11 no\n",
                known = at("known_hosts").display()
            ),
        )
        .unwrap();

        let log = std::fs::File::create(at("sshd.log")).expect("create the sshd log");
        let child = Command::new(SSHD)
            .args(["-D", "-e", "-f"])
            .arg(at("sshd_config"))
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("start the scratch sshd");
        let sshd = ScratchSshd {
            root,
            port,
            user,
            child,
            _turn: turn,
        };
        sshd.wait_listening();
        sshd
    }

    /// Waits until the port accepts a connection.
    ///
    /// # Panics
    /// When it does not within 10 seconds; the panic message holds the server's own log.
    fn wait_listening(&self) {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if std::net::TcpStream::connect(("127.0.0.1", self.port)).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let log = std::fs::read_to_string(self.root.join("sshd.log")).unwrap_or_default();
        panic!("the scratch sshd did not accept a connection: {log}");
    }

    /// The target of the scratch server.
    pub fn target(&self) -> SshTarget {
        SshTarget::new("127.0.0.1", Some(&self.user), Some(self.port)).expect("a valid target")
    }

    /// The `ssh` settings that reach the scratch server with the key it knows.
    pub fn ssh_options(&self) -> SshOptions {
        self.ssh_options_with_key("client_key")
    }

    /// The `ssh` settings with another key of the scratch folder.
    ///
    /// * `key` - `client_key` (known to the server) or `stranger_key` (not known).
    pub fn ssh_options_with_key(&self, key: &str) -> SshOptions {
        SshOptions {
            config_file: Some(self.root.join("ssh_config")),
            identity_file: Some(self.root.join(key)),
            ..SshOptions::default()
        }
    }

    /// The settings of a tunnel to the scratch server.
    ///
    /// * `remote` - what to forward to.
    /// * `ssh` - the `ssh` settings.
    pub fn tunnel_options(&self, remote: RemoteSocket, ssh: SshOptions) -> TunnelOptions {
        TunnelOptions {
            ssh,
            socket_dir: self.root.join("t"),
            remote,
            local_end: LocalEnd::Auto,
            discover_timeout: Duration::from_secs(30),
            open_timeout: Duration::from_secs(30),
            cancel: None,
        }
    }

    /// Writes a host key that is not the server's into the client's known hosts, so the next login sees a changed key.
    pub fn plant_wrong_host_key(&self) {
        let public = std::fs::read_to_string(self.root.join("other_host_key.pub")).unwrap();
        let mut parts = public.split_whitespace();
        let (kind, key) = (parts.next().unwrap(), parts.next().unwrap());
        std::fs::write(
            self.root.join("known_hosts"),
            format!("[127.0.0.1]:{} {kind} {key}\n", self.port),
        )
        .unwrap();
    }

    /// The names of the tunnel folders that exist in the scratch folder now.
    pub fn tunnel_folders(&self) -> Vec<String> {
        std::fs::read_dir(self.root.join("t"))
            .map(|dir| {
                dir.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Ends every login of the scratch server at once (what a dropped network looks like to the client), and keeps
    /// the server itself. Only the server's own children are signalled.
    pub fn drop_logins(&self) {
        for pid in IsolatedRex::descendants(self.child.id()) {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .stderr(Stdio::null())
                .status();
        }
    }

    /// Stops the scratch server and waits for the processes it started to end.
    ///
    /// Returns the ids of processes that are still there after the stop (empty is the good answer): processes that
    /// were below the server (the logins and their commands) and processes that still name the scratch folder. Only
    /// the child this helper started is signalled; anything else is reported, never killed.
    pub fn shutdown(&mut self) -> Vec<u32> {
        // Looked at before the stop: afterwards the logins' parent is gone and the tree cannot be walked.
        let tree = IsolatedRex::descendants(self.child.id());
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = Command::new("kill")
                .args(["-TERM", &self.child.id().to_string()])
                .stderr(Stdio::null())
                .status();
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end && matches!(self.child.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(100));
            }
            if matches!(self.child.try_wait(), Ok(None)) {
                // It did not stop in time: it is our own child, so the forced stop is safe.
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
        let left = |root: &Path| -> Vec<u32> {
            let mut left: Vec<u32> = IsolatedRex::processes_in(root)
                .into_iter()
                .map(|(p, _)| p)
                .collect();
            left.extend(tree.iter().copied().filter(|pid| IsolatedRex::alive(*pid)));
            left.sort_unstable();
            left.dedup();
            left
        };
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !left(&self.root).is_empty() {
            std::thread::sleep(Duration::from_millis(100));
        }
        left(&self.root)
    }
}

impl Drop for ScratchSshd {
    fn drop(&mut self) {
        self.shutdown();
        // A string prefix on purpose: nothing outside the scratch names is ever removed.
        if self.root.to_string_lossy().starts_with("/tmp/dss-") {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// Makes a file runnable.
///
/// * `path` - the file.
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}
