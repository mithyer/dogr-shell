//! Finding the Rex server of this computer without starting it (design D51).
//!
//! A Rex server has no session name to look up: the way to learn where it listens is to ask the `rex` program,
//! `rex server status --json`, with `REX_AUTOSTART=0` so that asking never starts a server. This is the same question
//! [`open_over_ssh`](super::open_over_ssh) puts to another computer, asked here with no `ssh` in between.
//!
//! The socket path found is what [`UnixDialer`](super::UnixDialer) connects to.

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::tunnel::{STATUS_CAP, STDERR_CAP, parse_status, spawn_error, wait_for};
use crate::cancel::CancelToken;
use crate::error::{Error, ErrorKind};
use crate::transport::Diagnostics;

/// Looks for the `rex` program the way a login shell would, plus the place Rex's own installer uses.
///
/// # Parameters
/// - `path_var`: the value of `PATH`, or `None` when it is not set.
/// - `home`: the user's home folder, whose `.local/bin` is searched last (a program started from a window app often
///   has no such entry in its `PATH`).
///
/// # Returns
/// The first regular, executable file named `rex`, or `None`.
// TEST:rex_local[the_program_is_looked_for_in_path_and_in_local_bin]
pub fn find_program(path_var: Option<&OsStr>, home: Option<&Path>) -> Option<PathBuf> {
    let from_path = path_var.into_iter().flat_map(std::env::split_paths);
    let from_home = home.map(|home| home.join(".local/bin"));
    from_path
        .chain(from_home)
        .map(|dir| dir.join("rex"))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// Asks the Rex program where the server of this computer listens.
///
/// The program is run as `rex server status --json` with `REX_AUTOSTART=0`; nothing is started and nothing is written.
/// The environment (`REX_RUNTIME_DIR` included) is passed on, so the answer is the server that `rex` itself would use.
///
/// # Parameters
/// - `program`: the `rex` program (see [`find_program`]).
/// - `timeout`: the longest the question may take.
/// - `cancel`: stops the wait when cancelled.
///
/// # Returns
/// The absolute path of the server's Unix socket.
///
/// # Errors
/// `Transport` with `BackendMissing` when the program cannot be run; `NotFound` when no server is running; `Timeout`
/// and `Cancelled`; `Protocol` when the answer is not a status; `Unsupported` when the server listens on no Unix
/// socket.
// TEST:rex_local[the_status_names_the_local_socket, no_server_running_is_not_found, a_slow_program_times_out, a_missing_program_is_reported]
pub fn local_socket(
    program: &Path,
    timeout: Duration,
    cancel: Option<&CancelToken>,
) -> Result<PathBuf, Error> {
    let mut child = Command::new(program)
        .args(["server", "status", "--json"])
        .env("REX_AUTOSTART", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(spawn_error)?;
    let pipes = child.stdout.take().zip(child.stderr.take());
    let drained = pipes.and_then(|(out, err)| {
        Some((
            Diagnostics::drain(out, STATUS_CAP).ok()?,
            Diagnostics::drain(err, STDERR_CAP).ok()?,
        ))
    });
    let Some((stdout, stderr)) = drained else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::new(
            ErrorKind::Transport,
            "cannot read the output of `rex server status`",
        ));
    };
    let status = wait_for(&mut child, timeout, cancel).map_err(|mut error| {
        if error.kind == ErrorKind::Timeout {
            // The shared wait speaks of "that computer"; this question was asked here.
            error.message = "`rex server status` did not answer in time".to_owned();
        }
        error
    })?;
    let stdout = stdout.text(Duration::from_secs(2));
    let stderr = stderr.text(Duration::from_secs(1));
    match status.code() {
        Some(0) => parse_status(&stdout).map(PathBuf::from),
        // 1 is the status `rex` gives when no server answers.
        Some(1) if stderr.to_ascii_lowercase().contains("not running") => Err(Error::new(
            ErrorKind::NotFound,
            "no Rex server is running on this computer",
        )),
        Some(code) => Err(Error::new(
            ErrorKind::Transport,
            format!("`rex server status` failed (exit status {code})"),
        )),
        None => Err(Error::new(
            ErrorKind::Transport,
            "`rex server status` was ended by a signal",
        )),
    }
}
