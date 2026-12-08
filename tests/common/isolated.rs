//! An isolated herdr-core session for the live tests (design section 13).
//!
//! The library must not depend on the desktop, so this is a small helper of its own. Everything a test starts lives in
//! one scratch folder under `/tmp`; the environment of every process is built from a clean map, so an inherited
//! `HC_SOCKET` or `HC_SESSION` (a developer's shell may well have `HC_SESSION=default`) can never send a test to a
//! real core. Only what this helper started is ever stopped.
#![cfg(unix)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dogr_shell::herdr::{Connection, OpenOptions};
use dogr_shell::transport::{ChildTransport, CommandSpec, Spawner};
use dogr_shell::{ConnectionId, Limits};

/// The environment variable that names the `hc` program the live tests run. There is no default on purpose: a
/// default found on `PATH` could belong to a real installation.
pub const HC_VARIABLE: &str = "DOGR_SHELL_HC";

/// Live tests of one process share a session name, so they run one after the other even when the harness uses more
/// threads.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Starts every child process with an empty environment; the caller adds what the child needs.
pub struct CleanSpawner;

impl Spawner for CleanSpawner {
    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command.env_clear();
        command
    }
}

/// A scratch herdr-core session: its folders, its environment and its core process.
///
/// Dropping it stops the core of this session and removes the folder, also when a test fails.
pub struct IsolatedCore {
    /// The scratch folder, `/tmp/dsl-<pid>`. A Unix socket path must stay short (104 bytes on macOS).
    pub root: PathBuf,
    /// The session name, `t<pid>`.
    pub session: String,
    /// The `hc` program, from [`HC_VARIABLE`].
    pub program: PathBuf,
    /// The complete environment of every child process of this session (and nothing else).
    pub env: Vec<(OsString, OsString)>,
    /// Other scratch sessions this one started (a machine added with `--via` runs one); stopped with it.
    peers: Mutex<Vec<String>>,
    /// The core and `hc` processes that existed before this session started (the owner's own, among others).
    before: Vec<u32>,
    /// Keeps other tests of this process out while this one runs.
    _turn: MutexGuard<'static, ()>,
}

impl IsolatedCore {
    /// Creates the folders and the environment and starts the scratch core.
    ///
    /// # Panics
    /// When [`HC_VARIABLE`] is not set, does not name a file, or the core does not start.
    pub fn start() -> IsolatedCore {
        let turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let program = std::env::var_os(HC_VARIABLE).map(PathBuf::from).unwrap_or_else(|| {
            panic!("set {HC_VARIABLE} to the `hc` program to run the live tests (there is no default)")
        });
        assert!(
            program.is_absolute() && program.is_file(),
            "{HC_VARIABLE} must be the absolute path of the `hc` program"
        );
        let pid = std::process::id();
        let root = PathBuf::from(format!("/tmp/dsl-{pid}"));
        let session = format!("t{pid}");
        // A folder left by a killed run with the same pid is ours too: stop its core first.
        if root.exists() {
            let stale = Self::describe(&root, &session, &program, turn);
            drop(stale);
            return Self::start();
        }
        for dir in ["home", "zdot", "state", "config", "data", "cache"] {
            std::fs::create_dir_all(root.join(dir)).expect("create the scratch folders");
        }
        // An empty history file name and a plain prompt: nothing of the real shell setup is read or written.
        std::fs::write(root.join("zdot/.zshrc"), "PROMPT='%% '\nSAVEHIST=0\n").unwrap();
        let core = Self::describe(&root, &session, &program, turn);
        assert!(
            core.hc(&["server", "start"]),
            "the scratch core did not start"
        );
        core
    }

    /// Builds the value for a scratch folder without creating anything on disk.
    ///
    /// * `root` - the scratch folder.
    /// * `session` - the session name.
    /// * `program` - the `hc` program.
    /// * `turn` - the guard that keeps other tests of this process out.
    fn describe(
        root: &Path,
        session: &str,
        program: &Path,
        turn: MutexGuard<'static, ()>,
    ) -> IsolatedCore {
        let path = |d: &str| OsString::from(root.join(d));
        let hc_dir = program.parent().map(Path::to_path_buf).unwrap_or_default();
        let search = format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", hc_dir.display());
        let env = vec![
            ("HC_SESSION".into(), OsString::from(session)),
            ("XDG_STATE_HOME".into(), path("state")),
            ("XDG_CONFIG_HOME".into(), path("config")),
            ("XDG_DATA_HOME".into(), path("data")),
            ("XDG_CACHE_HOME".into(), path("cache")),
            ("HOME".into(), path("home")),
            ("ZDOTDIR".into(), path("zdot")),
            ("PATH".into(), OsString::from(search)),
            ("LANG".into(), OsString::from("en_US.UTF-8")),
        ];
        IsolatedCore {
            root: root.to_path_buf(),
            session: session.to_owned(),
            program: program.to_path_buf(),
            env,
            peers: Mutex::new(Vec::new()),
            before: Self::snapshot(),
            _turn: turn,
        }
    }

    /// Runs `hc <args>` in the scratch environment.
    ///
    /// * `args` - the arguments after `hc`.
    ///
    /// Returns whether it ran and exited successfully.
    pub fn hc(&self, args: &[&str]) -> bool {
        Command::new(&self.program)
            .args(args)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Runs `hc <args>` for another session of the same scratch environment.
    ///
    /// * `session` - the other session's name; it is stopped together with this one.
    /// * `args` - the arguments after `hc`.
    ///
    /// Returns whether it ran and exited successfully.
    pub fn hc_in(&self, session: &str, args: &[&str]) -> bool {
        {
            let mut peers = self.peers.lock().unwrap();
            if !peers.iter().any(|p| p == session) {
                peers.push(session.to_owned());
            }
        }
        Command::new(&self.program)
            .args(args)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .env("HC_SESSION", session)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Registers another session of this scratch environment so that `shutdown` stops it too.
    ///
    /// * `session` - the other session's name (a machine added with `--via` starts one on first use).
    pub fn adopt_peer(&self, session: &str) {
        let mut peers = self.peers.lock().unwrap();
        if !peers.iter().any(|p| p == session) {
            peers.push(session.to_owned());
        }
    }

    /// Opens a library connection to the scratch core over `hc connect`.
    ///
    /// * `limits` - the limits of the connection.
    pub fn connect_with(&self, limits: Limits) -> Connection {
        let spec = CommandSpec {
            program: self.program.clone(),
            args: vec!["connect".into()],
            env: self.env.clone(),
        };
        let transport = ChildTransport::new(spec, Arc::new(CleanSpawner), limits.diagnostic_bytes);
        Connection::open(
            Box::new(transport),
            OpenOptions {
                limits,
                cancel: None,
            },
        )
        .expect("connect to the scratch core")
    }

    /// Opens a library connection with the default limits.
    pub fn connect(&self) -> Connection {
        self.connect_with(Limits::default())
    }

    /// The id the tests give the connection.
    pub fn connection_id(&self) -> ConnectionId {
        ConnectionId::new("live")
    }

    /// The process ids of every herdr-core or `hc` process on the machine, with their command lines.
    fn core_processes() -> Vec<(u32, String)> {
        let Ok(out) = Command::new("ps").args(["-axo", "pid=,command="]).output() else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| {
                line.contains("herdr-core") || line.contains("/hc ") || line.contains("hc connect")
            })
            .filter_map(|line| {
                let line = line.trim_start();
                let (pid, command) = line.split_once(char::is_whitespace)?;
                Some((pid.parse().ok()?, command.trim().to_owned()))
            })
            .collect()
    }

    /// The ids of the core and `hc` processes on the machine right now.
    pub fn snapshot() -> Vec<u32> {
        Self::core_processes()
            .into_iter()
            .map(|(pid, _)| pid)
            .collect()
    }

    /// Stops the scratch core and waits for the processes it started to end.
    ///
    /// Returns the ids of core or `hc` processes that did not exist before this session started and are still
    /// there after the stop (empty is the good answer). Those whose command line names this session's folder are
    /// terminated by force, because they are provably ours; any other new process is only reported.
    pub fn shutdown(&self) -> Vec<u32> {
        let peers = self.peers.lock().unwrap().clone();
        for peer in &peers {
            self.hc_in(peer, &["server", "stop"]);
        }
        self.hc(&["server", "stop"]);
        let end = Instant::now() + Duration::from_secs(5);
        let new = |before: &[u32]| -> Vec<(u32, String)> {
            Self::core_processes()
                .into_iter()
                .filter(|(pid, _)| !before.contains(pid) && *pid != std::process::id())
                .collect()
        };
        while Instant::now() < end && !new(&self.before).is_empty() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let root = self.root.to_string_lossy().into_owned();
        let left = new(&self.before);
        for (pid, command) in &left {
            if command.contains(&root) {
                let _ = Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .stderr(Stdio::null())
                    .status();
            }
        }
        left.into_iter().map(|(pid, _)| pid).collect()
    }
}

impl Drop for IsolatedCore {
    fn drop(&mut self) {
        self.shutdown();
        // A string prefix on purpose: nothing outside the scratch names is ever removed.
        if self.root.to_string_lossy().starts_with("/tmp/dsl-") {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}
