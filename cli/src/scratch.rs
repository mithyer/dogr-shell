//! `dgrs scratch`: scratch backends that outlive the command that started them (design D30, safety).
//!
//! The terminal commands change things, so a person who wants to try them needs a backend that is not their own.
//! `scratch start` makes one the way the benchmark does (see [`crate::instance`]), but keeps it running until
//! `scratch stop`. The rules are those of the instance module: the program is named, never found on `PATH`; the
//! environment is built from a clean map; only the processes the instance started are signalled; and only a folder
//! named `/tmp/dgr-s<pid>-<kind>` is ever removed.
//!
//! Unix only.
#![cfg(unix)]

use std::path::Path;

use dogr_shell::Error;
use serde_json::{Value, json};

use crate::bench::BackendChoice;
use crate::instance::{HC_VARIABLE, Kept, Life, REX_VARIABLE, Scratch, resolve_program};
use crate::live::SshFlags;
use crate::saved::{self, Saved, SavedConnection};

/// The schema name of every `scratch` output.
pub const SCHEMA: &str = "dgr.scratch/1";

/// What `scratch start` did.
#[derive(Debug, Clone)]
pub struct Started {
    /// The instance that now runs.
    pub kept: Kept,
    /// The name of the saved connection that points at it, when `--use` asked for one.
    pub connection: Option<String>,
}

/// What `scratch stop` did.
#[derive(Debug, Clone)]
pub struct Stopped {
    /// The instance that was stopped.
    pub kept: Kept,
    /// The saved connections that pointed at it and were forgotten.
    pub forgotten: Vec<String>,
    /// The processes of the instance that are still running (empty is the good answer).
    pub left: Vec<u32>,
}

/// Checks that the program flag matches the selected scratch backend, so passing `--rex-program` for `herdr` or
/// `--hc` for `rex` is refused with status 2 instead of silently ignored.
///
/// * `backend` - the scratch backend requested.
/// * `hc` - the `--hc` program, when it was supplied.
/// * `rex_program` - the `--rex-program` program, when it was supplied.
///
/// Returns an invalid-input error when the wrong backend's program flag was passed.
// TEST:cli_preflight[scratch_start_rejects_program_flag_for_the_other_backend]
pub fn check_program_flags(
    backend: BackendChoice,
    hc: Option<&Path>,
    rex_program: Option<&Path>,
) -> Result<(), Error> {
    match backend {
        BackendChoice::Herdr if rex_program.is_some() => Err(Error::new(
            dogr_shell::ErrorKind::Unsupported,
            "--rex-program belongs to `scratch start rex`; use --hc for herdr",
        )
        .with_action(dogr_shell::ActionRequired::InvalidInput)),
        BackendChoice::Rex if hc.is_some() => Err(Error::new(
            dogr_shell::ErrorKind::Unsupported,
            "--hc belongs to `scratch start herdr`; use --rex-program for rex",
        )
        .with_action(dogr_shell::ActionRequired::InvalidInput)),
        _ => Ok(()),
    }
}

/// Starts a scratch backend that stays until `scratch stop`.
///
/// * `backend` - which backend to start.
/// * `hc` - the `hc` program of a scratch herdr-core (else the environment variable `DOGR_SHELL_HC`).
/// * `rex_program` - the program of a scratch Rex server (else the environment variable `DOGR_SHELL_REX`).
/// * `use_name` - when given, a connection of this name is saved for the instance (writes allowed: it is a scratch
///   backend) and made the current one.
/// * `config_dir` - the folder of the saved files; needed only with `use_name`.
///
/// Returns the instance, or an error. A name that is not valid, or a missing program, fails before anything is
/// started; when the saved file cannot be written afterwards the instance is stopped again, so a failed command leaves
/// nothing running.
// TEST:live_scratch[a_kept_core_outlives_its_starter_and_is_stopped_by_name, a_kept_rex_outlives_its_starter_and_is_stopped_by_name]
pub fn start(
    backend: BackendChoice,
    hc: Option<&Path>,
    rex_program: Option<&Path>,
    use_name: Option<&str>,
    config_dir: Option<&Path>,
) -> Result<Started, Error> {
    // Everything that can be wrong with the request is checked before a process is started.
    check_program_flags(backend, hc, rex_program)?;
    if let Some(name) = use_name {
        saved::check_name(name)?;
    }
    let program = match backend {
        BackendChoice::Herdr => resolve_program(hc, HC_VARIABLE, "hc")?,
        BackendChoice::Rex => resolve_program(rex_program, REX_VARIABLE, "rex")?,
    };
    let mut scratch = match backend {
        BackendChoice::Herdr => Scratch::start_herdr_for(&program, Life::Kept)?,
        BackendChoice::Rex => Scratch::start_rex_for(&program, Life::Kept)?,
    };
    let kept = scratch.keep()?;
    let Some(name) = use_name else {
        return Ok(Started {
            kept,
            connection: None,
        });
    };
    // The instance runs now: whatever fails from here on stops it again.
    match save_connection(&kept, name, config_dir) {
        Ok(()) => Ok(Started {
            kept,
            connection: Some(name.to_owned()),
        }),
        Err(error) => {
            let _ = kept.stop();
            Err(error)
        }
    }
}

/// Saves a write-enabled connection to a kept instance and makes it current.
///
/// * `kept` - the instance.
/// * `name` - the name of the connection.
/// * `config_dir` - the folder of the saved files.
fn save_connection(kept: &Kept, name: &str, config_dir: Option<&Path>) -> Result<(), Error> {
    let dir = config_dir.ok_or_else(|| {
        Error::new(
            dogr_shell::ErrorKind::Unsupported,
            "no place for saved connections: set DGRS_CONFIG_DIR or HOME",
        )
        .with_action(dogr_shell::ActionRequired::InvalidInput)
    })?;
    let mut saved = Saved::load(dir)?;
    // A scratch instance is reached by its exact path: no session name or runtime folder finds it.
    let connection = if kept.kind == "herdr" {
        SavedConnection::to_socket(&kept.socket, true)?
    } else {
        let path = kept.socket.to_string_lossy().into_owned();
        SavedConnection::from_flags(None, Some(Some(path.as_str())), &SshFlags::default(), true)?
    };
    saved.save(name, connection)?;
    saved.store(dir)
}

/// Stops a kept scratch backend and removes its folder.
///
/// * `id` - the instance to stop; `None` takes the only one there is.
/// * `config_dir` - the folder of the saved files, when there is one: saved connections that point at the instance are
///   forgotten, because they cannot be used again.
///
/// Returns what was stopped. When a process of the instance is still running afterwards, `left` names it and the
/// folder stays, so that the next `stop` can try again.
// TEST:live_scratch[a_kept_core_outlives_its_starter_and_is_stopped_by_name, a_kept_rex_outlives_its_starter_and_is_stopped_by_name]
pub fn stop(id: Option<&str>, config_dir: Option<&Path>) -> Result<Stopped, Error> {
    let kept = Kept::find(id)?;
    let left = kept.stop()?;
    let mut forgotten = Vec::new();
    // A saved connection that points at a folder that is gone is only a trap: forget it. A failure here is not worth
    // failing the stop for, since the instance is already gone.
    if let Some(dir) = config_dir
        && let Ok(mut saved) = Saved::load(dir)
    {
        let address = kept.socket.to_string_lossy().into_owned();
        let names: Vec<String> = saved
            .connections
            .iter()
            .filter(|(_, connection)| connection.address == address)
            .map(|(name, _)| name.clone())
            .collect();
        for name in &names {
            let _ = saved.forget(name);
        }
        if !names.is_empty() && saved.store(dir).is_ok() {
            forgotten = names;
        }
    }
    Ok(Stopped {
        kept,
        forgotten,
        left,
    })
}

/// The kept instances and whether each one answers.
///
/// Returns them, the oldest first.
pub fn list() -> Vec<(Kept, bool)> {
    Kept::list()
        .into_iter()
        .map(|kept| {
            let running = kept.running();
            (kept, running)
        })
        .collect()
}

/// The facts of one instance as JSON.
///
/// * `kept` - the instance.
fn instance_value(kept: &Kept) -> Value {
    json!({
        "id": kept.id,
        "kind": kept.kind,
        "root": kept.root,
        "socket": kept.socket,
        "created": kept.created,
    })
}

/// The answer of `scratch start` as JSON.
///
/// * `started` - what was started.
pub fn started_value(started: &Started) -> Value {
    let mut value = instance_value(&started.kept);
    value["schema"] = json!(SCHEMA);
    value["connection"] = json!(started.connection);
    value
}

/// The answer of `scratch start` for a person: what runs, how to use it and how to end it.
///
/// * `started` - what was started.
///
/// Returns text that ends with a newline.
pub fn started_table(started: &Started) -> String {
    let kept = &started.kept;
    // herdr-core finds its socket by its own rules, so a scratch core at an exact path is named the way `hc` is: with
    // `HC_SOCKET`. A Rex server takes its path in the flag.
    let how = if kept.kind == "herdr" {
        format!("HC_SOCKET={} dgrs shell --herdr", kept.socket.display())
    } else {
        format!("dgrs shell --rex={}", kept.socket.display())
    };
    let name = if kept.kind == "herdr" {
        "herdr-core"
    } else {
        "Rex"
    };
    let mut text = format!(
        "started a scratch {name}: {}\n  address  {}\n",
        kept.id,
        kept.socket.display()
    );
    match &started.connection {
        Some(connection) => text.push_str(&format!(
            "  saved as `{connection}` (current, changes allowed): `dgrs shell ls`, `dgrs shell run`, ...\n"
        )),
        None => text.push_str(&format!("  use it    {how} ls\n")),
    }
    text.push_str(&format!("  stop it   dgrs scratch stop {}\n", kept.id));
    text
}

/// The answer of `scratch list` as JSON.
///
/// * `instances` - the kept instances and whether each one answers.
pub fn list_value(instances: &[(Kept, bool)]) -> Value {
    let list: Vec<Value> = instances
        .iter()
        .map(|(kept, running)| {
            let mut value = instance_value(kept);
            value["running"] = json!(running);
            value
        })
        .collect();
    json!({ "schema": SCHEMA, "instances": list })
}

/// The answer of `scratch list` for a person: one line each.
///
/// * `instances` - the kept instances and whether each one answers.
///
/// Returns text that ends with a newline (`no scratch instances` when there are none).
pub fn list_table(instances: &[(Kept, bool)]) -> String {
    if instances.is_empty() {
        return "no scratch instances\n".to_owned();
    }
    let mut text = String::new();
    for (kept, running) in instances {
        text.push_str(&format!(
            "{:<12} {:<6} {:<8} {}\n",
            kept.id,
            kept.kind,
            if *running { "running" } else { "silent" },
            kept.socket.display()
        ));
    }
    text
}

/// The answer of `scratch stop` as JSON.
///
/// * `stopped` - what was stopped.
pub fn stopped_value(stopped: &Stopped) -> Value {
    json!({
        "schema": SCHEMA,
        "stopped": stopped.kept.id,
        "forgotten": stopped.forgotten,
        "left": stopped.left,
    })
}

/// The answer of `scratch stop` for a person.
///
/// * `stopped` - what was stopped.
///
/// Returns text that ends with a newline.
pub fn stopped_table(stopped: &Stopped) -> String {
    let mut text = format!("stopped {}\n", stopped.kept.id);
    for name in &stopped.forgotten {
        text.push_str(&format!("  forgot the saved connection `{name}`\n"));
    }
    if !stopped.left.is_empty() {
        let pids: Vec<String> = stopped.left.iter().map(u32::to_string).collect();
        text.push_str(&format!(
            "  still running: {} (the folder stays; run the command again)\n",
            pids.join(", ")
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A made-up instance for the text tests.
    fn sample(kind: &str) -> Kept {
        Kept {
            schema: crate::instance::KEPT_SCHEMA.to_owned(),
            id: format!("s7-{}", if kind == "herdr" { "hc" } else { "rex" }),
            kind: kind.to_owned(),
            root: PathBuf::from("/tmp/dgr-s7-hc"),
            program: PathBuf::new(),
            session: None,
            pid: None,
            server_pids: Vec::new(),
            socket: PathBuf::from("/tmp/dgr-s7-hc/state/x.sock"),
            created: 1,
        }
    }

    /// The text tells a person how to use the instance and how to end it, and the JSON names the connection.
    // TEST:scratch[the_start_text_shows_how_to_use_and_stop_it]
    #[test]
    fn the_start_text_shows_how_to_use_and_stop_it() {
        let started = Started {
            kept: sample("herdr"),
            connection: None,
        };
        let text = started_table(&started);
        assert!(text.contains("HC_SOCKET=/tmp/dgr-s7-hc/state/x.sock dgrs shell --herdr ls"));
        assert!(text.contains("dgrs scratch stop s7-hc"));
        assert_eq!(started_value(&started)["connection"], Value::Null);

        let started = Started {
            kept: sample("rex"),
            connection: Some("lab".to_owned()),
        };
        let text = started_table(&started);
        assert!(text.contains("saved as `lab`"));
        assert!(!text.contains("--rex"));
        let value = started_value(&started);
        assert_eq!(value["schema"], SCHEMA);
        assert_eq!(value["connection"], "lab");
        assert_eq!(value["kind"], "rex");
    }

    /// The list and the stop answer say what is there, what was forgotten and what is left.
    // TEST:scratch[the_list_and_stop_text_say_what_is_there]
    #[test]
    fn the_list_and_stop_text_say_what_is_there() {
        assert_eq!(list_table(&[]), "no scratch instances\n");
        let instances = vec![(sample("herdr"), true), (sample("rex"), false)];
        let text = list_table(&instances);
        assert!(text.contains("running") && text.contains("silent"));
        let value = list_value(&instances);
        assert_eq!(value["instances"][1]["running"], false);

        let stopped = Stopped {
            kept: sample("herdr"),
            forgotten: vec!["lab".to_owned()],
            left: vec![42],
        };
        let text = stopped_table(&stopped);
        assert!(text.contains("forgot the saved connection `lab`"));
        assert!(text.contains("still running: 42"));
        assert_eq!(stopped_value(&stopped)["left"][0], 42);
    }

    /// A name that cannot be saved fails before anything is started, and a missing program names the variable.
    // TEST:scratch[a_bad_request_fails_before_anything_starts]
    #[test]
    fn a_bad_request_fails_before_anything_starts() {
        let bad = start(BackendChoice::Herdr, None, None, Some("bad name!"), None).unwrap_err();
        assert!(bad.to_string().contains("name"), "{bad}");
        // No program is named (a flag would be needed, or the variable): nothing is found by itself.
        let missing = start(
            BackendChoice::Rex,
            None,
            Some(Path::new("relative/rex")),
            None,
            None,
        )
        .unwrap_err();
        assert!(missing.to_string().contains("absolute"), "{missing}");
    }
}
