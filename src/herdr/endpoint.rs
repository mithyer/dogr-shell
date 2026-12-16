//! Where a herdr-core or dogr-backend session listens (design D51, D58).
//!
//! The core decides the path of its own socket, and a client that wants to reach a session has to know it. This
//! module repeats the core's rules (herdr-core's `paths.rs` and `platform/unix.rs`, which dogr-backend kept) so that a
//! caller finds the socket of a session **without asking the core**: `hc server status` starts a core that is not
//! running, so it cannot be used to look. The two cores follow the same rules and differ only in their names
//! ([`EndpointNames`]): the folder (`herdr-core` or `dogr-backend`) and the two variables (`HC_SOCKET` and
//! `HC_SESSION`, or `DGRN_SOCKET` and `DGRN_SESSION`). The rules, in order (names of herdr-core):
//!
//! 1. `HC_SOCKET`, when it is set and not empty;
//! 2. the `socket` key at the top of `$XDG_CONFIG_HOME/herdr-core/config.toml` (or `~/.config/herdr-core/config.toml`);
//! 3. `$XDG_RUNTIME_DIR/herdr-core/<session>.sock`;
//! 4. `/run/user/<uid>/herdr-core/<session>.sock`, when that folder exists (logins without `XDG_RUNTIME_DIR`);
//! 5. `$XDG_STATE_HOME/herdr-core/<session>/<session>.sock` (or `~/.local/state/...`), which is where macOS ends.
//!
//! The first two rules ignore the session, as the core does. A path found here is where the core *would* listen; the
//! caller decides whether something is there.

use std::path::PathBuf;

use crate::error::{ActionRequired, Error, ErrorKind};
use crate::model::BackendKind;

/// What one core family calls its files and its variables: the part of the endpoint rules that differs between
/// herdr-core and dogr-backend.
///
/// The struct is a table row, not a builder: use [`EndpointNames::HERDR_CORE`] or [`EndpointNames::DOGR_BACKEND`], or
/// find the row of a backend kind with [`EndpointNames::of`].
// TEST:endpoint[each_core_family_has_its_own_names, the_rules_run_in_order_for_dogr_backend]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointNames {
    /// The backend this row belongs to.
    pub kind: BackendKind,
    /// The folder under the runtime, state and config homes, and the stem of the configuration folder.
    pub folder: &'static str,
    /// The variable that holds a socket path winning over every other rule.
    pub socket_variable: &'static str,
    /// The variable that names the session when a command line does not.
    pub session_variable: &'static str,
}

impl EndpointNames {
    /// The names of herdr-core: folder `herdr-core`, variables `HC_SOCKET` and `HC_SESSION`.
    pub const HERDR_CORE: EndpointNames = EndpointNames {
        kind: BackendKind::Herdr,
        folder: "herdr-core",
        socket_variable: "HC_SOCKET",
        session_variable: "HC_SESSION",
    };

    /// The names of dogr-backend: folder `dogr-backend`, variables `DGRN_SOCKET` and `DGRN_SESSION`.
    pub const DOGR_BACKEND: EndpointNames = EndpointNames {
        kind: BackendKind::DogrBackend,
        folder: "dogr-backend",
        socket_variable: "DGRN_SOCKET",
        session_variable: "DGRN_SESSION",
    };

    /// Finds the names of a backend kind.
    ///
    /// # Parameters
    /// - `kind`: the backend kind.
    ///
    /// # Returns
    /// The row, or `None` for a kind that has no session socket of this kind (Rex has its own address rules).
    pub fn of(kind: BackendKind) -> Option<&'static EndpointNames> {
        match kind {
            BackendKind::Herdr => Some(&EndpointNames::HERDR_CORE),
            BackendKind::DogrBackend => Some(&EndpointNames::DOGR_BACKEND),
            _ => None,
        }
    }
}

/// The session a core has when no name is given (the default of both cores).
pub const DEFAULT_SESSION: &str = "default";

/// Checks a session name by the cores' rule (the same for both) and returns the name to use.
///
/// Spaces around the name are removed and an empty name means [`DEFAULT_SESSION`]. A name that could not be a folder
/// name (`.`, `..`, a control character, or any of `/ \ : * ? " < > |`) is refused, as the cores refuse it.
///
/// # Parameters
/// - `raw`: the name as given, or `None` for the default.
///
/// # Returns
/// The cleaned name.
///
/// # Errors
/// `Unsupported` with `InvalidInput` when the name cannot be a folder name.
// TEST:endpoint[session_names_follow_herdr_core]
pub fn session_name(raw: Option<&str>) -> Result<String, Error> {
    let name = raw
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(DEFAULT_SESSION);
    let bad = name == "."
        || name == ".."
        || name
            .chars()
            .any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c));
    if bad {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "a session name cannot be a folder name (use letters, digits, - _ .)",
        )
        .with_action(ActionRequired::InvalidInput));
    }
    Ok(name.to_owned())
}

/// The facts the socket rules read: environment variables and the user's id, as plain data so a test (or a caller that
/// looks for another user's setup) can say them without touching the real environment.
// TEST:endpoint[the_rules_run_in_order, the_rules_run_in_order_for_dogr_backend]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointContext {
    /// Whose names the rules use. herdr-core's unless the caller says otherwise.
    pub names: EndpointNames,
    /// The value of the socket variable of `names` (`HC_SOCKET`, `DGRN_SOCKET`): a socket path that wins over
    /// everything. Empty counts as not set.
    pub socket_override: Option<PathBuf>,
    /// `XDG_RUNTIME_DIR`. Empty counts as not set.
    pub xdg_runtime_dir: Option<PathBuf>,
    /// `XDG_STATE_HOME`. Empty counts as not set.
    pub xdg_state_home: Option<PathBuf>,
    /// `XDG_CONFIG_HOME`. Empty counts as not set.
    pub xdg_config_home: Option<PathBuf>,
    /// `HOME`; the core uses `/` when it is missing, and so does this.
    pub home: Option<PathBuf>,
    /// The user's numeric id, for `/run/user/<uid>`. The library has no system-call dependency, so the caller gives it.
    pub uid: u32,
}

impl Default for EndpointContext {
    /// An empty context with the names of herdr-core.
    fn default() -> Self {
        Self {
            names: EndpointNames::HERDR_CORE,
            socket_override: None,
            xdg_runtime_dir: None,
            xdg_state_home: None,
            xdg_config_home: None,
            home: None,
            uid: 0,
        }
    }
}

impl EndpointContext {
    /// Reads the facts from this process's environment, with the names of herdr-core (`HC_SOCKET`).
    ///
    /// # Parameters
    /// - `uid`: the user's numeric id (`getuid`).
    ///
    /// # Returns
    /// The context.
    pub fn from_env(uid: u32) -> Self {
        Self::from_env_for(&EndpointNames::HERDR_CORE, uid)
    }

    /// Reads the facts from this process's environment, with the names of a core family.
    ///
    /// # Parameters
    /// - `names`: whose names to use; the socket variable of this row is the one that is read.
    /// - `uid`: the user's numeric id (`getuid`).
    ///
    /// # Returns
    /// The context.
    pub fn from_env_for(names: &EndpointNames, uid: u32) -> Self {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        Self {
            names: *names,
            socket_override: var(names.socket_variable),
            xdg_runtime_dir: var("XDG_RUNTIME_DIR"),
            xdg_state_home: var("XDG_STATE_HOME"),
            xdg_config_home: var("XDG_CONFIG_HOME"),
            home: var("HOME"),
            uid,
        }
    }

    /// The folder `HOME` names, or `/` as herdr-core does when it is missing.
    fn home_dir(&self) -> PathBuf {
        self.home.clone().unwrap_or_else(|| PathBuf::from("/"))
    }

    /// The configuration file the core reads.
    ///
    /// # Returns
    /// `$XDG_CONFIG_HOME/<folder>/config.toml`, else `~/.config/<folder>/config.toml`, with the folder of the names in
    /// use (`herdr-core` or `dogr-backend`).
    pub fn config_file(&self) -> PathBuf {
        self.xdg_config_home
            .clone()
            .unwrap_or_else(|| self.home_dir().join(".config"))
            .join(self.names.folder)
            .join("config.toml")
    }

    /// The socket path of a session, reading the configuration file and looking for `/run/user/<uid>`.
    ///
    /// Nothing is started or created. A configuration file that is missing or cannot be read counts as one with no
    /// `socket` key, as the core treats a broken one.
    ///
    /// # Parameters
    /// - `session`: the session name (see [`session_name`]); empty means the default.
    ///
    /// # Returns
    /// The path where the session's core listens, whether or not one is there now.
    ///
    /// # Errors
    /// `Unsupported` with `InvalidInput` when the session name cannot be a folder name.
    // TEST:endpoint[the_rules_run_in_order]
    pub fn socket(&self, session: &str) -> Result<PathBuf, Error> {
        let config = std::fs::read_to_string(self.config_file())
            .ok()
            .and_then(|text| config_socket(&text));
        let user_run = PathBuf::from(format!("/run/user/{}", self.uid));
        self.socket_with(session, config.as_deref(), user_run.is_dir())
    }

    /// The same rules as [`socket`](Self::socket) with the two things they read from the disk given by the caller.
    ///
    /// # Parameters
    /// - `session`: the session name; empty means the default.
    /// - `config_socket`: the `socket` key of the configuration file, when it has one.
    /// - `user_run_dir_exists`: whether `/run/user/<uid>` is a folder.
    ///
    /// # Returns
    /// The path where the session's core listens.
    ///
    /// # Errors
    /// `Unsupported` with `InvalidInput` when the session name cannot be a folder name.
    // TEST:endpoint[the_rules_run_in_order]
    pub fn socket_with(
        &self,
        session: &str,
        config_socket: Option<&str>,
        user_run_dir_exists: bool,
    ) -> Result<PathBuf, Error> {
        let session = session_name(Some(session))?;
        if let Some(path) = &self.socket_override {
            return Ok(path.clone());
        }
        // An empty `socket = ""` would name no path at all; it is skipped here where herdr-core would fail on it later.
        if let Some(path) = config_socket.filter(|path| !path.is_empty()) {
            return Ok(PathBuf::from(path));
        }
        let run = self.xdg_runtime_dir.clone().or_else(|| {
            user_run_dir_exists.then(|| PathBuf::from(format!("/run/user/{}", self.uid)))
        });
        let file = format!("{session}.sock");
        Ok(match run {
            Some(run) => run.join(self.names.folder).join(file),
            None => self
                .xdg_state_home
                .clone()
                .unwrap_or_else(|| self.home_dir().join(".local/state"))
                .join(self.names.folder)
                .join(&session)
                .join(file),
        })
    }
}

/// Reads the top-level `socket` key of a core's configuration file.
///
/// This is not a TOML parser: it looks at the lines before the first `[table]` header for `socket = "path"` (a basic
/// string with `\\` and `\"` escapes) or `socket = 'path'` (a literal string), with an optional trailing comment. A
/// file it cannot read that way gives `None`, which is what the core does with a broken file.
///
/// # Parameters
/// - `text`: the file's text.
///
/// # Returns
/// The path text, or `None` when the key is missing or not in a form this reads.
// TEST:endpoint[the_config_socket_key_is_read]
pub fn config_socket(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            // A table starts: the top-level keys are over.
            return None;
        }
        let Some(rest) = line.strip_prefix("socket") else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        return string_value(value.trim_start());
    }
    None
}

/// Reads one TOML string at the start of `text` and checks that only a comment follows it.
fn string_value(text: &str) -> Option<String> {
    let mut chars = text.chars();
    let quote = chars.next()?;
    let mut out = String::new();
    match quote {
        '\'' => {
            let mut closed = false;
            for c in chars.by_ref() {
                if c == '\'' {
                    closed = true;
                    break;
                }
                out.push(c);
            }
            if !closed {
                return None;
            }
        }
        '"' => {
            let mut closed = false;
            while let Some(c) = chars.next() {
                match c {
                    '"' => {
                        closed = true;
                        break;
                    }
                    '\\' => match chars.next()? {
                        '\\' => out.push('\\'),
                        '"' => out.push('"'),
                        // Any other escape is outside what this reads; a path with one is not a path to guess at.
                        _ => return None,
                    },
                    other => out.push(other),
                }
            }
            if !closed {
                return None;
            }
        }
        _ => return None,
    }
    let rest: String = chars.collect();
    let rest = rest.trim();
    (rest.is_empty() || rest.starts_with('#')).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A context with only a home folder, like a Mac login.
    fn mac() -> EndpointContext {
        EndpointContext {
            home: Some("/Users/ray".into()),
            uid: 501,
            ..EndpointContext::default()
        }
    }

    #[test]
    fn session_names_follow_herdr_core() {
        assert_eq!(session_name(None).unwrap(), "default");
        assert_eq!(session_name(Some("  ")).unwrap(), "default");
        assert_eq!(session_name(Some(" work ")).unwrap(), "work");
        for bad in [
            ".", "..", "a/b", "a\\b", "a:b", "a*b", "a?b", "a\"b", "a<b", "a>b", "a|b", "a\nb",
        ] {
            let error = session_name(Some(bad)).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Unsupported, "{bad:?}");
            assert_eq!(error.action, Some(ActionRequired::InvalidInput), "{bad:?}");
        }
    }

    #[test]
    fn the_rules_run_in_order() {
        // 5. A Mac login: the state folder.
        assert_eq!(
            mac().socket_with("default", None, false).unwrap(),
            PathBuf::from("/Users/ray/.local/state/herdr-core/default/default.sock")
        );
        // 5 with XDG_STATE_HOME.
        let mut ctx = mac();
        ctx.xdg_state_home = Some("/s".into());
        assert_eq!(
            ctx.socket_with("work", None, false).unwrap(),
            PathBuf::from("/s/herdr-core/work/work.sock")
        );
        // 4. No XDG_RUNTIME_DIR, but /run/user/<uid> is there.
        let mut ctx = mac();
        ctx.uid = 1000;
        assert_eq!(
            ctx.socket_with("default", None, true).unwrap(),
            PathBuf::from("/run/user/1000/herdr-core/default.sock")
        );
        // 3. XDG_RUNTIME_DIR wins over /run/user.
        ctx.xdg_runtime_dir = Some("/r".into());
        assert_eq!(
            ctx.socket_with("default", None, true).unwrap(),
            PathBuf::from("/r/herdr-core/default.sock")
        );
        // 2. The configuration key wins over the folders, and ignores the session.
        assert_eq!(
            ctx.socket_with("work", Some("/c/hc.sock"), true).unwrap(),
            PathBuf::from("/c/hc.sock")
        );
        // An empty key is skipped.
        assert_eq!(
            ctx.socket_with("default", Some(""), true).unwrap(),
            PathBuf::from("/r/herdr-core/default.sock")
        );
        // 1. HC_SOCKET wins over everything.
        ctx.socket_override = Some("/h/x.sock".into());
        assert_eq!(
            ctx.socket_with("work", Some("/c/hc.sock"), true).unwrap(),
            PathBuf::from("/h/x.sock")
        );
        // A bad session name is refused even when HC_SOCKET would not use it.
        assert!(ctx.socket_with("a/b", None, false).is_err());
        // HOME missing: herdr-core starts from `/`.
        let ctx = EndpointContext::default();
        assert_eq!(
            ctx.socket_with("default", None, false).unwrap(),
            PathBuf::from("/.local/state/herdr-core/default/default.sock")
        );
        assert_eq!(
            ctx.config_file(),
            PathBuf::from("/.config/herdr-core/config.toml")
        );
        assert_eq!(
            mac().config_file(),
            PathBuf::from("/Users/ray/.config/herdr-core/config.toml")
        );
    }

    #[test]
    fn the_config_socket_key_is_read() {
        assert_eq!(
            config_socket("socket = \"/a/b.sock\"\n").as_deref(),
            Some("/a/b.sock")
        );
        assert_eq!(
            config_socket("shell = [\"nu\"]\nsocket='/a b/c.sock' # mine\n").as_deref(),
            Some("/a b/c.sock")
        );
        assert_eq!(
            config_socket("socket = \"/a\\\\b\\\"c\"").as_deref(),
            Some("/a\\b\"c")
        );
        // Only the top level counts.
        assert_eq!(config_socket("[core]\nsocket = \"/a\"\n"), None);
        // Not a form this reads.
        assert_eq!(config_socket("socket = /a\n"), None);
        assert_eq!(config_socket("socket = \"/a\" extra\n"), None);
        assert_eq!(config_socket("socket = \"/a\\n\"\n"), None);
        assert_eq!(config_socket("socket = \"/a\n"), None);
        assert_eq!(config_socket("socketx = \"/a\"\n"), None);
        assert_eq!(config_socket(""), None);
    }

    /// A context with only a home folder, like a Mac login, for dogr-backend.
    fn mac_backend() -> EndpointContext {
        EndpointContext {
            names: EndpointNames::DOGR_BACKEND,
            ..mac()
        }
    }

    /// Each core family has its own folder and variables, and a backend kind finds its row.
    #[test]
    fn each_core_family_has_its_own_names() {
        assert_eq!(EndpointNames::HERDR_CORE.kind, BackendKind::Herdr);
        assert_eq!(EndpointNames::DOGR_BACKEND.kind, BackendKind::DogrBackend);
        assert_eq!(
            EndpointNames::of(BackendKind::Herdr),
            Some(&EndpointNames::HERDR_CORE)
        );
        assert_eq!(
            EndpointNames::of(BackendKind::DogrBackend),
            Some(&EndpointNames::DOGR_BACKEND)
        );
        // Rex has no session socket of this kind.
        assert_eq!(EndpointNames::of(BackendKind::Rex), None);
        assert_eq!(EndpointNames::DOGR_BACKEND.socket_variable, "DGRN_SOCKET");
        assert_eq!(EndpointNames::DOGR_BACKEND.session_variable, "DGRN_SESSION");
        // The default context is herdr-core's, so code that never names a family keeps its behaviour.
        assert_eq!(EndpointContext::default().names, EndpointNames::HERDR_CORE);
    }

    /// The same five rules run with dogr-backend's folder, and its own socket variable is the first one.
    #[test]
    fn the_rules_run_in_order_for_dogr_backend() {
        // 5. A Mac login: the state folder.
        assert_eq!(
            mac_backend().socket_with("default", None, false).unwrap(),
            PathBuf::from("/Users/ray/.local/state/dogr-backend/default/default.sock")
        );
        // 4 and 3: a runtime folder.
        let mut ctx = mac_backend();
        ctx.uid = 1000;
        assert_eq!(
            ctx.socket_with("work", None, true).unwrap(),
            PathBuf::from("/run/user/1000/dogr-backend/work.sock")
        );
        ctx.xdg_runtime_dir = Some("/r".into());
        assert_eq!(
            ctx.socket_with("work", None, true).unwrap(),
            PathBuf::from("/r/dogr-backend/work.sock")
        );
        // 2. The configuration key wins over the folders.
        assert_eq!(
            ctx.socket_with("work", Some("/c/d.sock"), true).unwrap(),
            PathBuf::from("/c/d.sock")
        );
        // 1. The socket variable wins over everything.
        ctx.socket_override = Some("/h/d.sock".into());
        assert_eq!(
            ctx.socket_with("work", Some("/c/d.sock"), true).unwrap(),
            PathBuf::from("/h/d.sock")
        );
        // The configuration file is under dogr-backend's own folder.
        assert_eq!(
            mac_backend().config_file(),
            PathBuf::from("/Users/ray/.config/dogr-backend/config.toml")
        );
    }
}
