//! herdr-core's answers to the terminal commands (design D30): `terminal.kill`, `.rm`, `.label`, `.keep`, `.send`,
//! `.keys`, `.interrupt` and `.read` on one [`HerdrLive`], and the list of terminals read from the world.

use std::time::Duration;

use serde_json::{Value, json};

use crate::cancel::CallOptions;
use crate::commands::{
    CommandName, Key, ReadKind, ReadOutput, ReadScope, TerminalEntry, Terminals, first_world,
    foreign,
};
use crate::error::Error;
use crate::live::Terminal;
use crate::model::{BackendInfo, MachineId, PaneId, ScopedMachineId};

use super::live::HerdrLive;
use super::services::{invalid, label_object, require, with_default};
use super::watch::{Watch, WatchConfig};

/// How long `send`, `keys` and `interrupt` may take when the caller names no deadline: the core holds the text or
/// the keys back until the terminal has been quiet for about 3 seconds (longer while a person is typing a draft),
/// and `interrupt` watches the program for up to 10 seconds, so the connection's usual 10 seconds is too short.
const TALK_TIMEOUT: Duration = Duration::from_secs(30);

/// The text prefix of a herdr-core address.
const PREFIX: &str = "herdr:";

impl HerdrLive {
    /// The core's own address of a terminal (`t7`, or `name/t7` on another machine), which every call takes.
    ///
    /// * `terminal` - the terminal.
    ///
    /// # Errors
    /// `Unsupported` for a terminal of the other backend.
    fn pane<'a>(&self, terminal: &'a Terminal) -> Result<&'a PaneId, Error> {
        match terminal {
            Terminal::Herdr(pane) => Ok(pane),
            _ => Err(foreign("herdr-core")),
        }
    }

    /// Calls a method that takes only the terminal, and ignores the answer.
    ///
    /// * `method` - the method; the call fails with `Unsupported` when the core does not list it.
    /// * `terminal` - the terminal.
    /// * `extra` - more parameters (an object), or `Null`.
    /// * `call` - deadline and cancellation; the call is a changing one.
    fn call_on(
        &self,
        method: &str,
        terminal: &Terminal,
        extra: Value,
        call: CallOptions,
    ) -> Result<(), Error> {
        let pane = self.pane(terminal)?;
        require(self.connection(), method)?;
        let mut params = json!({ "terminal": pane.0.native });
        if let Value::Object(more) = extra {
            for (key, value) in more {
                params[key] = value;
            }
        }
        self.connection()
            .call(method, params, call.mutating())
            .map(|_| ())
    }
}

impl Terminals for HerdrLive {
    fn info(&self) -> BackendInfo {
        self.connection().info()
    }

    fn supports(&self, command: CommandName) -> bool {
        let method = match command {
            // Both read the world, which every core can give.
            CommandName::Ls | CommandName::Get => return true,
            CommandName::Run => "terminal.run",
            CommandName::Kill => "terminal.kill",
            CommandName::Rm => "terminal.rm",
            CommandName::Label => "terminal.label",
            CommandName::Keep => "terminal.keep",
            CommandName::Send => "terminal.send",
            CommandName::Keys => "terminal.keys",
            CommandName::Interrupt => "terminal.interrupt",
            CommandName::Read => "terminal.read",
        };
        self.connection().has_method(method)
    }

    // TEST:commands_herdr[a_terminal_address_is_read_from_text]
    fn terminal(&self, text: &str) -> Result<Terminal, Error> {
        let address = text.strip_prefix(PREFIX).unwrap_or(text);
        // Another backend's prefix, or an address that is not one: the core would answer with a vague "no such
        // terminal", so refuse here with a clear text.
        if address.is_empty()
            || address.starts_with("rex:")
            || address.contains(char::is_whitespace)
        {
            return Err(invalid(&format!(
                "not a herdr-core terminal address: {text:?}"
            )));
        }
        // `name/t7` names a terminal on another machine; a bare `t7` is on the core's own machine.
        let machine = match address.split_once('/') {
            None => self.host().clone(),
            Some((name, _)) => {
                ScopedMachineId::new(self.connection_id().clone(), MachineId::new(name))
            }
        };
        Ok(Terminal::Herdr(PaneId::new(machine, address)))
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
    fn list(&self, call: CallOptions) -> Result<Vec<TerminalEntry>, Error> {
        // One look at the world: start a watch, take its first world, drop it again.
        let watch = Watch::start(
            self.connection(),
            WatchConfig::new(self.connection_id().clone(), 1),
        )?;
        let world = first_world(&watch, &call)?;
        Ok(world
            .panes()
            .map(|pane| TerminalEntry::new(Terminal::Herdr(pane.id.clone()), pane.clone()))
            .collect())
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
    fn get(&self, terminal: &Terminal, call: CallOptions) -> Result<TerminalEntry, Error> {
        let wanted = self.pane(terminal)?;
        // Only the core's own address matters: the machine of a terminal read from text is a best guess.
        self.list(call)?
            .into_iter()
            .find(|entry| matches!(&entry.address, Terminal::Herdr(p) if p.0.native == wanted.0.native))
            .ok_or_else(|| {
                Error::new(
                    crate::error::ErrorKind::NotFound,
                    format!("no terminal {terminal}"),
                )
            })
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
    fn kill(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error> {
        self.call_on("terminal.kill", terminal, Value::Null, call)
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
    fn rm(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error> {
        self.call_on("terminal.rm", terminal, Value::Null, call)
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core, a_label_command_without_labels_is_refused]
    fn label(
        &self,
        terminal: &Terminal,
        labels: &[(String, String)],
        call: CallOptions,
    ) -> Result<(), Error> {
        if labels.is_empty() {
            return Err(invalid("at least one label is needed"));
        }
        self.call_on(
            "terminal.label",
            terminal,
            json!({ "labels": label_object(labels) }),
            call,
        )
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
    fn keep(&self, terminal: &Terminal, keep: bool, call: CallOptions) -> Result<(), Error> {
        self.call_on("terminal.keep", terminal, json!({ "keep": keep }), call)
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core, send_without_submit_is_unsupported]
    fn send(
        &self,
        terminal: &Terminal,
        text: &str,
        submit: bool,
        call: CallOptions,
    ) -> Result<(), Error> {
        // The core's `send` is "paste, then press Enter"; it has no call that pastes alone.
        if !submit {
            self.pane(terminal)?;
            return Err(Error::new(
                crate::error::ErrorKind::Unsupported,
                "herdr-core always presses Enter after send; use `keys` to type without it",
            ));
        }
        self.call_on(
            "terminal.send",
            terminal,
            json!({ "text": text }),
            with_default(call, TALK_TIMEOUT),
        )
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core, a_keys_command_without_keys_is_refused]
    fn keys(&self, terminal: &Terminal, keys: &[Key], call: CallOptions) -> Result<(), Error> {
        if keys.is_empty() {
            return Err(invalid("at least one key is needed"));
        }
        // The canonical text of a key is what `hc keys` reads (`ctrl+c`, `esc`, `f5`).
        let names: Vec<String> = keys.iter().map(Key::to_string).collect();
        self.call_on(
            "terminal.keys",
            terminal,
            json!({ "keys": names }),
            with_default(call, TALK_TIMEOUT),
        )
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core]
    fn interrupt(&self, terminal: &Terminal, call: CallOptions) -> Result<(), Error> {
        self.call_on(
            "terminal.interrupt",
            terminal,
            Value::Null,
            with_default(call, TALK_TIMEOUT),
        )
    }

    // TEST:commands_herdr[every_command_is_answered_by_the_fake_core, read_asks_for_lines_and_refuses_the_whole_scrollback]
    fn read(
        &self,
        terminal: &Terminal,
        scope: ReadScope,
        call: CallOptions,
    ) -> Result<ReadOutput, Error> {
        let pane = self.pane(terminal)?;
        let lines = match scope {
            ReadScope::Default => 0,
            ReadScope::Lines(lines) => lines,
            // The core counts history in lines and has no call for "all of it": the owner chose not to fake one
            // (design D32 (1)).
            _ => {
                return Err(Error::new(
                    crate::error::ErrorKind::Unsupported,
                    "herdr-core reads the screen and a number of history lines (`--lines N`); \
                     the whole scrollback is a Rex call",
                ));
            }
        };
        require(self.connection(), "terminal.read")?;
        let reply = self.connection().call(
            "terminal.read",
            json!({ "terminal": pane.0.native, "lines": lines }),
            call,
        )?;
        let text = reply["text"].as_str().ok_or_else(|| {
            Error::new(
                crate::error::ErrorKind::Protocol,
                "terminal.read answered without text",
            )
        })?;
        // `how` says how the core got the text: the screen alone (also when history was asked for but a busy
        // full-screen program cannot be scrolled), history above the screen, or a full-screen program read by
        // scrolling it.
        let kind = match reply["how"].as_str() {
            Some("screen") => ReadKind::Screen,
            Some("history" | "stitched") => ReadKind::History,
            _ if lines == 0 => ReadKind::Screen,
            _ => ReadKind::History,
        };
        Ok(ReadOutput {
            text: text.to_owned(),
            kind,
            complete: reply["complete"].as_bool().unwrap_or(true),
            note: reply["why"].as_str().map(str::to_owned),
        })
    }
}
