//! Where the tool gets its world from (design section 11, "sources").
//!
//! Six ways to name one, chosen by one flag each, and never two at once:
//!
//! | Flag | Source |
//! |---|---|
//! | `--stub herdr\|rex` | a built-in synthetic world; nothing is started or contacted |
//! | `--fixture FILE` | a world written by `world --json` |
//! | `--herdr[=SESSION]` | the running herdr-core of this computer, through its own socket (no `hc` process in between); the socket is found by herdr-core's own rules, never asked of the core |
//! | `--dogr-backend[=SESSION]` | the running dogr-backend of this computer, through its own socket; found by its own rules (`DGRN_SOCKET`, `DGRN_SESSION`), never asked of the backend |
//! | `--rex[=ADDRESS]` | a running Rex server: the one of this computer (asked of the `rex` program), or `unix:///path`, an absolute path, or `ssh://[user@]host[:port]` |
//! | `-c NAME` | a connection saved with `dgrs use` |
//!
//! There is no flag for a socket path: a herdr-core on an unusual path is reached the way `hc` reaches it, with
//! `HC_SOCKET` (or the `socket` key of its configuration file), and a Rex server on an unusual path with
//! `--rex=/path`.

use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dogr_shell::BackendKind;
use dogr_shell::herdr::endpoint::{self, EndpointContext, EndpointNames};
use dogr_shell::rex::local;
use dogr_shell::ssh::SshTarget;
use dogr_shell::{ActionRequired, Error, ErrorKind};

/// The environment variable that names the `rex` program to ask (the same one the scratch instances start).
const REX_PROGRAM_VARIABLE: &str = "DOGR_SHELL_REX";

/// How long the question "where does the Rex server listen" may take.
const REX_STATUS_TIMEOUT: Duration = Duration::from_secs(10);

/// The built-in synthetic worlds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Stub {
    /// A herdr-core connection with a proxied machine, an implicit workspace and an unplaced pane.
    Herdr,
    /// A Rex connection with a layout, a floating pane and a detached block.
    Rex,
}

/// Where a Rex server is reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RexAddress {
    /// A Unix socket on this computer.
    Unix(PathBuf),
    /// Another computer, reached with the system `ssh` and one forward of the server's socket.
    Ssh(SshTarget),
}

/// Where the world comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A built-in synthetic world.
    Stub(Stub),
    /// A world file.
    Fixture(PathBuf),
    /// A running herdr-core's socket.
    Socket(PathBuf),
    /// A running dogr-backend's socket. It speaks the herdr protocol and also keeps the terminals' history on disk.
    Dogr(PathBuf),
    /// A running Rex server.
    Rex(RexAddress),
}

impl Source {
    /// Whether the source is a running backend (the others are data, and nothing can be attached to them).
    pub fn is_live(&self) -> bool {
        matches!(self, Source::Socket(_) | Source::Dogr(_) | Source::Rex(_))
    }
}

/// The error of an address the tool cannot read.
fn bad_address(message: &str) -> Error {
    Error::new(ErrorKind::Unsupported, message).with_action(ActionRequired::InvalidInput)
}

/// Reads the text of `--rex`.
///
/// * `text` - `unix:///path`, an absolute path, or `ssh://[user@]host[:port]`.
///
/// Returns the address, or an error that says what the three accepted forms are.
// TEST:source[a_rex_address_is_read_in_three_forms]
pub fn parse_rex(text: &str) -> Result<RexAddress, Error> {
    if let Some(rest) = text.strip_prefix("ssh://") {
        return Ok(RexAddress::Ssh(SshTarget::parse(
            rest.trim_end_matches('/'),
        )?));
    }
    let path = text.strip_prefix("unix://").unwrap_or(text);
    if path.starts_with('/') && path.len() > 1 {
        return Ok(RexAddress::Unix(PathBuf::from(path)));
    }
    Err(bad_address(
        "a Rex address is unix:///path, an absolute path, or ssh://[user@]host[:port]",
    ))
}

/// The session a `--herdr` flag names: the value given, else `HC_SESSION` as `hc` reads it, else the default.
///
/// * `given` - the value of `--herdr=SESSION` (or of a saved connection), if any.
/// * `env` - the value of `HC_SESSION`, if set.
///
/// Returns the checked session name, or an error when it cannot be a folder name.
// TEST:source[the_session_comes_from_the_flag_then_the_environment_then_the_default]
pub fn herdr_session(given: Option<&str>, env: Option<&str>) -> Result<String, Error> {
    let given = given.filter(|name| !name.trim().is_empty());
    endpoint::session_name(given.or(env))
}

/// Where the herdr-core session would listen in a given environment, by herdr-core's own rules.
///
/// Nothing is looked at on the disk except the configuration file's `socket` key and `/run/user/<uid>`.
///
/// * `context` - the environment facts (`HC_SOCKET`, the XDG folders, `HOME`, the user id).
/// * `given` - the value of `--herdr=SESSION`, if any.
/// * `env` - the value of `HC_SESSION`, if set.
///
/// Returns the socket path and the session's name.
// TEST:source[the_socket_follows_herdr_cores_rules]
pub fn herdr_socket_in(
    context: &EndpointContext,
    given: Option<&str>,
    env: Option<&str>,
) -> Result<(PathBuf, String), Error> {
    let session = herdr_session(given, env)?;
    let socket = context.socket(&session)?;
    Ok((socket, session))
}

/// The socket of the running herdr-core a `--herdr` flag (or a saved connection) names.
///
/// The path is worked out the way `hc` works it out (`HC_SOCKET`, the configuration file, the runtime folders, the
/// state folder; see `dogr_shell::herdr::endpoint`) and checked to be a socket. The core is never asked, because
/// `hc server status` would start one that is not running.
///
/// * `given` - the value of `--herdr=SESSION`, if any.
///
/// Returns the socket path, or an error: `NotFound` when nothing listens there (the message names the session and the
/// path that was looked at, and what to do), or an invalid-input error for a bad session name.
// TEST:cli_terminals[a_herdr_flag_finds_the_core_by_its_session]
pub fn herdr_socket(given: Option<&str>) -> Result<PathBuf, Error> {
    core_socket(&EndpointNames::HERDR_CORE, given)
}

/// The socket of the running dogr-backend a `--dogr-backend` flag (or a saved connection) names.
///
/// The same as [`herdr_socket`] with the names of dogr-backend: the folder `dogr-backend` and the variables
/// `DGRN_SOCKET` and `DGRN_SESSION`. The backend is never asked, because `dgrn server status` could start one.
///
/// * `given` - the value of `--dogr-backend=SESSION`, if any.
///
/// Returns the socket path, or an error: `NotFound` when nothing listens there, or an invalid-input error for a bad
/// session name.
// TEST:source[the_dogr_backend_socket_follows_its_own_names]
pub fn dogr_socket(given: Option<&str>) -> Result<PathBuf, Error> {
    core_socket(&EndpointNames::DOGR_BACKEND, given)
}

/// The session a `--dogr-backend` flag names: the value given, else `DGRN_SESSION`, else the default.
///
/// * `given` - the value of `--dogr-backend=SESSION` (or of a saved connection), if any.
/// * `env` - the value of `DGRN_SESSION`, if set.
///
/// Returns the checked session name, or an error when it cannot be a folder name.
// TEST:source[the_dogr_backend_session_comes_from_the_flag_then_dgrn_session_then_the_default]
pub fn dogr_session(given: Option<&str>, env: Option<&str>) -> Result<String, Error> {
    herdr_session(given, env)
}

/// Looks for the socket of a core of one family.
///
/// * `names` - whose names the rules use.
/// * `given` - the session the flag names, if any.
///
/// Returns the socket, or `NotFound` that names the session, the path looked at and what to do.
fn core_socket(names: &EndpointNames, given: Option<&str>) -> Result<PathBuf, Error> {
    // SAFETY: `getuid` has no arguments, cannot fail and touches no memory.
    let uid = unsafe { libc::getuid() };
    let context = EndpointContext::from_env_for(names, uid);
    let env = std::env::var(names.session_variable).ok();
    let (socket, session) = herdr_socket_in(&context, given, env.as_deref())?;
    if is_socket(&socket) {
        return Ok(socket);
    }
    // What to say to start one, and which flag names another session, by family.
    let (what, start, flag) = if names.kind == BackendKind::DogrBackend {
        (
            "dogr-backend",
            "`dgrn server start`",
            "--dogr-backend=SESSION",
        )
    } else {
        ("herdr-core", "`hc server start`", "--herdr=SESSION")
    };
    Err(Error::new(
        ErrorKind::NotFound,
        format!(
            "no {what} is listening for session `{session}` (looked at {}); start one with {start}, \
             or name another session with {flag}",
            socket.display()
        ),
    )
    .with_action(ActionRequired::Unreachable))
}

/// Whether `path` is a socket (a link is not followed, so a planted link is not taken for one).
fn is_socket(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

/// Finds the `rex` program to ask: `DOGR_SHELL_REX` when it is set, else `PATH`, else `~/.local/bin`.
///
/// Returns the absolute path of the program, or `NotFound` with what to do.
// TEST:rex_local[the_program_is_looked_for_in_path_and_in_local_bin]
pub fn rex_program() -> Result<PathBuf, Error> {
    if let Some(program) = std::env::var_os(REX_PROGRAM_VARIABLE).filter(|v| !v.is_empty()) {
        let program = PathBuf::from(program);
        return if program.is_absolute() && program.is_file() {
            Ok(program)
        } else {
            Err(bad_address(&format!(
                "{REX_PROGRAM_VARIABLE} must be the absolute path of the `rex` program"
            )))
        };
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    local::find_program(std::env::var_os("PATH").as_deref(), home.as_deref()).ok_or_else(|| {
        Error::new(
            ErrorKind::NotFound,
            format!(
                "the `rex` program was not found: put it on PATH, or set {REX_PROGRAM_VARIABLE} to its path"
            ),
        )
        .with_action(ActionRequired::BackendMissing)
    })
}

/// The Unix socket of the Rex server of this computer, asked of the `rex` program (which never starts a server for
/// the question).
///
/// Returns the address, or an error: the program is missing, no server is running (`NotFound`), or the answer is not
/// usable.
// TEST:cli_terminals[a_rex_flag_with_no_value_asks_the_rex_program]
pub fn rex_local() -> Result<RexAddress, Error> {
    let program = rex_program()?;
    local::local_socket(&program, REX_STATUS_TIMEOUT, None).map(RexAddress::Unix)
}

/// Checks that a socket path is one this tool will connect to.
///
/// * `path` - an explicit herdr-core socket path (a saved scratch connection holds one).
///
/// Returns the path when it is absolute (a relative one could mean a different socket in another folder).
// TEST:source[a_socket_path_must_be_absolute]
pub fn check_socket(path: PathBuf) -> Result<PathBuf, Error> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(bad_address("a socket path must be absolute"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three forms of a Rex address are read, and anything else is refused with the list of forms.
    // TEST:source[a_rex_address_is_read_in_three_forms]
    #[test]
    fn a_rex_address_is_read_in_three_forms() {
        assert_eq!(
            parse_rex("unix:///tmp/x/server.sock").unwrap(),
            RexAddress::Unix("/tmp/x/server.sock".into())
        );
        assert_eq!(
            parse_rex("/tmp/x/server.sock").unwrap(),
            RexAddress::Unix("/tmp/x/server.sock".into())
        );
        let RexAddress::Ssh(target) = parse_rex("ssh://me@box.example:2222/").unwrap() else {
            panic!("an ssh address");
        };
        assert_eq!(target.destination(), "me@box.example");
        assert_eq!(target.port(), Some(2222));
        for bad in [
            "",
            "box.example",
            "ssh://",
            "ssh://box:notaport",
            "http://x",
            "/",
        ] {
            assert!(parse_rex(bad).is_err(), "{bad:?} must be refused");
        }
    }

    /// Only an absolute socket path is accepted.
    // TEST:source[a_socket_path_must_be_absolute]
    #[test]
    fn a_socket_path_must_be_absolute() {
        assert!(check_socket("/tmp/a.sock".into()).is_ok());
        assert!(check_socket("a.sock".into()).is_err());
    }

    /// The session is the flag's value, else `HC_SESSION`, else the default; a blank value counts as none.
    // TEST:source[the_session_comes_from_the_flag_then_the_environment_then_the_default]
    #[test]
    fn the_session_comes_from_the_flag_then_the_environment_then_the_default() {
        assert_eq!(herdr_session(Some("work"), Some("env")).unwrap(), "work");
        assert_eq!(herdr_session(None, Some("env")).unwrap(), "env");
        assert_eq!(herdr_session(Some(" "), Some("env")).unwrap(), "env");
        assert_eq!(herdr_session(None, None).unwrap(), "default");
        assert_eq!(herdr_session(Some(""), None).unwrap(), "default");
        assert!(herdr_session(Some("a/b"), None).is_err());
        assert!(herdr_session(None, Some("..")).is_err());
    }

    /// The socket follows herdr-core's rules for the environment it is given, and the session is reported with it.
    // TEST:source[the_socket_follows_herdr_cores_rules]
    #[test]
    fn the_socket_follows_herdr_cores_rules() {
        let mut context = EndpointContext {
            home: Some("/Users/ray".into()),
            uid: 501,
            ..EndpointContext::default()
        };
        let (socket, session) = herdr_socket_in(&context, None, None).unwrap();
        assert_eq!(
            socket,
            PathBuf::from("/Users/ray/.local/state/herdr-core/default/default.sock")
        );
        assert_eq!(session, "default");
        let (socket, session) = herdr_socket_in(&context, Some("work"), Some("env")).unwrap();
        assert_eq!(
            socket,
            PathBuf::from("/Users/ray/.local/state/herdr-core/work/work.sock")
        );
        assert_eq!(session, "work");
        // HC_SOCKET wins over the session, as it does for `hc`.
        context.socket_override = Some("/tmp/x.sock".into());
        assert_eq!(
            herdr_socket_in(&context, Some("work"), None).unwrap().0,
            PathBuf::from("/tmp/x.sock")
        );
    }

    /// The socket of a dogr-backend follows its own names (folder `dogr-backend`, variable `DGRN_SOCKET`), not herdr-core's.
    // TEST:source[the_dogr_backend_socket_follows_its_own_names]
    #[test]
    fn the_dogr_backend_socket_follows_its_own_names() {
        let mut context = EndpointContext {
            names: EndpointNames::DOGR_BACKEND,
            home: Some("/Users/ray".into()),
            uid: 501,
            ..EndpointContext::default()
        };
        let (socket, session) = herdr_socket_in(&context, Some("work"), None).unwrap();
        assert_eq!(
            socket,
            PathBuf::from("/Users/ray/.local/state/dogr-backend/work/work.sock")
        );
        assert_eq!(session, "work");
        // DGRN_SOCKET (the override of this family) wins over the session.
        context.socket_override = Some("/tmp/d.sock".into());
        assert_eq!(
            herdr_socket_in(&context, None, None).unwrap().0,
            PathBuf::from("/tmp/d.sock")
        );
    }

    /// The session of a dogr-backend is the flag's value, else `DGRN_SESSION`, else the default.
    // TEST:source[the_dogr_backend_session_comes_from_the_flag_then_dgrn_session_then_the_default]
    #[test]
    fn the_dogr_backend_session_comes_from_the_flag_then_dgrn_session_then_the_default() {
        assert_eq!(dogr_session(Some("work"), Some("env")).unwrap(), "work");
        assert_eq!(dogr_session(None, Some("env")).unwrap(), "env");
        assert_eq!(dogr_session(None, None).unwrap(), "default");
        assert!(dogr_session(Some("a/b"), None).is_err());
    }

    /// Only a real socket counts: a plain file, a missing path and a link to a socket do not.
    // TEST:source[a_socket_is_told_from_a_file_and_a_link]
    #[test]
    fn a_socket_is_told_from_a_file_and_a_link() {
        let dir = PathBuf::from(format!("/tmp/dgr-src-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("s.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let file = dir.join("f");
        std::fs::write(&file, "x").unwrap();
        let link = dir.join("l.sock");
        std::os::unix::fs::symlink(&socket, &link).unwrap();
        assert!(is_socket(&socket));
        assert!(!is_socket(&file));
        assert!(!is_socket(&link));
        assert!(!is_socket(&dir.join("missing")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
