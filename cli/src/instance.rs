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
//! * An instance can also be *kept* (`dgrs scratch start`): it outlives the command that started it, its facts are in
//!   `scratch.json` inside its folder, and only `dgrs scratch stop` ends it. The rules above hold for it too.
//!
//! Unix only.
#![cfg(unix)]

use std::ffi::OsString;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use dogr_shell::{ActionRequired, Error, ErrorKind};
use serde::{Deserialize, Serialize};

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
pub(crate) fn processes() -> Vec<(u32, String)> {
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
pub(crate) fn descendants(root: u32) -> Vec<u32> {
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
pub(crate) fn alive(pid: u32) -> bool {
    Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .output()
        .is_ok_and(|out| !out.stdout.is_empty())
}

/// Sends `SIGTERM` to a process this module owns or can prove is its own.
///
/// * `pid` - the process id.
pub(crate) fn terminate(pid: u32) {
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
        /// The session name (`HC_SESSION`).
        session: String,
    },
    /// A Rex server.
    Rex {
        /// The server process when this process started it; `None` for a kept instance found again later.
        child: Option<Child>,
        /// The server's process id.
        pid: u32,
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
    /// Whether the instance outlives this value: dropping it then neither stops it nor removes its folder.
    kept: bool,
}

/// How long an instance lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Life {
    /// Until the value is dropped (a benchmark run, a test).
    Run,
    /// Until `dgrs scratch stop`: the folder is named `dgr-s<pid>-<kind>` and never replaces an existing one, and a Rex
    /// server gets a process group of its own so that closing the terminal does not end it.
    Kept,
}

impl Life {
    /// The folder name part before the kind: the process id, with an `s` for a kept instance.
    fn tag(self) -> String {
        match self {
            Life::Run => std::process::id().to_string(),
            Life::Kept => format!("s{}", std::process::id()),
        }
    }
}

impl Scratch {
    /// Makes the scratch folder and its folders, and the plain shell setup in it.
    ///
    /// * `life` - how long the instance lives.
    /// * `kind` - `hc` or `rex`; part of the folder name.
    /// * `dirs` - the folders to make inside it.
    fn folder(life: Life, kind: &str, dirs: &[&str]) -> Result<PathBuf, Error> {
        let root = PathBuf::from(format!("/tmp/dgr-{}-{kind}", life.tag()));
        match life {
            // A folder left by a killed run with the same pid is ours: nothing of it is reused.
            Life::Run => {
                let _ = std::fs::remove_dir_all(&root);
            }
            // A kept instance may still be running in a folder with this name (the process id was used again):
            // never replace it.
            Life::Kept if root.exists() => {
                return Err(Error::new(
                    ErrorKind::Conflict,
                    format!(
                        "{} exists: it may be a scratch instance that still runs; see `dgrs scratch list`",
                        root.display()
                    ),
                ));
            }
            Life::Kept => {}
        }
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
        Self::start_herdr_for(program, Life::Run)
    }

    /// Starts a scratch herdr-core that lives as long as `life` says.
    ///
    /// * `program` - the `hc` program (see [`resolve_program`]).
    /// * `life` - how long it lives.
    ///
    /// Returns the instance once its socket exists, or an error.
    // TEST:live_scratch[a_kept_core_outlives_its_starter_and_is_stopped_by_name]
    pub fn start_herdr_for(program: &Path, life: Life) -> Result<Scratch, Error> {
        let root = Self::folder(
            life,
            "hc",
            &["home", "zdot", "state", "config", "data", "cache"],
        )?;
        // An empty history and a plain prompt: nothing of the real shell setup is read or written.
        std::fs::write(root.join("zdot/.zshrc"), "PROMPT='%% '\nSAVEHIST=0\n").map_err(|e| {
            Error::new(
                ErrorKind::Transport,
                format!("cannot write the shell setup: {}", e.kind()),
            )
        })?;
        let session = format!("d{}", std::process::id());
        let env = core_env(&root, &session, program);
        let socket = core_socket(&root, &session);
        let mut scratch = Scratch {
            root,
            source: Source::Socket(socket.clone()),
            runner: Runner::Core {
                program: program.to_path_buf(),
                env,
                session,
            },
            before: core_processes().into_iter().map(|(pid, _)| pid).collect(),
            tree: Vec::new(),
            down: false,
            kept: false,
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
        Self::start_rex_for(program, Life::Run)
    }

    /// Starts a scratch Rex server that lives as long as `life` says.
    ///
    /// * `program` - the `rex` program (see [`resolve_program`]).
    /// * `life` - how long it lives.
    ///
    /// Returns the instance once its socket accepts a connection, or an error.
    // TEST:live_scratch[a_kept_rex_outlives_its_starter_and_is_stopped_by_name]
    pub fn start_rex_for(program: &Path, life: Life) -> Result<Scratch, Error> {
        let root = Self::folder(
            life,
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
        let mut command = Command::new(program);
        command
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
            .stderr(log);
        if life == Life::Kept {
            // Its own process group: a Ctrl+C or a closed terminal of the starter must not end a kept server.
            std::os::unix::process::CommandExt::process_group(&mut command, 0);
        }
        let child = command.spawn().map_err(|e| {
            Error::new(
                ErrorKind::Transport,
                format!("cannot start the scratch Rex server: {}", e.kind()),
            )
        })?;
        let pid = child.id();
        let mut scratch = Scratch {
            root,
            source: Source::Rex(RexAddress::Unix(socket.clone())),
            runner: Runner::Rex {
                child: Some(child),
                pid,
            },
            before,
            tree: Vec::new(),
            down: false,
            kept: false,
        };
        wait_for_socket(&socket).inspect_err(|_| {
            scratch.shutdown();
        })?;
        Ok(scratch)
    }

    /// The backend processes that were on the machine before this instance started, so that a reading of memory can
    /// tell the instance's own processes from other people's.
    // TEST:live_bench[scale_runs_on_both_backends]
    pub fn baseline(&self) -> Vec<u32> {
        self.before.clone()
    }

    /// Where the backend is reached: a herdr-core socket or a Rex source on a path inside the scratch folder.
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// Makes the instance outlive this value: writes its facts to `scratch.json` in its folder, so that a later
    /// process can list it, use it and stop it. Dropping the value then neither stops the backend nor removes the
    /// folder.
    ///
    /// Returns the facts, or an error when the file cannot be written (the instance is then still removed on drop).
    // TEST:live_scratch[a_kept_core_outlives_its_starter_and_is_stopped_by_name, a_kept_rex_outlives_its_starter_and_is_stopped_by_name]
    pub fn keep(&mut self) -> Result<Kept, Error> {
        let name = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (kind, program, session, pid, server_pids) = match &self.runner {
            Runner::Core {
                program, session, ..
            } => (
                "herdr",
                program.clone(),
                Some(session.clone()),
                None,
                // The core daemonises itself: what appeared since the start is the instance's.
                core_processes()
                    .into_iter()
                    .map(|(pid, _)| pid)
                    .filter(|pid| !self.before.contains(pid))
                    .collect(),
            ),
            Runner::Rex { pid, .. } => ("rex", PathBuf::new(), None, Some(*pid), Vec::new()),
        };
        let socket = match &self.source {
            Source::Socket(path) | Source::Rex(RexAddress::Unix(path)) => path.clone(),
            _ => {
                return Err(invalid("only a socket instance can be kept"));
            }
        };
        let kept = Kept {
            schema: KEPT_SCHEMA.to_owned(),
            id: name.strip_prefix("dgr-").unwrap_or(&name).to_owned(),
            kind: kind.to_owned(),
            root: self.root.clone(),
            program,
            session,
            pid,
            server_pids,
            socket,
            created: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        };
        let text = serde_json::to_string_pretty(&kept)
            .map_err(|e| Error::new(ErrorKind::Transport, e.to_string()))?;
        write_private(&self.root.join(KEPT_FILE), &text)?;
        self.kept = true;
        Ok(kept)
    }

    /// Takes hold of a kept instance again, in a process that did not start it.
    ///
    /// * `kept` - the facts read from its folder.
    ///
    /// Returns a value that can be shut down. It is marked kept, so dropping it ends nothing: only
    /// [`Kept::stop`] does.
    fn adopt(kept: &Kept) -> Scratch {
        let (runner, source, before) = if kept.kind == "herdr" {
            let session = kept.session.clone().unwrap_or_default();
            let before = core_processes()
                .into_iter()
                .map(|(pid, _)| pid)
                .filter(|pid| !kept.server_pids.contains(pid))
                .collect();
            (
                Runner::Core {
                    program: kept.program.clone(),
                    env: core_env(&kept.root, &session, &kept.program),
                    session,
                },
                Source::Socket(kept.socket.clone()),
                before,
            )
        } else {
            let before = server_processes()
                .into_iter()
                .map(|(pid, _)| pid)
                .filter(|pid| Some(*pid) != kept.pid)
                .collect();
            (
                Runner::Rex {
                    child: None,
                    pid: kept.pid.unwrap_or(0),
                },
                Source::Rex(RexAddress::Unix(kept.socket.clone())),
                before,
            )
        };
        Scratch {
            root: kept.root.clone(),
            source,
            runner,
            before,
            tree: Vec::new(),
            down: false,
            kept: true,
        }
    }

    /// Runs `hc <args>` in the scratch environment.
    ///
    /// * `args` - the arguments after `hc`.
    ///
    /// Returns whether it ran and exited successfully (false for a Rex instance, which has no `hc`).
    fn hc(&self, args: &[&str]) -> bool {
        let Runner::Core { program, env, .. } = &self.runner else {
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
                Runner::Rex { child, pid } => {
                    // Looked at before the stop: afterwards the terminals' parent is gone and the tree cannot be walked.
                    self.tree = descendants(*pid);
                    // A child of this process is known by its handle. A kept instance found again later is known by its
                    // id only, so the id must still belong to a process whose command line names the folder: a number
                    // that was used again by something else is never signalled.
                    let running = |child: &mut Option<Child>| match child {
                        Some(child) => matches!(child.try_wait(), Ok(None)),
                        None => alive(*pid) && names(*pid, &root),
                    };
                    if running(child) {
                        terminate(*pid);
                        let end = Instant::now() + Duration::from_secs(10);
                        while Instant::now() < end && running(child) {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        if running(child) {
                            // It did not stop in time. It is our own child, or a process that was just shown to belong
                            // to this folder, so the forced stop is safe.
                            match child {
                                Some(child) => {
                                    let _ = child.kill();
                                    let _ = child.wait();
                                }
                                None => {
                                    let _ = Command::new("kill")
                                        .args(["-KILL", &pid.to_string()])
                                        .stderr(Stdio::null())
                                        .status();
                                }
                            }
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
        // A kept instance goes on running: only `Kept::stop` ends it.
        if self.kept {
            return;
        }
        self.shutdown();
        // A string prefix on purpose: nothing outside the scratch names is ever removed.
        if self.root.to_string_lossy().starts_with("/tmp/dgr-") {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// The error of a request the person must change.
///
/// * `message` - what is wrong and what to do about it.
pub(crate) fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, message).with_action(ActionRequired::InvalidInput)
}

/// The schema name of the facts file of a kept instance.
pub const KEPT_SCHEMA: &str = "dgr.scratch/1";

/// The name of the facts file inside a kept instance's folder.
const KEPT_FILE: &str = "scratch.json";

/// What is known of a kept scratch instance: the content of its `scratch.json`.
///
/// The file is written by [`Scratch::keep`] and read by every later `dgrs scratch` command. It holds paths and process
/// ids, never a secret.
// TEST:live_scratch[a_kept_core_outlives_its_starter_and_is_stopped_by_name, a_kept_rex_outlives_its_starter_and_is_stopped_by_name]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Kept {
    /// [`KEPT_SCHEMA`].
    pub schema: String,
    /// The name every command accepts: the folder name without `dgr-`, for example `s123-hc`.
    pub id: String,
    /// `herdr` or `rex`.
    pub kind: String,
    /// The scratch folder, `/tmp/dgr-s<pid>-<kind>`.
    pub root: PathBuf,
    /// The `hc` program of a herdr-core instance (it stops the instance again); empty for Rex.
    pub program: PathBuf,
    /// The session name of a herdr-core instance.
    pub session: Option<String>,
    /// The process id of a Rex server.
    pub pid: Option<u32>,
    /// The herdr-core processes that appeared when the instance started (they are told apart from the owner's own).
    pub server_pids: Vec<u32>,
    /// Where the backend listens.
    pub socket: PathBuf,
    /// When it was started: seconds since the Unix epoch.
    pub created: u64,
}

impl Kept {
    /// The source that reaches the instance.
    pub fn source(&self) -> Source {
        if self.kind == "herdr" {
            Source::Socket(self.socket.clone())
        } else {
            Source::Rex(RexAddress::Unix(self.socket.clone()))
        }
    }

    /// Whether the instance answers on its socket right now.
    pub fn running(&self) -> bool {
        UnixStream::connect(&self.socket).is_ok()
    }

    /// Lists the kept instances: the folders `/tmp/dgr-s<pid>-<kind>` with a readable `scratch.json` that agrees with
    /// its own folder name. A folder with anything else in it is not listed and is never touched.
    ///
    /// Returns the instances, the oldest first.
    // TEST:live_scratch[a_kept_core_outlives_its_starter_and_is_stopped_by_name]
    pub fn list() -> Vec<Kept> {
        Kept::list_in(Path::new("/tmp"))
    }

    /// Lists the kept instances in one folder (the rules of [`Kept::list`]; a test passes `/tmp` too, because the
    /// folder name rule only accepts `/tmp/dgr-s...`).
    ///
    /// * `parent` - the folder that holds the instances' folders.
    // TEST:instance[a_forged_facts_file_is_not_trusted]
    fn list_in(parent: &Path) -> Vec<Kept> {
        let Ok(entries) = std::fs::read_dir(parent) else {
            return Vec::new();
        };
        let mut found: Vec<Kept> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("dgr-s"))
            .filter_map(|entry| {
                let text = std::fs::read_to_string(entry.path().join(KEPT_FILE)).ok()?;
                let kept: Kept = serde_json::from_str(&text).ok()?;
                // The file must describe the folder it is in: a copied or forged file is not trusted.
                let own = kept.schema == KEPT_SCHEMA
                    && kept.root == entry.path()
                    && format!("dgr-{}", kept.id) == entry.file_name().to_string_lossy()
                    && kept.root.to_string_lossy().starts_with("/tmp/dgr-s")
                    && (kept.kind == "herdr" || kept.kind == "rex");
                own.then_some(kept)
            })
            .collect();
        found.sort_by_key(|kept| (kept.created, kept.id.clone()));
        found
    }

    /// Finds one kept instance.
    ///
    /// * `id` - the name to look for; `None` takes the only one there is.
    ///
    /// Returns the instance, or an error that lists what exists when the name is unknown or there is more than one.
    // TEST:live_scratch[a_kept_core_outlives_its_starter_and_is_stopped_by_name]
    pub fn find(id: Option<&str>) -> Result<Kept, Error> {
        let all = Kept::list();
        let names: Vec<&str> = all.iter().map(|k| k.id.as_str()).collect();
        match id {
            Some(id) => all
                .iter()
                .find(|kept| kept.id == id)
                .cloned()
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::NotFound,
                        format!(
                            "no kept scratch instance {id:?} (there are: {})",
                            names.join(", ")
                        ),
                    )
                }),
            None => match all.as_slice() {
                [only] => Ok(only.clone()),
                [] => Err(Error::new(
                    ErrorKind::NotFound,
                    "no kept scratch instance: start one with `dgrs scratch start`",
                )),
                _ => Err(invalid(format!(
                    "more than one kept scratch instance, name one of: {}",
                    names.join(", ")
                ))),
            },
        }
    }

    /// Stops the instance and removes its folder.
    ///
    /// Only the backend processes of this instance are signalled (see [`Scratch::shutdown`]). When something that
    /// belongs to it is still running afterwards, the folder and its facts are kept so that the next `stop` can try
    /// again.
    ///
    /// Returns the ids of the processes that are still there (empty is the good answer).
    // TEST:live_scratch[a_kept_core_outlives_its_starter_and_is_stopped_by_name, a_kept_rex_outlives_its_starter_and_is_stopped_by_name]
    pub fn stop(&self) -> Result<Vec<u32>, Error> {
        // Only ever a folder of this naming scheme: the list above already checked it, and a value made by hand is
        // checked again here.
        let name = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !self.root.to_string_lossy().starts_with("/tmp/dgr-s")
            || self.root != Path::new("/tmp").join(&name)
        {
            return Err(invalid("not a kept scratch folder"));
        }
        let mut scratch = Scratch::adopt(self);
        let left = scratch.shutdown();
        if left.is_empty() {
            let _ = std::fs::remove_dir_all(&self.root);
        }
        Ok(left)
    }
}

/// Writes a file only its owner can read.
///
/// * `path` - the file.
/// * `text` - what to write.
pub(crate) fn write_private(path: &Path, text: &str) -> Result<(), Error> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|e| {
            Error::new(
                ErrorKind::Transport,
                format!("cannot write {}: {}", path.display(), e.kind()),
            )
        })
}

/// The complete environment of every `hc` process of a scratch herdr-core.
///
/// * `root` - the scratch folder.
/// * `session` - the session name.
/// * `program` - the `hc` program; its folder is the only one on `PATH` besides the system's.
fn core_env(root: &Path, session: &str, program: &Path) -> Vec<(OsString, OsString)> {
    let path = |d: &str| OsString::from(root.join(d));
    let hc_dir = program.parent().map(Path::to_path_buf).unwrap_or_default();
    vec![
        ("HC_SESSION".into(), OsString::from(session)),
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
    ]
}

/// Where a scratch herdr-core listens.
///
/// * `root` - the scratch folder.
/// * `session` - the session name.
fn core_socket(root: &Path, session: &str) -> PathBuf {
    root.join(format!("state/herdr-core/{session}/{session}.sock"))
}

/// Whether the command line of a process names a folder.
///
/// * `pid` - the process id.
/// * `root` - the folder.
fn names(pid: u32, root: &str) -> bool {
    processes()
        .into_iter()
        .any(|(id, command)| id == pid && command.contains(root))
}

/// The herdr-core and `hc` processes on the machine, with their command lines.
fn core_processes() -> Vec<(u32, String)> {
    processes()
        .into_iter()
        .filter(|(_, line)| crate::memory::is_core_command(line))
        .collect()
}

/// The Rex server processes on the machine, with their command lines.
fn server_processes() -> Vec<(u32, String)> {
    processes()
        .into_iter()
        .filter(|(_, line)| crate::memory::is_rex_command(line))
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

    /// A facts file counts only when it describes the folder it is in; `stop` refuses a folder outside the naming
    /// scheme before it touches anything.
    // TEST:instance[a_forged_facts_file_is_not_trusted]
    #[test]
    fn a_forged_facts_file_is_not_trusted() {
        let pid = std::process::id();
        let tag = format!("s0-unit{pid}");
        let make = |folder: &str, edit: &dyn Fn(&mut Kept)| {
            let root = PathBuf::from(format!("/tmp/dgr-{folder}"));
            std::fs::create_dir_all(&root).unwrap();
            let mut kept = Kept {
                schema: KEPT_SCHEMA.to_owned(),
                id: tag.clone(),
                kind: "rex".to_owned(),
                root: PathBuf::from(format!("/tmp/dgr-{tag}")),
                program: PathBuf::new(),
                session: None,
                pid: Some(1),
                server_pids: Vec::new(),
                socket: root.join("none.sock"),
                created: 1,
            };
            edit(&mut kept);
            std::fs::write(root.join(KEPT_FILE), serde_json::to_string(&kept).unwrap()).unwrap();
            root
        };
        let good = make(&tag, &|_| {});
        // A file copied into another folder, one with another schema, one with a kind that is neither, and one that
        // points its root outside the scheme.
        let copied = make(&format!("s0-copy{pid}"), &|_| {});
        let schema = make(&format!("s0-schema{pid}"), &|k| {
            k.id = format!("s0-schema{pid}");
            k.root = PathBuf::from(format!("/tmp/dgr-s0-schema{pid}"));
            k.schema = "other/1".to_owned();
        });
        let kind = make(&format!("s0-kind{pid}"), &|k| {
            k.id = format!("s0-kind{pid}");
            k.root = PathBuf::from(format!("/tmp/dgr-s0-kind{pid}"));
            k.kind = "tmux".to_owned();
        });
        let junk = PathBuf::from(format!("/tmp/dgr-s0-junk{pid}"));
        std::fs::create_dir_all(&junk).unwrap();
        std::fs::write(junk.join(KEPT_FILE), "not json").unwrap();

        let ids: Vec<String> = Kept::list()
            .into_iter()
            .filter(|k| k.id.contains(&format!("{pid}")))
            .map(|k| k.id)
            .collect();
        for folder in [&good, &copied, &schema, &kind, &junk] {
            std::fs::remove_dir_all(folder).unwrap();
        }
        assert_eq!(ids, vec![tag.clone()], "only the honest file is listed");

        // `stop` refuses a folder that is not one of ours, with nothing touched.
        let mut outside = Kept {
            schema: KEPT_SCHEMA.to_owned(),
            id: "x".to_owned(),
            kind: "rex".to_owned(),
            root: PathBuf::from("/tmp/other"),
            program: PathBuf::new(),
            session: None,
            pid: Some(1),
            server_pids: Vec::new(),
            socket: PathBuf::from("/tmp/other/s.sock"),
            created: 1,
        };
        assert!(outside.stop().is_err());
        outside.root = PathBuf::from("/tmp/dgr-s1/../x");
        assert!(outside.stop().is_err());
    }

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
