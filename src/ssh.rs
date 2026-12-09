//! Running the system `ssh` (design section 8): the destination, the options every run carries, and what a failed
//! run means.
//!
//! The library never speaks the SSH protocol itself. It starts the `ssh` program the way a person would, with a few
//! options that make it safe to run without a person (never ask a question, notice a dead link, never share a
//! connection with another run). Everything here builds arguments or reads results; the processes are started by
//! the caller of [`SshOptions::command`] and by `rex::tunnel`.
//!
//! The user's own `ssh` configuration is read as it is (`~/.ssh/config`, host aliases, `ProxyJump`, identities),
//! unless [`SshOptions::config_file`] names another one: that is how a test keeps the owner's keys and known hosts
//! out of the run, because `ssh` ignores `$HOME` and reads the account's real folder.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use crate::error::{ActionRequired, Error, ErrorKind};
use crate::transport::{Spawner, StdSpawner};

/// The computer to reach: a host (or a host alias of the user's `ssh` configuration), with an optional account and
/// port.
///
/// The text is checked when the value is made, so no part of it can be taken for an `ssh` option (a host that starts
/// with `-`) or carry a space or a control character.
// TEST:ssh_args[targets_are_checked]
#[derive(Clone, PartialEq, Eq)]
pub struct SshTarget {
    /// The account to log in as; `None` leaves it to the user's configuration.
    user: Option<String>,
    /// The host name, address or alias.
    host: String,
    /// The port; `None` leaves it to the user's configuration.
    port: Option<u16>,
}

impl SshTarget {
    /// Makes a target from its parts.
    ///
    /// # Parameters
    /// - `host`: a host name, an address or an alias. Letters, digits, `.`, `_`, `-` and `:` (for an IPv6 address),
    ///   not starting with `-`.
    /// - `user`: the account, with the same characters but no `:`.
    /// - `port`: the port, not zero.
    ///
    /// # Errors
    /// `Unsupported` with `InvalidInput` when a part is empty, has another character or starts with `-`.
    pub fn new(host: &str, user: Option<&str>, port: Option<u16>) -> Result<SshTarget, Error> {
        if !is_name(host, true) {
            return Err(invalid(
                "the host name is empty or has a character ssh cannot take",
            ));
        }
        if let Some(user) = user
            && !is_name(user, false)
        {
            return Err(invalid(
                "the account name is empty or has a character ssh cannot take",
            ));
        }
        if port == Some(0) {
            return Err(invalid("the port is zero"));
        }
        Ok(SshTarget {
            user: user.map(str::to_owned),
            host: host.to_owned(),
            port,
        })
    }

    /// Reads `[user@]host[:port]`, with an IPv6 address written as `[::1]` when a port follows.
    ///
    /// # Parameters
    /// - `text`: the destination as a person writes it.
    ///
    /// # Errors
    /// As [`SshTarget::new`], and when the port is not a number.
    pub fn parse(text: &str) -> Result<SshTarget, Error> {
        let (user, rest) = match text.rsplit_once('@') {
            Some((user, rest)) => (Some(user), rest),
            None => (None, text),
        };
        let (host, port) = if let Some(inner) = rest.strip_prefix('[') {
            let (host, after) = inner
                .split_once(']')
                .ok_or_else(|| invalid("a bracketed address has no closing bracket"))?;
            match after {
                "" => (host, None),
                after => (host, Some(after.strip_prefix(':').ok_or_else(bad_port)?)),
            }
        } else {
            match rest.rsplit_once(':') {
                // A single colon separates the port; more than one is an IPv6 address with no port.
                Some((host, port)) if !host.contains(':') => (host, Some(port)),
                _ => (rest, None),
            }
        };
        let port = match port {
            None => None,
            Some(port) => Some(port.parse::<u16>().map_err(|_| bad_port())?),
        };
        SshTarget::new(host, user, port)
    }

    /// The destination argument for `ssh`: `host`, or `user@host`.
    pub fn destination(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}", self.host),
            None => self.host.clone(),
        }
    }

    /// The port, when the target names one.
    pub fn port(&self) -> Option<u16> {
        self.port
    }
}

impl fmt::Debug for SshTarget {
    /// Prints the destination and the port; the host of a machine is not a secret, but a log line should not carry it
    /// by accident, so the text is the same one `ssh` is given.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SshTarget({}", self.destination())?;
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        write!(f, ")")
    }
}

/// Whether `text` is a plain name: not empty, only the allowed characters, not starting with `-`.
///
/// # Parameters
/// - `text`: the host or the account.
/// - `colon`: whether `:` is allowed (a host may be an IPv6 address).
fn is_name(text: &str, colon: bool) -> bool {
    !text.is_empty()
        && !text.starts_with('-')
        && text.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') || (colon && c == ':')
        })
}

/// The error of a value that cannot be given to `ssh`.
fn invalid(message: &str) -> Error {
    Error::new(ErrorKind::Unsupported, message).with_action(ActionRequired::InvalidInput)
}

/// The error of a port that is not a number.
fn bad_port() -> Error {
    invalid("the port is not a number from 1 to 65535")
}

/// How every `ssh` run of the library is made.
///
/// The defaults suit a program with no person at the keyboard: `BatchMode` (a question is a failure, never a prompt),
/// a connect timeout, a keep-alive that notices a dead link, and no shared connection (a `ControlMaster` from the
/// user's configuration would keep a forward alive after its `ssh` process ended). Host-key checking is not touched:
/// an unknown or changed host key is a failure with [`ActionRequired::HostKey`].
#[derive(Clone)]
pub struct SshOptions {
    /// The program: `ssh` (looked up on `PATH`) or a path.
    pub program: PathBuf,
    /// Another configuration file (`-F`); `None` reads the user's own. A test names a scratch one.
    pub config_file: Option<PathBuf>,
    /// A private key (`-i`); naming one also sets `IdentitiesOnly=yes`, so no other key of the user is offered.
    pub identity_file: Option<PathBuf>,
    /// More `-o name=value` options, after the defaults (the first value wins in `ssh`, so these cannot override
    /// the defaults above them but can add others such as `UserKnownHostsFile`).
    pub extra_options: Vec<(String, String)>,
    /// How long `ssh` may take to connect (`ConnectTimeout`, whole seconds, at least 1).
    pub connect_timeout: Duration,
    /// How often `ssh` asks the server whether it is still there (`ServerAliveInterval`, whole seconds).
    pub alive_interval: Duration,
    /// How many unanswered questions end the link (`ServerAliveCountMax`).
    pub alive_count: u32,
    /// How the process is started on this OS (a window application hides the console window).
    pub spawner: Arc<dyn Spawner>,
}

impl Default for SshOptions {
    fn default() -> Self {
        SshOptions {
            program: PathBuf::from("ssh"),
            config_file: None,
            identity_file: None,
            extra_options: Vec::new(),
            connect_timeout: Duration::from_secs(10),
            alive_interval: Duration::from_secs(15),
            alive_count: 3,
            spawner: Arc::new(StdSpawner),
        }
    }
}

impl fmt::Debug for SshOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshOptions")
            .field("program", &self.program)
            .field("config_file", &self.config_file)
            .field("identity_file", &self.identity_file)
            .field("extra_options", &self.extra_options)
            .field("connect_timeout", &self.connect_timeout)
            .field("alive_interval", &self.alive_interval)
            .field("alive_count", &self.alive_count)
            .finish_non_exhaustive()
    }
}

impl SshOptions {
    /// The arguments of one `ssh` run, in the order `ssh` needs them.
    ///
    /// # Parameters
    /// - `target`: where to log in.
    /// - `extra`: arguments that come before the destination (a forward, more options).
    /// - `remote`: the command to run there, one string for the remote shell; `None` runs none (a forward with
    ///   `-N` or `-O`).
    ///
    /// # Returns
    /// The arguments, not including the program. The destination comes after `--`, so a value that looks like an
    /// option can never be taken for one.
    ///
    /// # Errors
    /// `Unsupported` with `InvalidInput` when an extra option has a name or value `ssh` cannot take in one piece.
    // TEST:ssh_args[the_order_and_the_defaults, an_identity_file_keeps_other_keys_out, extra_options_are_checked]
    pub fn args(
        &self,
        target: &SshTarget,
        extra: &[OsString],
        remote: Option<&str>,
    ) -> Result<Vec<OsString>, Error> {
        let mut args: Vec<OsString> = Vec::new();
        if let Some(file) = &self.config_file {
            args.push("-F".into());
            args.push(file.into());
        }
        let seconds = |d: Duration| d.as_secs().max(1).to_string();
        let defaults = [
            "BatchMode=yes".to_owned(),
            format!("ConnectTimeout={}", seconds(self.connect_timeout)),
            format!("ServerAliveInterval={}", seconds(self.alive_interval)),
            format!("ServerAliveCountMax={}", self.alive_count.max(1)),
            "ControlMaster=no".to_owned(),
            "ControlPath=none".to_owned(),
            // Only errors are printed, so a first-contact notice never hides the reason of a failure.
            "LogLevel=ERROR".to_owned(),
        ];
        for option in defaults {
            args.push("-o".into());
            args.push(option.into());
        }
        if let Some(key) = &self.identity_file {
            args.push("-o".into());
            args.push("IdentitiesOnly=yes".into());
            args.push("-i".into());
            args.push(key.into());
        }
        for (name, value) in &self.extra_options {
            if name.is_empty()
                || !name.chars().all(|c| c.is_ascii_alphanumeric())
                || value.chars().any(char::is_control)
            {
                return Err(invalid(
                    "an extra ssh option has a name or a value ssh cannot take",
                ));
            }
            args.push("-o".into());
            args.push(format!("{name}={value}").into());
        }
        if let Some(port) = target.port {
            args.push("-p".into());
            args.push(port.to_string().into());
        }
        // No terminal: the remote command's streams are plain bytes.
        args.push("-T".into());
        args.extend(extra.iter().cloned());
        args.push("--".into());
        args.push(target.destination().into());
        if let Some(remote) = remote {
            args.push(remote.into());
        }
        Ok(args)
    }

    /// Makes the command of one `ssh` run, not yet started.
    ///
    /// # Parameters
    /// - `target`, `extra`, `remote`: as for [`SshOptions::args`].
    ///
    /// # Errors
    /// As [`SshOptions::args`].
    pub fn command(
        &self,
        target: &SshTarget,
        extra: &[OsString],
        remote: Option<&str>,
    ) -> Result<Command, Error> {
        let mut command = self.spawner.command(&self.program);
        command.args(self.args(target, extra, remote)?);
        Ok(command)
    }
}

/// What a failed `ssh` run says, as a typed error.
///
/// `ssh` reports its own failures on its error output with the exit status 255, and the remote command's failures
/// with that command's status, so the two are told apart by the status first and by the text second. The message
/// names the class of the failure; only a failure that fits no class carries the last line `ssh` printed, cleaned
/// and cut short.
///
/// # Parameters
/// - `stderr`: what the run wrote to its error output (the start of it is enough).
/// - `status`: the exit status; `None` when a signal ended it.
///
/// # Returns
/// A `Transport` error, with the action a person can take when the text says which, a `Timeout` when the link timed
/// out, and `NotFound` with `BackendMissing` when the remote command was not found (status 127).
// TEST:ssh_args[failures_are_classified]
pub fn failure(stderr: &str, status: Option<i32>) -> Error {
    let text = stderr.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| text.contains(n));
    if status == Some(127) {
        return Error::new(
            ErrorKind::NotFound,
            "the program to run was not found on that computer",
        )
        .with_action(ActionRequired::BackendMissing);
    }
    if has(&[
        "host key verification failed",
        "remote host identification has changed",
    ]) {
        return Error::new(
            ErrorKind::Transport,
            "ssh does not trust the host key of that computer (it is unknown or has changed)",
        )
        .with_action(ActionRequired::HostKey);
    }
    if has(&[
        "permission denied",
        "too many authentication failures",
        "no more authentication methods",
    ]) {
        return Error::new(
            ErrorKind::Transport,
            "ssh was refused: authentication failed",
        )
        .with_action(ActionRequired::AuthFailed);
    }
    if has(&["timed out", "timeout"]) {
        return Error::new(
            ErrorKind::Timeout,
            "ssh did not reach that computer in time",
        )
        .with_action(ActionRequired::Unreachable);
    }
    if has(&[
        "could not resolve hostname",
        "name or service not known",
        "nodename nor servname",
        "connection refused",
        "no route to host",
        "network is unreachable",
        "host is down",
        "connection reset",
        "connection closed by",
        "broken pipe",
    ]) {
        return Error::new(ErrorKind::Transport, "ssh cannot reach that computer")
            .with_action(ActionRequired::Unreachable);
    }
    let last = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(clean_line);
    let message = match (status, last) {
        (Some(code), Some(line)) => format!("ssh failed (exit status {code}): {line}"),
        (Some(code), None) => format!("ssh failed (exit status {code})"),
        (None, _) => "ssh was ended by a signal".to_owned(),
    };
    Error::new(ErrorKind::Transport, message).with_action(ActionRequired::Other("ssh".into()))
}

/// Cuts a line of `ssh`'s output to 200 characters and drops control characters.
fn clean_line(line: &str) -> String {
    line.chars().filter(|c| !c.is_control()).take(200).collect()
}
