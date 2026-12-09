//! Isolated backend instances (design sections 12 and 13, open question Q15).
//!
//! A benchmark must never run on the owner's own herdr-core or Rex server: it would attach to, resize and fill real
//! terminals, and its numbers would depend on whatever else the owner is doing. So `bench run` starts a backend of its
//! own, and this module does it with the same rules the live tests of the library follow:
//!
//! * Everything lives in one scratch folder under `/tmp` (`HOME`, `ZDOTDIR`, every `XDG_*` folder, the socket, the
//!   state). A Unix socket path is limited to 104 bytes on macOS, so the folder name stays short.
//! * The environment of every process is built from a clean map. An inherited `HC_SESSION`, `HC_SOCKET`, `REX_*` or
//!   `XDG_*` variable can never send a run to a real backend.
//! * There is no default program. The program is named by a flag or an environment variable, because a default found on
//!   `PATH` could belong to a real installation.
//! * Only the processes this module started are stopped. Anything else that appeared is reported, never signalled
//!   (except what provably belongs to the scratch folder, because its command line names it).
//! * Dropping an instance stops it and removes the folder, also when the run failed. Only a folder under `/tmp/dgr-`
//!   is ever removed.
//!
//! Unix only.
#![cfg(unix)]

use std::ffi::OsString;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use dogr_shell::{Error, ErrorKind};

use crate::source::{RexAddress, Source};

/// The environment variable that names the `hc` program for herdr-core instances.
pub const HC_VARIABLE: &str = "DOGR_SHELL_HC";

/// The environment variable that names the `rex` program (the one inside `Rex Server.rex`) for Rex instances.
pub const REX_VARIABLE: &str = "DOGR_SHELL_REX";

/// How long an instance may take to start listening.
const START: Duration = Duration::from_secs(20);

/// Finds the program of a backend.
///
/// * `flag` - the path given on the command line, if any.
/// * `variable` - the environment variable to use when there is no flag.
/// * `what` - the program's name for the error message.
///
/// Returns the absolute path of an existing file, or an error that says how to name one. There is no default.
// TEST:instance[a_program_must_be_named_and_absolute]
pub fn resolve_program(flag: Option<&Path>, variable: &str, what: &str) -> Result<PathBuf, Error> {
    let program = flag
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os(variable).map(PathBuf::from))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::NotFound,
                format!("no `{what}` program: name it with the flag or set {variable} (there is no default)"),
            )
        })?;
    if program.is_absolute() && program.is_file() {
        Ok(program)
    } else {
        Err(Error::new(
            ErrorKind::NotFound,
            format!("the `{what}` program must be the absolute path of a file"),
        ))
    }
}

/// The process ids and command lines of every process on the machine.
fn processes() -> Vec<(u32, String)> {
    let Ok(out) = Command::new("ps").args(["-axo", "pid=,command="]).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let (pid, command) = line.split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, command.trim().to_owned()))
        })
        .collect()
}

/// The ids of every process below `root` in the process tree (children, their children and so on).
///
/// * `root` - the process whose descendants are wanted.
fn descendants(root: u32) -> Vec<u32> {
    let Ok(out) = Command::new("ps").args(["-axo", "pid=,ppid="]).output() else {
        return Vec::new();
    };
    let pairs: Vec<(u32, u32)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
        })
        .collect();
    let mut found = vec![root];
    let mut next = 0;
    while next < found.len() {
        let parent = found[next];
        next += 1;
        for (pid, ppid) in &pairs {
            if *ppid == parent && !found.contains(pid) {
                found.push(*pid);
            }
        }
    }
    found.remove(0);
    found
}

/// Whether a process with this id exists. `ps` answers for another user's process too, where `kill -0` would fail with
/// a permission error.
///
/// * `pid` - the process id.
fn alive(pid: u32) -> bool {
    Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .output()
        .is_ok_and(|out| !out.stdout.is_empty())
}

/// Sends `SIGTERM` to a process this module owns or can prove is its own.
///
/// * `pid` - the process id.
fn terminate(pid: u32) {
    let _ = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stderr(Stdio::null())
        .status();
}

/// Which backend an instance runs.
enum Runner {
    /// A herdr-core: started and stopped through `hc` itself.
    Core {
        /// The `hc` program.
        program: PathBuf,
        /// The complete environment of every `hc` process of this instance.
        env: Vec<(OsString, OsString)>,
    },
    /// A Rex server: a child process of this one.
    Rex {
        /// The server process.
        child: Child,
    },
}

/// A scratch backend: its folder, its environment and its processes.
///
/// Dropping it stops the backend and removes the folder, also when a run fails.
// TEST:live_cli[a_scratch_core_is_shown_and_watched, a_scratch_rex_is_shown_and_watched]
pub struct Scratch {
    /// The scratch folder, `/tmp/dgr-<pid>-<kind>`.
    root: PathBuf,
    /// Where the backend is reached.
    source: Source,
    /// What runs it.
    runner: Runner,
    /// The ids of the processes that looked like this kind of backend before it started (the owner's own, among
    /// others): they are never counted as left behind.
    before: Vec<u32>,
    /// The processes below a Rex server, looked at before the stop (afterwards their parent is gone).
    tree: Vec<u32>,
    /// Whether [`Scratch::shutdown`] has run.
    down: bool,
}

impl Scratch {
    /// Makes the scratch folder and its folders, and the plain shell setup in it.
    ///
    /// * `kind` - `hc` or `rex`; part of the folder name.
    /// * `dirs` - the folders to make inside it.
    fn folder(kind: &str, dirs: &[&str]) -> Result<PathBuf, Error> {
        let root = PathBuf::from(format!("/tmp/dgr-{}-{kind}", std::process::id()));
        // A folder left by a killed run with the same pid is ours: nothing of it is reused.
        let _ = std::fs::remove_dir_all(&root);
        let make = |path: &Path| {
            std::fs::create_dir_all(path).map_err(|e| {
                Error::new(
                    ErrorKind::Transport,
                    format!("cannot make the scratch folder: {}", e.kind()),
                )
            })
        };
        for dir in dirs {
            make(&root.join(dir))?;
        }
        Ok(root)
    }

    /// Starts a scratch herdr-core.
    ///
    /// * `program` - the `hc` program (see [`resolve_program`]).
    ///
    /// Returns the instance once its socket exists, or an error.
    // TEST:live_cli[a_scratch_core_is_shown_and_watched]
    pub fn start_herdr(program: &Path) -> Result<Scratch, Error> {
        let root = Self::folder("hc", &["home", "zdot", "state", "config", "data", "cache"])?;
        // An empty history and a plain prompt: nothing of the real shell setup is read or written.
        std::fs::write(root.join("zdot/.zshrc"), "PROMPT='%% '\nSAVEHIST=0\n").map_err(|e| {
            Error::new(
                ErrorKind::Transport,
                format!("cannot write the shell setup: {}", e.kind()),
            )
        })?;
        let session = format!("d{}", std::process::id());
        let path = |d: &str| OsString::from(root.join(d));
        let hc_dir = program.parent().map(Path::to_path_buf).unwrap_or_default();
        let env: Vec<(OsString, OsString)> = vec![
            ("HC_SESSION".into(), OsString::from(&session)),
            ("XDG_STATE_HOME".into(), path("state")),
            ("XDG_CONFIG_HOME".into(), path("config")),
            ("XDG_DATA_HOME".into(), path("data")),
            ("XDG_CACHE_HOME".into(), path("cache")),
            ("HOME".into(), path("home")),
            ("ZDOTDIR".into(), path("zdot")),
            (
                "PATH".into(),
                OsString::from(format!(
                    "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                    hc_dir.display()
                )),
            ),
            ("LANG".into(), OsString::from("en_US.UTF-8")),
        ];
        let socket = root.join(format!("state/herdr-core/{session}/{session}.sock"));
        let mut scratch = Scratch {
            root,
            source: Source::Socket(socket.clone()),
            runner: Runner::Core {
                program: program.to_path_buf(),
                env,
            },
            before: core_processes().into_iter().map(|(pid, _)| pid).collect(),
            tree: Vec::new(),
            down: false,
        };
        if !scratch.hc(&["server", "start"]) {
            scratch.shutdown();
            return Err(Error::new(
                ErrorKind::Transport,
                "the scratch core did not start",
            ));
        }
        wait_for_socket(&socket).inspect_err(|_| {
            scratch.shutdown();
        })?;
        Ok(scratch)
    }

    /// Starts a scratch Rex server.
    ///
    /// * `program` - the `rex` program (see [`resolve_program`]).
    ///
    /// Returns the instance once its socket accepts a connection, or an error.
    // TEST:live_cli[a_scratch_rex_is_shown_and_watched]
    pub fn start_rex(program: &Path) -> Result<Scratch, Error> {
        let root = Self::folder(
            "rex",
            &["home", "run", "state", "tmp", "config", "cache", "data"],
        )?;
        std::fs::write(root.join("home/.zshrc"), "PROMPT='%% '\nSAVEHIST=0\n")
            .and_then(|()| std::fs::write(root.join("rex.conf"), ""))
            .map_err(|e| {
                Error::new(
                    ErrorKind::Transport,
                    format!("cannot write the scratch files: {}", e.kind()),
                )
            })?;
        let socket = root.join("run/server.sock");
        let path = |d: &str| root.join(d).to_string_lossy().into_owned();
        // Nothing of the real environment: an inherited `REX_*` or `XDG_*` variable can never reach the server.
        let env = [
            ("HOME", path("home")),
            ("ZDOTDIR", path("home")),
            ("XDG_CONFIG_HOME", path("config")),
            ("XDG_STATE_HOME", path("state")),
            ("XDG_CACHE_HOME", path("cache")),
            ("XDG_DATA_HOME", path("data")),
            ("XDG_RUNTIME_DIR", path("run")),
            ("REX_RUNTIME_DIR", path("run")),
            ("TMPDIR", path("tmp")),
            ("REX_AUTOSTART", "0".to_owned()),
            ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin".to_owned()),
            ("LANG", "en_US.UTF-8".to_owned()),
        ];
        let before = server_processes().into_iter().map(|(pid, _)| pid).collect();
        let log = std::fs::File::create(root.join("server.log")).map_err(|e| {
            Error::new(
                ErrorKind::Transport,
                format!("cannot make the server log: {}", e.kind()),
            )
        })?;
        let child = Command::new(program)
            .args(["server", "run", "--listen"])
            .arg(format!("unix://{}", socket.display()))
            .arg("--state-dir")
            .arg(path("state"))
            .arg("--config")
            .arg(path("rex.conf"))
            .arg("--no-fs")
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(
                log.try_clone()
                    .map_err(|e| Error::new(ErrorKind::Transport, e.kind().to_string()))?,
            )
            .stderr(log)
            .spawn()
            .map_err(|e| {
                Error::new(
                    ErrorKind::Transport,
                    format!("cannot start the scratch Rex server: {}", e.kind()),
                )
            })?;
        let mut scratch = Scratch {
            root,
            source: Source::Rex(RexAddress::Unix(socket.clone())),
            runner: Runner::Rex { child },
            before,
            tree: Vec::new(),
            down: false,
        };
        wait_for_socket(&socket).inspect_err(|_| {
            scratch.shutdown();
        })?;
        Ok(scratch)
    }

    /// Where the backend is reached: a `--socket` or `--rex` source on a path inside the scratch folder.
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// Runs `hc <args>` in the scratch environment.
    ///
    /// * `args` - the arguments after `hc`.
    ///
    /// Returns whether it ran and exited successfully (false for a Rex instance, which has no `hc`).
    fn hc(&self, args: &[&str]) -> bool {
        let Runner::Core { program, env } = &self.runner else {
            return false;
        };
        Command::new(program)
            .args(args)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Stops the backend and waits for the processes it started to end.
    ///
    /// Returns the ids of processes that are still there afterwards (empty is the good answer): backend processes that
    /// did not exist before the instance started, processes that were below the Rex server (its terminals), and
    /// processes that still name the scratch folder. Only what this module started is signalled, plus a process whose
    /// command line names the scratch folder; anything else is reported, never killed. A second call signals nothing.
    // TEST:live_cli[a_scratch_core_is_shown_and_watched, a_scratch_rex_is_shown_and_watched]
    pub fn shutdown(&mut self) -> Vec<u32> {
        let root = self.root.to_string_lossy().into_owned();
        let is_core = matches!(self.runner, Runner::Core { .. });
        if !self.down {
            self.down = true;
            match &mut self.runner {
                Runner::Core { .. } => {
                    self.hc(&["server", "stop"]);
                }
                Runner::Rex { child } => {
                    // Looked at before the stop: afterwards the terminals' parent is gone and the tree cannot be walked.
                    self.tree = descendants(child.id());
                    if matches!(child.try_wait(), Ok(None)) {
                        terminate(child.id());
                        let end = Instant::now() + Duration::from_secs(10);
                        while Instant::now() < end && matches!(child.try_wait(), Ok(None)) {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        if matches!(child.try_wait(), Ok(None)) {
                            // It did not stop in time: it is our own child, so the forced stop is safe.
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                    }
                }
            }
        }
        let me = std::process::id();
        let left = |before: &[u32], tree: &[u32]| -> Vec<(u32, String)> {
            let candidates = if is_core {
                core_processes()
            } else {
                server_processes()
            };
            let mut left: Vec<(u32, String)> = candidates
                .into_iter()
                .filter(|(pid, _)| !before.contains(pid) && *pid != me)
                .collect();
            left.extend(
                processes()
                    .into_iter()
                    .filter(|(pid, command)| *pid != me && command.contains(&root)),
            );
            left.extend(
                tree.iter()
                    .copied()
                    .filter(|pid| alive(*pid))
                    .map(|pid| (pid, String::new())),
            );
            left.sort_unstable();
            left.dedup_by_key(|(pid, _)| *pid);
            left
        };
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !left(&self.before, &self.tree).is_empty() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let remaining = left(&self.before, &self.tree);
        // What names our own folder is provably ours: ask it to end, so a failed run leaves nothing behind.
        for (pid, command) in &remaining {
            if command.contains(&root) {
                terminate(*pid);
            }
        }
        remaining.into_iter().map(|(pid, _)| pid).collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        self.shutdown();
        // A string prefix on purpose: nothing outside the scratch names is ever removed.
        if self.root.to_string_lossy().starts_with("/tmp/dgr-") {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// The herdr-core and `hc` processes on the machine, with their command lines.
fn core_processes() -> Vec<(u32, String)> {
    processes()
        .into_iter()
        .filter(|(_, line)| {
            line.contains("herdr-core") || line.contains("/hc ") || line.contains("hc connect")
        })
        .collect()
}

/// The Rex server processes on the machine, with their command lines.
fn server_processes() -> Vec<(u32, String)> {
    processes()
        .into_iter()
        .filter(|(_, line)| line.contains("rex server run") || line.contains("Rex Server.rex"))
        .collect()
}

/// Waits until a socket accepts a connection.
///
/// * `socket` - the socket path.
///
/// Returns an error after [`START`].
fn wait_for_socket(socket: &Path) -> Result<(), Error> {
    let end = Instant::now() + START;
    while Instant::now() < end {
        if UnixStream::connect(socket).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(Error::new(
        ErrorKind::Timeout,
        "the scratch backend did not start listening in time",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program must be named, absolute and a file; the error says how to name one.
    // TEST:instance[a_program_must_be_named_and_absolute]
    #[test]
    fn a_program_must_be_named_and_absolute() {
        let missing = resolve_program(None, "DGR_NO_SUCH_VARIABLE_FOR_TESTS", "hc").unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("DGR_NO_SUCH_VARIABLE_FOR_TESTS")
        );
        assert!(resolve_program(Some(Path::new("hc")), "X", "hc").is_err());
        assert!(resolve_program(Some(Path::new("/nonexistent/hc")), "X", "hc").is_err());
        assert!(resolve_program(Some(Path::new("/bin/sh")), "X", "hc").is_ok());
    }
}
