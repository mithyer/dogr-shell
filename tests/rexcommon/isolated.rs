//! An isolated Rex server for the live tests (design section 13).
//!
//! Like `tests/common/isolated.rs` for herdr-core: everything a test starts lives in one scratch folder under
//! `/tmp`, the environment of the server is built from a clean map (an inherited `REX_*` or `XDG_*` variable can
//! never send a test to the owner's server), the server listens on a socket inside the scratch folder only, and only
//! the process this helper started is ever stopped. See `docs/rex-live-research.md`, section 6, for the rules this follows.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dogr_shell::Limits;
use dogr_shell::rex::{OpenOptions, RexConnection, UnixDialer};

/// The environment variable that names the `rex` program the live tests run (the one inside `Rex Server.rex`). There
/// is no default on purpose: a default found on `PATH` could belong to the owner's installation.
pub const REX_VARIABLE: &str = "DOGR_SHELL_REX";

/// The `rex` program the live tests run: the file [`REX_VARIABLE`] names.
///
/// # Panics
/// When the variable is not set, or does not name an absolute path of a file.
pub fn rex_program() -> PathBuf {
    let program = std::env::var_os(REX_VARIABLE)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            panic!("set {REX_VARIABLE} to the `rex` program to run the live tests (there is no default)")
        });
    assert!(
        program.is_absolute() && program.is_file(),
        "{REX_VARIABLE} must be the absolute path of the `rex` program"
    );
    program
}

/// The whole environment a scratch Rex process runs with, built from nothing: nothing of the real one (an inherited
/// `REX_*` or `XDG_*` variable, the real `HOME`) can reach it.
///
/// * `root` - the scratch folder that holds `home`, `run`, `state`, `tmp`, `config`, `cache` and `data`.
pub fn environment(root: &Path) -> Vec<(String, String)> {
    let path = |d: &str| root.join(d).to_string_lossy().into_owned();
    [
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
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect()
}

/// What a command run through a scratch `sshd` needs to find the scratch Rex: the environment, the folder that
/// holds `.local/bin/rex`, and the program that wrapper runs.
pub struct RemoteEnv {
    /// The scratch folder (the same layout as an [`IsolatedRex`] root).
    pub root: PathBuf,
    /// The `rex` program.
    pub program: PathBuf,
}

impl RemoteEnv {
    /// A scratch folder with the layout of an isolated Rex but no server: the other computer has Rex installed and
    /// nothing running.
    ///
    /// * `root` - the folder to make (it must be a scratch path; its parent exists).
    pub fn without_server(root: &Path) -> RemoteEnv {
        for dir in ["home", "run", "state", "tmp", "config", "cache", "data"] {
            std::fs::create_dir_all(root.join(dir)).expect("create the scratch folders");
        }
        RemoteEnv {
            root: root.to_owned(),
            program: rex_program(),
        }
    }
}

/// Live tests of one process share a scratch folder name, so they run one after the other.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// A scratch Rex server: its folders, its environment and its process.
///
/// Dropping it stops the server and removes the folder, also when a test fails.
pub struct IsolatedRex {
    /// The scratch folder, `/tmp/dsr-<pid>`. A Unix socket path must stay short (104 bytes on macOS).
    pub root: PathBuf,
    /// The socket the server listens on, inside the scratch folder. It has the default name (`server.sock` in the
    /// runtime folder), so `rex server status` finds it from the scratch environment alone.
    pub socket: PathBuf,
    /// The `rex` program this server runs (the one [`REX_VARIABLE`] names).
    pub program: PathBuf,
    /// The server process.
    child: Child,
    /// The Rex server processes that existed before this one started (the owner's own, among others).
    before: Vec<u32>,
    /// Keeps other tests of this process out while this one runs.
    _turn: MutexGuard<'static, ()>,
}

impl IsolatedRex {
    /// Creates the folders and the environment and starts the scratch server.
    ///
    /// # Panics
    /// When [`REX_VARIABLE`] is not set, does not name a file, or the server does not start listening in time.
    pub fn start() -> IsolatedRex {
        let turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let program = rex_program();
        let root = PathBuf::from(format!("/tmp/dsr-{}", std::process::id()));
        // A folder left by a killed run with the same pid is ours: nothing of it is reused.
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "run", "state", "tmp", "config", "cache", "data"] {
            std::fs::create_dir_all(root.join(dir)).expect("create the scratch folders");
        }
        // An empty history file name and a plain prompt: nothing of the real shell setup is read or written.
        std::fs::write(root.join("home/.zshrc"), "PROMPT='%% '\nSAVEHIST=0\n").unwrap();
        std::fs::write(root.join("rex.conf"), "").unwrap();
        let socket = root.join("run/server.sock");
        let before = Self::server_processes()
            .into_iter()
            .map(|(pid, _)| pid)
            .collect();
        let path = |d: &str| root.join(d);
        let log = std::fs::File::create(root.join("server.log")).expect("create the server log");
        let child = Command::new(&program)
            .args(["server", "run", "--listen"])
            .arg(format!("unix://{}", socket.display()))
            .arg("--state-dir")
            .arg(path("state"))
            .arg("--config")
            .arg(path("rex.conf"))
            .arg("--no-fs")
            .env_clear()
            .envs(environment(&root))
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("start the scratch Rex server");
        let rex = IsolatedRex {
            root,
            socket,
            program,
            child,
            before,
            _turn: turn,
        };
        rex.wait_listening();
        rex
    }

    /// What a scratch `sshd` needs to run commands that find this server, as if this were the other computer.
    pub fn remote_env(&self) -> RemoteEnv {
        RemoteEnv {
            root: self.root.clone(),
            program: self.program.clone(),
        }
    }

    /// Waits until the server accepts a connection.
    ///
    /// # Panics
    /// When it does not within 20 seconds.
    fn wait_listening(&self) {
        let end = Instant::now() + Duration::from_secs(20);
        let mut last = String::new();
        while Instant::now() < end {
            match RexConnection::open(
                Arc::new(UnixDialer::new(self.socket.clone())),
                OpenOptions::default(),
            ) {
                Ok(connection) => {
                    connection.close();
                    return;
                }
                Err(error) => last = error.to_string(),
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("the scratch Rex server did not accept a connection: {last}");
    }

    /// Opens a library connection to the scratch server.
    ///
    /// * `limits` - the limits of the connection.
    /// * `name` - the client name in the hello (the server lists it, which tells two connections apart).
    pub fn connect_with(&self, limits: Limits, name: &str) -> RexConnection {
        RexConnection::open(
            Arc::new(UnixDialer::new(self.socket.clone())),
            OpenOptions {
                limits,
                client_name: name.to_owned(),
                ..OpenOptions::default()
            },
        )
        .expect("connect to the scratch Rex server")
    }

    /// Opens a library connection with the default limits.
    ///
    /// * `name` - the client name in the hello.
    pub fn connect(&self, name: &str) -> RexConnection {
        self.connect_with(Limits::default(), name)
    }

    /// The process ids and command lines of every Rex server on the machine.
    fn server_processes() -> Vec<(u32, String)> {
        let Ok(out) = Command::new("ps").args(["-axo", "pid=,command="]).output() else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| line.contains("rex server run") || line.contains("Rex Server.rex"))
            .filter_map(|line| {
                let line = line.trim_start();
                let (pid, command) = line.split_once(char::is_whitespace)?;
                Some((pid.parse().ok()?, command.trim().to_owned()))
            })
            .collect()
    }

    /// Whether any process still has the scratch folder in its command line (a terminal's shell, for example).
    pub fn processes_in(root: &Path) -> Vec<(u32, String)> {
        let Ok(out) = Command::new("ps").args(["-axo", "pid=,command="]).output() else {
            return Vec::new();
        };
        let root = root.to_string_lossy().into_owned();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| line.contains(&root))
            .filter_map(|line| {
                let line = line.trim_start();
                let (pid, command) = line.split_once(char::is_whitespace)?;
                Some((pid.parse().ok()?, command.trim().to_owned()))
            })
            // This test process may have the folder in its own arguments; it is not a leftover.
            .filter(|(pid, _)| *pid != std::process::id())
            .collect()
    }

    /// The ids of every process below `root` in the process tree (children, their children and so on).
    ///
    /// * `root` - the process whose descendants are wanted.
    pub fn descendants(root: u32) -> Vec<u32> {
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

    /// Whether a process with this id exists. `ps` answers for another user's process too, where `kill -0` would
    /// fail with a permission error (the terminals' `login` runs as root).
    ///
    /// * `pid` - the process id.
    pub fn alive(pid: u32) -> bool {
        Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "pid="])
            .output()
            .is_ok_and(|out| !out.stdout.is_empty())
    }

    /// Stops the scratch server and waits for the processes it started to end.
    ///
    /// Returns the ids of processes that are still there after the stop (empty is the good answer): Rex server
    /// processes that did not exist before this one started, processes that were below the scratch server (its
    /// terminals), and processes that still name the scratch folder. Only the child this helper started is signalled;
    /// anything else is reported, never killed. A second call returns the same kind of report and signals nothing.
    pub fn shutdown(&mut self) -> Vec<u32> {
        // Looked at before the stop: afterwards the terminals' parent is gone and the tree cannot be walked.
        let tree = Self::descendants(self.child.id());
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
        let before = self.before.clone();
        let left = |root: &Path| -> Vec<u32> {
            let mut left: Vec<u32> = Self::server_processes()
                .into_iter()
                .map(|(pid, _)| pid)
                .filter(|pid| !before.contains(pid))
                .collect();
            left.extend(Self::processes_in(root).into_iter().map(|(p, _)| p));
            left.extend(tree.iter().copied().filter(|pid| Self::alive(*pid)));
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

impl Drop for IsolatedRex {
    fn drop(&mut self) {
        self.shutdown();
        // A string prefix on purpose: nothing outside the scratch names is ever removed.
        if self.root.to_string_lossy().starts_with("/tmp/dsr-") {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}
