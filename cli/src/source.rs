//! Where the tool gets its world from (design section 11, "sources").
//!
//! Four kinds, chosen by one flag each, and never two at once:
//!
//! | Flag | Source |
//! |---|---|
//! | `--stub herdr\|rex` | a built-in synthetic world; nothing is started or contacted |
//! | `--fixture FILE` | a world written by `world --json` |
//! | `--socket PATH` | a running herdr-core, through its own socket (no `hc` process in between) |
//! | `--rex ADDRESS` | a running Rex server: `unix:///path`, an absolute path, or `ssh://[user@]host[:port]` |

use std::path::PathBuf;

use dogr_shell::ssh::SshTarget;
use dogr_shell::{ActionRequired, Error, ErrorKind};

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
    /// A running Rex server.
    Rex(RexAddress),
}

impl Source {
    /// Whether the source is a running backend (the others are data, and nothing can be attached to them).
    pub fn is_live(&self) -> bool {
        matches!(self, Source::Socket(_) | Source::Rex(_))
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

/// Checks that a socket path is one this tool will connect to.
///
/// * `path` - the path given to `--socket`.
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
}
