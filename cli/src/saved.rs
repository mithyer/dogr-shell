//! What the tool remembers between runs (design D30 (1) and (6)): the connections `dgrs use` saves, and the terminals
//! this tool made.
//!
//! Both live in one folder, found in this order: the environment variable `DGRS_CONFIG_DIR`, then
//! `$XDG_CONFIG_HOME/dgrs`, then `$HOME/.config/dgrs`.
//!
//! * `connections.json` holds the named connections and which one is current. A connection is a backend kind and an
//!   address (a socket path, or a Rex address with the paths of its `ssh` files) and a flag that allows changes. It never
//!   holds a password, a key or a token.
//! * `made.json` holds, for each backend address, the terminals this tool started and when. A command that changes a
//!   terminal refuses one that is not in this list unless `--force` is given. An entry is forgotten when it is 30 days
//!   old, so the file does not grow without end.
//!
//! Files are written whole to a temporary name and renamed, so a crash never leaves half a file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use dogr_shell::{ActionRequired, Error, ErrorKind};
use serde::{Deserialize, Serialize};

use crate::live::SshFlags;
use crate::source::{self, RexAddress, Source};

/// The environment variable that names the folder of the saved files.
pub const CONFIG_VARIABLE: &str = "DGRS_CONFIG_DIR";

/// The environment variable that names the saved connection to use when the command line names no source.
pub const BACKEND_VARIABLE: &str = "DGRS_BACKEND";

/// How long a made terminal is remembered, in seconds (30 days).
const MADE_KEEP: u64 = 30 * 24 * 60 * 60;

/// How long an added machine is remembered, in seconds (180 days). A machine stays added much longer than a terminal
/// lives, and forgetting it would make `machine rm` ask for `--force` for a machine this tool did add.
const MADE_MACHINE_KEEP: u64 = 180 * 24 * 60 * 60;

/// The longest name of a saved connection.
const NAME_LIMIT: usize = 40;

/// The error of a request the person must change.
fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, message).with_action(ActionRequired::InvalidInput)
}

/// The error of a file that cannot be read or written; only the kind of failure is reported, never the content.
fn file_error(what: &str, path: &Path, error: &std::io::Error) -> Error {
    Error::new(
        ErrorKind::Transport,
        format!("cannot {what} {}: {}", path.display(), error.kind()),
    )
}

/// Finds the folder of the saved files from the environment.
///
/// Returns the folder (not yet created), or an error when no home folder can be found.
pub fn config_dir() -> Result<PathBuf, Error> {
    config_dir_from(|name| std::env::var_os(name))
}

/// Finds the folder of the saved files from a way of reading variables (so a test need not change the environment).
///
/// * `get` - the value of an environment variable, when it is set.
///
/// Returns the folder (not yet created), or an error when no home folder can be found.
// TEST:saved[the_config_folder_follows_its_variables]
pub fn config_dir_from(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Result<PathBuf, Error> {
    let from = |name: &str| get(name).filter(|v| !v.is_empty());
    if let Some(dir) = from(CONFIG_VARIABLE) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(dir) = from("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(dir).join("dgrs"));
    }
    if let Some(home) = from("HOME") {
        return Ok(PathBuf::from(home).join(".config/dgrs"));
    }
    Err(Error::new(
        ErrorKind::NotFound,
        format!("no place for the saved files: set {CONFIG_VARIABLE} or HOME"),
    ))
}

/// Checks the name of a saved connection: lower-case letters, digits, `.`, `_` and `-`, starting with a letter or a
/// digit, at most 40 characters.
///
/// * `name` - the name the person typed.
///
/// Returns an error that says what a name looks like.
// TEST:saved[a_name_is_checked]
pub fn check_name(name: &str) -> Result<(), Error> {
    let first = name.chars().next();
    let good = first.is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.len() <= NAME_LIMIT
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    if good {
        Ok(())
    } else {
        Err(invalid(
            "a connection name has lower-case letters, digits, `.`, `_` and `-` (at most 40, starting with a letter or a digit)",
        ))
    }
}

/// Writes a file whole: to a temporary name in the same folder, then renamed over the target.
///
/// * `path` - the file.
/// * `text` - what it holds.
fn write_atomic(path: &Path, text: &str) -> Result<(), Error> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| file_error("make the folder", dir, &e))?;
    let temporary = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&temporary, text).map_err(|e| file_error("write", &temporary, &e))?;
    #[cfg(unix)]
    {
        // The files name sockets and hosts; only the owner reads them.
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temporary, path).map_err(|e| {
        let _ = std::fs::remove_file(&temporary);
        file_error("replace", path, &e)
    })
}

/// Reads a JSON file, or the default when it does not exist.
///
/// * `path` - the file.
///
/// Returns an error when the file cannot be read or is not what this tool wrote (the text of the file is not repeated).
fn read_or_default<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> Result<T, Error> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|_| {
            Error::new(
                ErrorKind::Protocol,
                format!(
                    "{} is not a file this tool wrote; remove it to start again",
                    path.display()
                ),
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(file_error("read", path, &e)),
    }
}

/// Which kind of address a saved connection holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedKind {
    /// An exact herdr-core socket path. Only a scratch instance saves one (`dgrs scratch start --save`); the address is
    /// the path.
    Socket,
    /// The running herdr-core of this computer. The address is the session name, or empty for "whatever `hc` would
    /// use here" (`HC_SESSION`, else `default`). The socket is found again at every use, so a restart or a moved
    /// runtime folder does not make the connection stale.
    Herdr,
    /// A Rex server. The address is empty for the server of this computer (asked of the `rex` program at every use),
    /// or `unix:///path`, a path, or `ssh://[user@]host[:port]`.
    Rex,
    /// The running dogr-backend of this computer. The address is the session name, or empty for "whatever `dgrn` would
    /// use here" (`DGRN_SESSION`, else `default`). Found again at every use, like [`SavedKind::Herdr`].
    DogrBackend,
}

/// One saved connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedConnection {
    /// What the address is.
    pub kind: SavedKind,
    /// The address as it was typed (checked when it was saved and again when it is used).
    pub address: String,
    /// `ssh -F <file>` for an `ssh://` address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_config: Option<PathBuf>,
    /// `ssh -i <file>` for an `ssh://` address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_identity: Option<PathBuf>,
    /// Whether commands that change things are allowed on this connection (set with `dgrs use --write`).
    #[serde(default)]
    pub write: bool,
}

impl SavedConnection {
    /// Makes a connection from what the command line named, checking the address.
    ///
    /// Nothing is looked for here: a connection can be saved before its backend is started.
    ///
    /// * `herdr` - `--herdr`: `None` when the flag is absent, `Some(None)` for a bare flag, `Some(Some(session))`.
    /// * `rex` - `--rex`, in the same shape (a value is an address).
    /// * `ssh` - the `--ssh-config` and `--ssh-identity` values.
    /// * `write` - whether changes are allowed.
    ///
    /// Returns the connection, or an error when not exactly one of `herdr` and `rex` is given or the session or address
    /// is not usable.
    // TEST:saved[a_connection_is_made_from_the_flags]
    pub fn from_flags(
        herdr: Option<Option<&str>>,
        rex: Option<Option<&str>>,
        ssh: &SshFlags,
        write: bool,
    ) -> Result<SavedConnection, Error> {
        let mut is_ssh_rex = false;
        let (kind, address) = match (herdr, rex) {
            (Some(session), None) => {
                // A blank session stays blank: it means "as `hc` would pick", decided at every use.
                let address = match session.filter(|name| !name.trim().is_empty()) {
                    Some(name) => source::herdr_session(Some(name), None)?,
                    None => String::new(),
                };
                (SavedKind::Herdr, address)
            }
            (None, Some(Some(text))) => {
                is_ssh_rex = matches!(source::parse_rex(text)?, RexAddress::Ssh(_));
                (SavedKind::Rex, text.to_owned())
            }
            (None, Some(None)) => (SavedKind::Rex, String::new()),
            _ => {
                return Err(invalid(
                    "name the connection to save with exactly one of --herdr and --rex",
                ));
            }
        };
        if (ssh.config.is_some() || ssh.identity.is_some()) && !is_ssh_rex {
            return Err(invalid(
                "--ssh-config and --ssh-identity apply only to an ssh:// Rex address",
            ));
        }
        Ok(SavedConnection {
            kind,
            address,
            ssh_config: ssh.config.clone(),
            ssh_identity: ssh.identity.clone(),
            write,
        })
    }

    /// Makes a connection to the dogr-backend of this computer from `--dogr-backend`.
    ///
    /// * `session` - `None` for a bare flag (the session is decided at every use), or the session name.
    /// * `ssh` - the `--ssh-config` and `--ssh-identity` values; a dogr-backend on this computer has no use for them.
    /// * `write` - whether changes are allowed.
    ///
    /// Returns the connection, or an error when the session name is not usable or an `ssh` setting is given.
    // TEST:saved[a_dogr_backend_connection_is_made_from_its_flag]
    pub fn from_dogr_flag(
        session: Option<&str>,
        ssh: &SshFlags,
        write: bool,
    ) -> Result<SavedConnection, Error> {
        if ssh.config.is_some() || ssh.identity.is_some() {
            return Err(invalid(
                "--ssh-config and --ssh-identity apply only to an ssh:// Rex address",
            ));
        }
        // A blank session stays blank, as for `--herdr`: it means "as `dgrn` would pick", decided at every use.
        let address = match session.filter(|name| !name.trim().is_empty()) {
            Some(name) => source::dogr_session(Some(name), None)?,
            None => String::new(),
        };
        Ok(SavedConnection {
            kind: SavedKind::DogrBackend,
            address,
            ssh_config: None,
            ssh_identity: None,
            write,
        })
    }

    /// Makes a connection to an exact herdr-core socket, as a scratch instance has one.
    ///
    /// * `path` - the socket path (absolute).
    /// * `write` - whether changes are allowed.
    ///
    /// Returns the connection, or an error when the path is not absolute.
    // TEST:saved[a_connection_is_made_from_the_flags]
    pub fn to_socket(path: &Path, write: bool) -> Result<SavedConnection, Error> {
        source::check_socket(path.to_path_buf())?;
        Ok(SavedConnection {
            kind: SavedKind::Socket,
            address: path.to_string_lossy().into_owned(),
            ssh_config: None,
            ssh_identity: None,
            write,
        })
    }

    /// The source this connection names. A herdr-core session and the Rex server of this computer are looked for now.
    ///
    /// Returns an error when the saved address is no longer usable (the file was edited by hand), or when nothing is
    /// running where it points.
    // TEST:cli_terminals[a_saved_herdr_connection_follows_its_session]
    pub fn source(&self) -> Result<Source, Error> {
        match self.kind {
            SavedKind::Socket => Ok(Source::Socket(source::check_socket(PathBuf::from(
                &self.address,
            ))?)),
            SavedKind::Herdr => Ok(Source::Socket(source::herdr_socket(
                Some(self.address.as_str()).filter(|name| !name.is_empty()),
            )?)),
            SavedKind::DogrBackend => Ok(Source::Dogr(source::dogr_socket(
                Some(self.address.as_str()).filter(|name| !name.is_empty()),
            )?)),
            SavedKind::Rex if self.address.is_empty() => Ok(Source::Rex(source::rex_local()?)),
            SavedKind::Rex => Ok(Source::Rex(source::parse_rex(&self.address)?)),
        }
    }

    /// The settings of the system `ssh` this connection carries.
    pub fn ssh(&self) -> SshFlags {
        SshFlags {
            config: self.ssh_config.clone(),
            identity: self.ssh_identity.clone(),
        }
    }
}

/// The saved connections and which one is current.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// The name of the current connection, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// The connections by name.
    #[serde(default)]
    pub connections: BTreeMap<String, SavedConnection>,
}

impl Saved {
    /// The file inside the folder.
    fn path(dir: &Path) -> PathBuf {
        dir.join("connections.json")
    }

    /// Reads the saved connections.
    ///
    /// * `dir` - the folder of the saved files.
    ///
    /// Returns an empty set when nothing was saved yet.
    // TEST:saved[connections_are_saved_listed_and_forgotten]
    pub fn load(dir: &Path) -> Result<Saved, Error> {
        read_or_default(&Self::path(dir))
    }

    /// Writes the saved connections.
    ///
    /// * `dir` - the folder of the saved files (made when it is missing).
    pub fn store(&self, dir: &Path) -> Result<(), Error> {
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| Error::new(ErrorKind::Protocol, e.to_string()))?;
        write_atomic(&Self::path(dir), &text)
    }

    /// Saves a connection under a name and makes it the current one.
    ///
    /// * `name` - the name (see [`check_name`]); a connection of that name is replaced.
    /// * `connection` - the connection.
    pub fn save(&mut self, name: &str, connection: SavedConnection) -> Result<(), Error> {
        check_name(name)?;
        self.connections.insert(name.to_owned(), connection);
        self.current = Some(name.to_owned());
        Ok(())
    }

    /// Looks a connection up.
    ///
    /// * `name` - the name.
    ///
    /// Returns the connection, or an error that lists the names there are.
    pub fn get(&self, name: &str) -> Result<&SavedConnection, Error> {
        self.connections.get(name).ok_or_else(|| {
            let names: Vec<&str> = self.connections.keys().map(String::as_str).collect();
            invalid(format!(
                "no saved connection `{name}` (saved: {})",
                if names.is_empty() {
                    "none".to_owned()
                } else {
                    names.join(", ")
                }
            ))
        })
    }

    /// Forgets a connection; when it was the current one nothing is current afterwards.
    ///
    /// * `name` - the name.
    ///
    /// Returns an error when there is no such connection.
    pub fn forget(&mut self, name: &str) -> Result<(), Error> {
        self.get(name)?;
        self.connections.remove(name);
        if self.current.as_deref() == Some(name) {
            self.current = None;
        }
        Ok(())
    }

    /// Makes a saved connection the current one.
    ///
    /// * `name` - the name.
    ///
    /// Returns an error when there is no such connection.
    pub fn select(&mut self, name: &str) -> Result<(), Error> {
        self.get(name)?;
        self.current = Some(name.to_owned());
        Ok(())
    }
}

/// The key under which the terminals made on one backend are kept: the same backend gives the same key however its
/// address was typed.
///
/// * `source` - a herdr-core socket or a Rex address source.
///
/// Returns the key, or `None` for a source that is data.
// TEST:saved[a_backend_has_one_key_however_it_is_typed]
pub fn backend_key(source: &Source) -> Option<String> {
    match source {
        Source::Socket(path) => Some(format!("socket:{}", path.display())),
        Source::Dogr(path) => Some(format!("dogr:{}", path.display())),
        Source::Rex(RexAddress::Unix(path)) => Some(format!("rex:unix:{}", path.display())),
        Source::Rex(RexAddress::Ssh(target)) => Some(format!(
            "rex:ssh:{}:{}",
            target.destination(),
            target.port().unwrap_or(0)
        )),
        Source::Stub(_) | Source::Fixture(_) => None,
    }
}

/// The seconds since 1970, or 0 when the clock is set before it.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The terminals and the machines this tool started, by backend.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Made {
    /// For each backend key, the text of each terminal's address and the second it was made.
    #[serde(default)]
    terminals: BTreeMap<String, BTreeMap<String, u64>>,
    /// For each backend key, the id of each machine this tool added and the second it was added. An id the backend
    /// gave to another machine later would count as ours: the backends do not reuse ids in practice (D36).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    machines: BTreeMap<String, BTreeMap<String, u64>>,
}

impl Made {
    /// The file inside the folder.
    fn path(dir: &Path) -> PathBuf {
        dir.join("made.json")
    }

    /// Reads the list.
    ///
    /// * `dir` - the folder of the saved files.
    ///
    /// Returns an empty list when nothing was made yet.
    // TEST:saved[made_terminals_are_remembered_and_forgotten]
    pub fn load(dir: &Path) -> Result<Made, Error> {
        read_or_default(&Self::path(dir))
    }

    /// Writes the list, leaving out what is older than 30 days.
    ///
    /// * `dir` - the folder of the saved files (made when it is missing).
    /// * `now` - the current second.
    pub fn store(&mut self, dir: &Path, now: u64) -> Result<(), Error> {
        self.prune(now);
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| Error::new(ErrorKind::Protocol, e.to_string()))?;
        write_atomic(&Self::path(dir), &text)
    }

    /// Drops what is older than 30 days, and a backend with nothing left.
    fn prune(&mut self, now: u64) {
        for list in self.terminals.values_mut() {
            list.retain(|_, made| now.saturating_sub(*made) < MADE_KEEP);
        }
        self.terminals.retain(|_, list| !list.is_empty());
        for list in self.machines.values_mut() {
            list.retain(|_, made| now.saturating_sub(*made) < MADE_MACHINE_KEEP);
        }
        self.machines.retain(|_, list| !list.is_empty());
    }

    /// Notes that this tool made a terminal.
    ///
    /// * `backend` - the key of the backend (see [`backend_key`]).
    /// * `terminal` - the text form of the terminal's address.
    /// * `now` - the current second.
    pub fn record(&mut self, backend: &str, terminal: &str, now: u64) {
        self.terminals
            .entry(backend.to_owned())
            .or_default()
            .insert(terminal.to_owned(), now);
    }

    /// Forgets a terminal (it was removed).
    ///
    /// * `backend` - the key of the backend.
    /// * `terminal` - the text form of the terminal's address.
    pub fn forget(&mut self, backend: &str, terminal: &str) {
        if let Some(list) = self.terminals.get_mut(backend) {
            list.remove(terminal);
        }
    }

    /// Whether this tool made the terminal.
    ///
    /// * `backend` - the key of the backend.
    /// * `terminal` - the text form of the terminal's address.
    pub fn contains(&self, backend: &str, terminal: &str) -> bool {
        self.terminals
            .get(backend)
            .is_some_and(|list| list.contains_key(terminal))
    }

    /// Notes that this tool added a machine.
    ///
    /// * `backend` - the key of the backend.
    /// * `machine` - the machine's id as `machine ls` shows it.
    /// * `now` - the current second.
    // TEST:saved[added_machines_are_remembered_for_a_long_time]
    pub fn record_machine(&mut self, backend: &str, machine: &str, now: u64) {
        self.machines
            .entry(backend.to_owned())
            .or_default()
            .insert(machine.to_owned(), now);
    }

    /// Forgets a machine (it was removed).
    ///
    /// * `backend` - the key of the backend.
    /// * `machine` - the machine's id.
    // TEST:saved[added_machines_are_remembered_for_a_long_time]
    pub fn forget_machine(&mut self, backend: &str, machine: &str) {
        if let Some(list) = self.machines.get_mut(backend) {
            list.remove(machine);
        }
    }

    /// Whether this tool added the machine.
    ///
    /// * `backend` - the key of the backend.
    /// * `machine` - the machine's id.
    // TEST:saved[added_machines_are_remembered_for_a_long_time]
    pub fn contains_machine(&self, backend: &str, machine: &str) -> bool {
        self.machines
            .get(backend)
            .is_some_and(|list| list.contains_key(machine))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch folder that is removed afterwards.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let path =
                std::env::temp_dir().join(format!("dgr-saved-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            Dir(path)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A name is lower-case words with `.`, `_` and `-`, and not too long.
    // TEST:saved[a_name_is_checked]
    #[test]
    fn a_name_is_checked() {
        for good in ["a", "core-1", "my.rex_2", "0abc"] {
            assert!(check_name(good).is_ok(), "{good}");
        }
        for bad in ["", "-a", "A", "a b", "a/b", &"x".repeat(41)] {
            let error = check_name(bad).unwrap_err();
            assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{bad}");
        }
    }

    /// A connection is made from exactly one of the two address flags, and a bad address is refused at once.
    // TEST:saved[a_connection_is_made_from_the_flags]
    #[test]
    fn a_connection_is_made_from_the_flags() {
        let ssh = SshFlags::default();
        // A herdr-core session is kept by name; a bare flag keeps none, so `hc`'s own rules decide at every use.
        let named = SavedConnection::from_flags(Some(Some("work")), None, &ssh, true).unwrap();
        assert_eq!(named.kind, SavedKind::Herdr);
        assert_eq!(named.address, "work");
        assert!(named.write);
        let bare = SavedConnection::from_flags(Some(None), None, &ssh, false).unwrap();
        assert_eq!((bare.kind, bare.address.as_str()), (SavedKind::Herdr, ""));
        let blank = SavedConnection::from_flags(Some(Some(" ")), None, &ssh, false).unwrap();
        assert_eq!(blank.address, "");
        assert!(SavedConnection::from_flags(Some(Some("a/b")), None, &ssh, false).is_err());
        // An exact socket is only made by code (a scratch instance), and has to be absolute.
        let socket = SavedConnection::to_socket(Path::new("/tmp/x.sock"), true).unwrap();
        assert_eq!(socket.kind, SavedKind::Socket);
        assert_eq!(
            socket.source().unwrap(),
            Source::Socket(PathBuf::from("/tmp/x.sock"))
        );
        assert!(SavedConnection::to_socket(Path::new("rel.sock"), false).is_err());
        // A Rex server: this computer's (no address kept), or an address that is checked.
        let local = SavedConnection::from_flags(None, Some(None), &ssh, false).unwrap();
        assert_eq!((local.kind, local.address.as_str()), (SavedKind::Rex, ""));
        let rex = SavedConnection::from_flags(None, Some(Some("ssh://me@box:2222")), &ssh, false)
            .unwrap();
        assert_eq!(rex.kind, SavedKind::Rex);
        assert!(matches!(
            rex.source().unwrap(),
            Source::Rex(RexAddress::Ssh(_))
        ));
        assert!(SavedConnection::from_flags(None, None, &ssh, false).is_err());
        assert!(SavedConnection::from_flags(Some(None), Some(Some("/a")), &ssh, false).is_err());
        assert!(SavedConnection::from_flags(None, Some(Some("nonsense")), &ssh, false).is_err());
    }

    /// Saving makes a connection current, the file reads back the same, and forgetting the current one clears it.
    // TEST:saved[connections_are_saved_listed_and_forgotten]
    #[test]
    fn connections_are_saved_listed_and_forgotten() {
        let dir = Dir::new("connections");
        assert_eq!(Saved::load(&dir.0).unwrap(), Saved::default());
        let mut saved = Saved::default();
        let ssh = SshFlags {
            config: Some("/c".into()),
            identity: None,
        };
        let one = SavedConnection::to_socket(Path::new("/a.sock"), false).unwrap();
        let two = SavedConnection::from_flags(None, Some(Some("ssh://box")), &ssh, true).unwrap();
        saved.save("one", one.clone()).unwrap();
        saved.save("two", two.clone()).unwrap();
        assert_eq!(saved.current.as_deref(), Some("two"));
        saved.store(&dir.0).unwrap();
        let back = Saved::load(&dir.0).unwrap();
        assert_eq!(back, saved);
        assert_eq!(back.get("two").unwrap().ssh().config, Some("/c".into()));
        // An unknown name lists the known ones.
        let error = back.get("none").unwrap_err();
        assert!(error.message.contains("one, two"), "{}", error.message);
        let mut back = back;
        back.select("one").unwrap();
        assert_eq!(back.current.as_deref(), Some("one"));
        back.forget("one").unwrap();
        assert_eq!(back.current, None);
        assert!(back.forget("one").is_err());
        // A bad name is refused and nothing is saved.
        assert!(back.save("Bad Name", two).is_err());
        assert!(!back.connections.contains_key("Bad Name"));
        // A file this tool did not write is refused without repeating it.
        std::fs::write(dir.0.join("connections.json"), "secret text").unwrap();
        let error = Saved::load(&dir.0).unwrap_err();
        assert!(!error.message.contains("secret text"));
    }

    /// Made terminals are noted per backend, forgotten, and dropped after 30 days.
    // TEST:saved[made_terminals_are_remembered_and_forgotten]
    #[test]
    fn made_terminals_are_remembered_and_forgotten() {
        let dir = Dir::new("made");
        let mut made = Made::load(&dir.0).unwrap();
        made.record("socket:/a", "herdr:t1", 1_000);
        made.record("rex:unix:/b", "rex:s/b", 1_000);
        assert!(made.contains("socket:/a", "herdr:t1"));
        assert!(!made.contains("socket:/a", "rex:s/b"));
        made.store(&dir.0, 2_000).unwrap();
        let mut back = Made::load(&dir.0).unwrap();
        assert_eq!(back, made);
        back.forget("socket:/a", "herdr:t1");
        assert!(!back.contains("socket:/a", "herdr:t1"));
        back.record("socket:/a", "herdr:t2", 1_000 + MADE_KEEP);
        back.store(&dir.0, 1_000 + MADE_KEEP).unwrap();
        let after = Made::load(&dir.0).unwrap();
        // The old one is gone after 30 days, the new one stays.
        assert!(!after.contains("rex:unix:/b", "rex:s/b"));
        assert!(after.contains("socket:/a", "herdr:t2"));
    }

    /// An added machine is noted per backend, forgotten on removal, and kept for 180 days (a terminal for 30); a file
    /// without any machine reads back as before.
    // TEST:saved[added_machines_are_remembered_for_a_long_time]
    #[test]
    fn added_machines_are_remembered_for_a_long_time() {
        let dir = Dir::new("machines");
        let mut made = Made::load(&dir.0).unwrap();
        made.record_machine("socket:/a", "box-id", 1_000);
        made.record_machine("rex:unix:/b", "host:1", 1_000);
        made.record("socket:/a", "herdr:t1", 1_000);
        assert!(made.contains_machine("socket:/a", "box-id"));
        assert!(
            !made.contains_machine("socket:/a", "host:1"),
            "another backend's machine is not ours"
        );
        assert!(
            !made.contains("socket:/a", "box-id"),
            "a machine is not a terminal"
        );
        // 31 days on: the terminal is gone, both machines stay; 181 days on: the machines go too.
        made.store(&dir.0, 1_000 + MADE_KEEP + 1).unwrap();
        let after = Made::load(&dir.0).unwrap();
        assert!(!after.contains("socket:/a", "herdr:t1"));
        assert!(after.contains_machine("socket:/a", "box-id"));
        let mut later = after.clone();
        later.forget_machine("rex:unix:/b", "host:1");
        assert!(!later.contains_machine("rex:unix:/b", "host:1"));
        later.store(&dir.0, 1_000 + MADE_MACHINE_KEEP + 1).unwrap();
        assert!(
            !Made::load(&dir.0)
                .unwrap()
                .contains_machine("socket:/a", "box-id")
        );
        // An older file, which has no `machines`, still reads.
        std::fs::write(dir.0.join("made.json"), r#"{"terminals": {}}"#).unwrap();
        assert!(Made::load(&dir.0).is_ok());
    }

    /// A dogr-backend connection keeps its session like a herdr-core one, takes no `ssh` setting, and has a key of its
    /// own, so a herdr-core socket and a dogr-backend socket never share terminals made by this tool.
    // TEST:saved[a_dogr_backend_connection_is_made_from_its_flag]
    #[test]
    fn a_dogr_backend_connection_is_made_from_its_flag() {
        let ssh = SshFlags::default();
        let named = SavedConnection::from_dogr_flag(Some("work"), &ssh, true).unwrap();
        assert_eq!(named.kind, SavedKind::DogrBackend);
        assert_eq!(named.address, "work");
        assert!(named.write);
        let bare = SavedConnection::from_dogr_flag(None, &ssh, false).unwrap();
        assert_eq!(
            (bare.kind, bare.address.as_str()),
            (SavedKind::DogrBackend, "")
        );
        let blank = SavedConnection::from_dogr_flag(Some(" "), &ssh, false).unwrap();
        assert_eq!(blank.address, "");
        assert!(SavedConnection::from_dogr_flag(Some("a/b"), &ssh, false).is_err());
        let with_ssh = SshFlags {
            config: Some("/c".into()),
            identity: None,
        };
        assert!(SavedConnection::from_dogr_flag(None, &with_ssh, false).is_err());
        // The file keeps the kind under a readable name.
        let json = serde_json::to_string(&named).unwrap();
        assert!(json.contains("\"dogr_backend\""), "{json}");
        assert_eq!(
            backend_key(&Source::Dogr("/run/d.sock".into())).as_deref(),
            Some("dogr:/run/d.sock")
        );
        assert_ne!(
            backend_key(&Source::Dogr("/run/s.sock".into())),
            backend_key(&Source::Socket("/run/s.sock".into()))
        );
    }

    /// The same backend has the same key whatever form its address was typed in.
    // TEST:saved[a_backend_has_one_key_however_it_is_typed]
    #[test]
    fn a_backend_has_one_key_however_it_is_typed() {
        let plain = Source::Rex(source::parse_rex("/run/s.sock").unwrap());
        let url = Source::Rex(source::parse_rex("unix:///run/s.sock").unwrap());
        assert_eq!(backend_key(&plain), backend_key(&url));
        assert_ne!(
            backend_key(&Source::Socket("/run/s.sock".into())),
            backend_key(&plain)
        );
        let ssh = Source::Rex(source::parse_rex("ssh://me@box:2222").unwrap());
        assert_eq!(backend_key(&ssh).as_deref(), Some("rex:ssh:me@box:2222"));
        assert_eq!(backend_key(&Source::Stub(source::Stub::Rex)), None);
    }

    /// The folder follows its variables in a fixed order, and an empty value counts as not set.
    // TEST:saved[the_config_folder_follows_its_variables]
    #[test]
    fn the_config_folder_follows_its_variables() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| std::ffi::OsString::from(value))
            }
        };
        let home = &[("HOME", "/h")];
        assert_eq!(
            config_dir_from(env(home)).unwrap(),
            PathBuf::from("/h/.config/dgrs")
        );
        let xdg = &[("HOME", "/h"), ("XDG_CONFIG_HOME", "/x")];
        assert_eq!(config_dir_from(env(xdg)).unwrap(), PathBuf::from("/x/dgrs"));
        let own = &[
            ("HOME", "/h"),
            ("XDG_CONFIG_HOME", "/x"),
            (CONFIG_VARIABLE, "/d"),
        ];
        assert_eq!(config_dir_from(env(own)).unwrap(), PathBuf::from("/d"));
        let empty = &[("HOME", "/h"), (CONFIG_VARIABLE, "")];
        assert_eq!(
            config_dir_from(env(empty)).unwrap(),
            PathBuf::from("/h/.config/dgrs")
        );
        assert!(config_dir_from(env(&[])).is_err());
    }
}
