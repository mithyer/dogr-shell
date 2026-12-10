//! A scratch `sshd` for the benchmark's `transport` scenario and its `--transport ssh` runs (design D48).
//!
//! The server is an ordinary user's `sshd -D` on a spare loopback port, with its own host key, its own `authorized_keys`
//! and its own client configuration, so a run goes through the real `ssh` program and a real server without touching
//! the owner's `~/.ssh` (`known_hosts`, keys, configuration, agent) or any running `sshd`. The rules are those of
//! [`crate::instance`]:
//!
//! * Everything lives in one folder, `/tmp/dgr-<pid>-sshd`; only a folder with that prefix is ever removed.
//! * Every login runs a `ForceCommand` wrapper that throws the inherited environment away, so no login-shell file of the
//!   owner can slow a login down or change what it runs.
//! * Only the process this module started is stopped, and the logins below it. Anything else that appeared is reported,
//!   never signalled (except what provably belongs to the folder, because its command line names it).
//! * It is only ever started for a backend this tool created itself (a scratch herdr-core or Rex server). Nothing here
//!   forwards to a socket of the owner.
//!
//! Unix only.
#![cfg(unix)]

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dogr_shell::rex::{RemoteSocket, SshTunnel, TunnelOptions};
use dogr_shell::ssh::{SshOptions, SshTarget};
use dogr_shell::{Error, ErrorKind};

use crate::instance::{alive, descendants, invalid, processes, terminate, write_private};
use crate::live::SshFlags;

/// The server program. `sshd` itself needs a full path.
const SSHD: &str = "/usr/sbin/sshd";

/// The key generator.
const KEYGEN: &str = "/usr/bin/ssh-keygen";

/// How long the server may take to accept its first connection.
const START: Duration = Duration::from_secs(10);

/// The text of the server's configuration.
///
/// * `port` - the loopback port.
/// * `host_key` - the server's own host key file.
/// * `pid_file` - where the server writes its process id.
/// * `authorized_keys` - the file with the one key that may log in.
/// * `force` - the wrapper script every login runs.
// TEST:sshd[the_server_configuration_closes_every_door_but_the_scratch_key]
fn sshd_config(
    port: u16,
    host_key: &Path,
    pid_file: &Path,
    authorized_keys: &Path,
    force: &Path,
) -> String {
    format!(
        "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nAuthorizedKeysFile {}\n\
         PasswordAuthentication no\nKbdInteractiveAuthentication no\nPubkeyAuthentication yes\nUsePAM no\n\
         StrictModes no\nAllowStreamLocalForwarding yes\nAllowTcpForwarding yes\n\
         PermitUserEnvironment no\nForceCommand {}\nLogLevel ERROR\n",
        host_key.display(),
        pid_file.display(),
        authorized_keys.display(),
        force.display()
    )
}

/// The text of the client's configuration. `ssh -F` with it replaces both the user's and the system's files, so
/// nothing of the owner's `~/.ssh` is read and no agent is asked.
///
/// * `known_hosts` - the scratch file of known hosts (the first login records the server there).
// TEST:sshd[the_client_configuration_reads_nothing_of_the_owner]
fn ssh_config(known_hosts: &Path) -> String {
    format!(
        "Host *\n  UserKnownHostsFile {}\n  GlobalKnownHostsFile /dev/null\n  StrictHostKeyChecking accept-new\n  \
         CheckHostIP no\n  IdentityAgent none\n  PasswordAuthentication no\n  ForwardAgent no\n  ForwardX11 no\n",
        known_hosts.display()
    )
}

/// The wrapper script every login runs: the command that was asked for, in a clean environment.
///
/// * `home` - the `HOME` the command sees (an empty scratch folder).
// TEST:sshd[the_login_wrapper_runs_the_command_in_a_clean_environment]
fn force_script(home: &Path) -> String {
    format!(
        "#!/bin/sh\nexec /usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME='{}' /bin/sh -c \"$SSH_ORIGINAL_COMMAND\"\n",
        home.display()
    )
}

/// Runs a program and turns a failure into an error that carries its output.
///
/// * `program` - the program to run.
/// * `args` - its arguments.
fn run(program: &str, args: &[&str]) -> Result<(), Error> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            Error::new(
                ErrorKind::NotFound,
                format!("cannot run {program}: {}", e.kind()),
            )
        })?;
    if out.status.success() {
        Ok(())
    } else {
        Err(Error::new(
            ErrorKind::Transport,
            format!(
                "{program} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ))
    }
}

/// Makes a key pair without a passphrase.
///
/// * `file` - the private key file; the public one is `file` plus `.pub`.
fn make_key(file: &Path) -> Result<(), Error> {
    run(
        KEYGEN,
        &[
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            "dgr-scratch",
            "-f",
            &file.to_string_lossy(),
        ],
    )
}

/// Makes a file runnable.
///
/// * `path` - the file.
fn make_executable(path: &Path) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
        Error::new(
            ErrorKind::Transport,
            format!("cannot change {}: {}", path.display(), e.kind()),
        )
    })
}

/// Everything a run needs to reach the scratch server, as plain data that can be copied into a scenario: how to log
/// in, where tunnels put their sockets and whose logins are the server's.
///
/// It owns nothing: the server's life belongs to the [`ScratchSshd`] it came from, which must outlive every tunnel
/// opened through it.
// TEST:live_transport[the_scratch_sshd_forwards_a_socket_and_is_cut]
#[derive(Clone, Debug)]
pub struct Forward {
    /// The scratch server, as a login target.
    target: SshTarget,
    /// The scratch client configuration and key.
    flags: SshFlags,
    /// The folder tunnels make their private folders in.
    socket_dir: PathBuf,
    /// The server's own process id; the logins are below it.
    sshd_pid: u32,
}

impl Forward {
    /// The scratch server as a login target.
    pub fn target(&self) -> &SshTarget {
        &self.target
    }

    /// The settings of the system `ssh` that reach the scratch server with the key it knows.
    pub fn flags(&self) -> &SshFlags {
        &self.flags
    }

    /// The settings of a tunnel to a socket of the other side.
    ///
    /// * `remote` - the absolute path of the socket to forward to.
    pub fn tunnel_options(&self, remote: &Path) -> TunnelOptions {
        TunnelOptions {
            ssh: SshOptions {
                config_file: self.flags.config.clone(),
                identity_file: self.flags.identity.clone(),
                ..SshOptions::default()
            },
            socket_dir: self.socket_dir.clone(),
            remote: RemoteSocket::Path(remote.to_string_lossy().into_owned()),
            ..TunnelOptions::default()
        }
    }

    /// Opens one forward of a socket through the scratch server.
    ///
    /// * `remote` - the absolute path of the socket to forward to.
    ///
    /// Returns the tunnel, which ends when the last holder lets go of it, or the error of opening it.
    // TEST:live_transport[the_scratch_sshd_forwards_a_socket_and_is_cut]
    pub fn open_tunnel(&self, remote: &Path) -> Result<Arc<SshTunnel>, Error> {
        Ok(Arc::new(SshTunnel::open(
            &self.target,
            &self.tunnel_options(remote),
        )?))
    }

    /// The ids of every login of the server now: the processes below the server. Looked up on its own, before
    /// [`Forward::cut`], because finding them takes longer than ending them and a timed measurement must not include
    /// the search.
    pub fn logins(&self) -> Vec<u32> {
        descendants(self.sshd_pid)
    }

    /// Ends the logins at once with a kill signal: what a dropped network looks like to the client, as far as the
    /// client can tell (its end of the connection closes). The server itself stays and accepts new logins.
    ///
    /// * `logins` - what [`Forward::logins`] returned; only these are signalled.
    ///
    /// Returns how many processes were signalled.
    // TEST:live_transport[the_scratch_sshd_forwards_a_socket_and_is_cut]
    pub fn cut(&self, logins: &[u32]) -> usize {
        let mut count = 0;
        for pid in logins {
            // SAFETY: `kill` takes plain integers. The ids were children of our own server a moment ago; the one
            // risk is a process that ended and whose id was reused in that moment, which a benchmark accepts.
            if unsafe { libc::kill(*pid as libc::pid_t, libc::SIGKILL) } == 0 {
                count += 1;
            }
        }
        count
    }
}

/// A running scratch `sshd` and the client files that go with it.
///
/// Dropping it stops the server and removes the folder, also when a run fails.
// TEST:live_transport[the_scratch_sshd_forwards_a_socket_and_is_cut]
pub struct ScratchSshd {
    /// The scratch folder, `/tmp/dgr-<pid>-sshd`.
    root: PathBuf,
    /// What a run needs to reach the server.
    forward: Forward,
    /// The `sshd` process.
    child: Child,
    /// Whether the server was stopped already.
    down: bool,
}

impl ScratchSshd {
    /// Makes the folder and the keys, starts the server and waits until it accepts a connection.
    ///
    /// Returns the running server, or an error that says what is missing (`sshd`, `ssh-keygen`) or what failed.
    // TEST:live_transport[the_scratch_sshd_forwards_a_socket_and_is_cut]
    pub fn start() -> Result<ScratchSshd, Error> {
        for program in [SSHD, KEYGEN] {
            if !Path::new(program).is_file() {
                return Err(Error::new(
                    ErrorKind::NotFound,
                    format!("{program} is needed for the ssh transport"),
                ));
            }
        }
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .map_err(|_| {
                invalid("USER names the account the scratch sshd logs in; it is not set")
            })?;
        let root = PathBuf::from(format!("/tmp/dgr-{}-sshd", std::process::id()));
        // A folder left by a killed run with the same pid is ours: nothing of it is reused.
        let _ = std::fs::remove_dir_all(&root);
        let at = |name: &str| root.join(name);
        for dir in ["t", "home"] {
            std::fs::create_dir_all(at(dir)).map_err(|e| {
                Error::new(
                    ErrorKind::Transport,
                    format!("cannot make the scratch folder: {}", e.kind()),
                )
            })?;
        }
        std::fs::write(at("force.sh"), force_script(&at("home"))).map_err(|e| {
            Error::new(
                ErrorKind::Transport,
                format!("cannot write the login wrapper: {}", e.kind()),
            )
        })?;
        make_executable(&at("force.sh"))?;
        // The server's own key, and the one the client logs in with (the only one the server accepts).
        make_key(&at("host_key"))?;
        make_key(&at("client_key"))?;
        std::fs::copy(at("client_key.pub"), at("authorized_keys")).map_err(|e| {
            Error::new(
                ErrorKind::Transport,
                format!("cannot write authorized_keys: {}", e.kind()),
            )
        })?;
        // A spare port: bind to port 0, read it and let go. A race with another program is possible but rare, and
        // the wait below would then fail loudly.
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map_err(|e| {
                Error::new(
                    ErrorKind::Transport,
                    format!("cannot find a spare port: {}", e.kind()),
                )
            })?
            .port();
        write_private(
            &at("sshd_config"),
            &sshd_config(
                port,
                &at("host_key"),
                &at("sshd.pid"),
                &at("authorized_keys"),
                &at("force.sh"),
            ),
        )?;
        write_private(&at("ssh_config"), &ssh_config(&at("known_hosts")))?;
        let log = std::fs::File::create(at("sshd.log")).map_err(|e| {
            Error::new(
                ErrorKind::Transport,
                format!("cannot write the sshd log: {}", e.kind()),
            )
        })?;
        let child = Command::new(SSHD)
            .args(["-D", "-e", "-f"])
            .arg(at("sshd_config"))
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| {
                Error::new(
                    ErrorKind::Transport,
                    format!("cannot write the sshd log: {}", e.kind()),
                )
            })?)
            .stderr(log)
            .spawn()
            .map_err(|e| {
                Error::new(
                    ErrorKind::Transport,
                    format!("cannot start the scratch sshd: {}", e.kind()),
                )
            })?;
        let forward = Forward {
            target: SshTarget::new("127.0.0.1", Some(&user), Some(port))?,
            flags: SshFlags {
                config: Some(at("ssh_config")),
                identity: Some(at("client_key")),
            },
            socket_dir: at("t"),
            sshd_pid: child.id(),
        };
        // From here dropping the value stops the server and removes the folder.
        let sshd = ScratchSshd {
            root,
            forward,
            child,
            down: false,
        };
        sshd.wait_listening(port)?;
        Ok(sshd)
    }

    /// Waits until the port accepts a connection.
    ///
    /// * `port` - the loopback port.
    ///
    /// Returns an error after [`START`]; its message holds the server's own log.
    fn wait_listening(&self, port: u16) -> Result<(), Error> {
        let end = Instant::now() + START;
        while Instant::now() < end {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let log = std::fs::read_to_string(self.root.join("sshd.log")).unwrap_or_default();
        Err(Error::new(
            ErrorKind::Timeout,
            format!(
                "the scratch sshd did not accept a connection: {}",
                log.trim()
            ),
        ))
    }

    /// What a run needs to reach the server. Copies are plain data: they end nothing and must not be used after
    /// [`ScratchSshd::shutdown`].
    pub fn forward(&self) -> Forward {
        self.forward.clone()
    }

    /// Stops the server and waits for the processes it started to end.
    ///
    /// Returns the ids of processes that are still there afterwards (empty is the good answer): processes that were
    /// below the server (the logins and their commands) and processes whose command line names the scratch folder. Only
    /// the child this module started is signalled; a login that does not end by itself is reported, never killed.
    /// A second call signals nothing.
    // TEST:live_transport[the_scratch_sshd_forwards_a_socket_and_is_cut]
    pub fn shutdown(&mut self) -> Vec<u32> {
        // Looked at before the stop: afterwards the logins' parent is gone and the tree cannot be walked.
        let tree = descendants(self.forward.sshd_pid);
        if !self.down {
            self.down = true;
            if matches!(self.child.try_wait(), Ok(None)) {
                terminate(self.child.id());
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
        }
        let root = self.root.to_string_lossy().into_owned();
        let me = std::process::id();
        let left = || -> Vec<u32> {
            let mut left: Vec<u32> = processes()
                .into_iter()
                .filter(|(pid, command)| *pid != me && command.contains(&root))
                .map(|(pid, _)| pid)
                .collect();
            left.extend(tree.iter().copied().filter(|pid| alive(*pid)));
            left.sort_unstable();
            left.dedup();
            left
        };
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !left().is_empty() {
            std::thread::sleep(Duration::from_millis(100));
        }
        left()
    }
}

impl Drop for ScratchSshd {
    fn drop(&mut self) {
        self.shutdown();
        // A string prefix on purpose: nothing outside the scratch names is ever removed.
        if self.root.to_string_lossy().starts_with("/tmp/dgr-") {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The server accepts the one scratch key on the loopback port only, and offers no other way in.
    // TEST:sshd[the_server_configuration_closes_every_door_but_the_scratch_key]
    #[test]
    fn the_server_configuration_closes_every_door_but_the_scratch_key() {
        let text = sshd_config(
            2222,
            Path::new("/s/host"),
            Path::new("/s/pid"),
            Path::new("/s/keys"),
            Path::new("/s/force.sh"),
        );
        for line in [
            "Port 2222",
            "ListenAddress 127.0.0.1",
            "HostKey /s/host",
            "AuthorizedKeysFile /s/keys",
            "PasswordAuthentication no",
            "KbdInteractiveAuthentication no",
            "PubkeyAuthentication yes",
            "UsePAM no",
            "PermitUserEnvironment no",
            "ForceCommand /s/force.sh",
        ] {
            assert!(
                text.lines().any(|l| l == line),
                "missing `{line}` in:\n{text}"
            );
        }
        // Only one ListenAddress, and it is not a wildcard.
        assert_eq!(text.matches("ListenAddress").count(), 1);
    }

    /// The client reads its own known hosts only, never the system's, and asks no agent.
    // TEST:sshd[the_client_configuration_reads_nothing_of_the_owner]
    #[test]
    fn the_client_configuration_reads_nothing_of_the_owner() {
        let text = ssh_config(Path::new("/s/known"));
        assert!(text.contains("UserKnownHostsFile /s/known"));
        assert!(text.contains("GlobalKnownHostsFile /dev/null"));
        assert!(text.contains("IdentityAgent none"));
        assert!(text.contains("PasswordAuthentication no"));
    }

    /// The wrapper drops the inherited environment and runs the command that was asked for.
    // TEST:sshd[the_login_wrapper_runs_the_command_in_a_clean_environment]
    #[test]
    fn the_login_wrapper_runs_the_command_in_a_clean_environment() {
        let text = force_script(Path::new("/s/home"));
        assert!(text.starts_with("#!/bin/sh\n"));
        assert!(text.contains("env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME='/s/home'"));
        assert!(text.contains("-c \"$SSH_ORIGINAL_COMMAND\""));
    }
}
