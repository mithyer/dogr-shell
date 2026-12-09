//! The key vocabulary of the `keys` command, the same for every backend (design D30, question Q19).
//!
//! herdr-core's `hc keys` and Rex's `send-key` both read a name with modifiers joined by `+` (`ctrl+c`, `alt+x`,
//! `shift+left`). The library accepts the subset both can express, checks it before anything is sent, and writes each
//! backend its own form: herdr-core gets the canonical text back, Rex gets the key event its control API wants.
//! A name outside the subset (a physical key such as `[Slash]`, a lone key release) is refused, never guessed.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};

use crate::error::{ActionRequired, Error, ErrorKind};

/// The key itself, without modifiers.
// TEST:commands_model[keys_parse_and_print_in_one_canonical_form]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum KeyCode {
    /// A lower-case ASCII letter or a digit.
    Char(char),
    /// The space bar.
    Space,
    /// Return.
    Enter,
    /// Escape.
    Escape,
    /// Tab.
    Tab,
    /// Backspace.
    Backspace,
    /// Forward delete.
    Delete,
    /// Insert.
    Insert,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Arrow up.
    Up,
    /// Arrow down.
    Down,
    /// Arrow left.
    Left,
    /// Arrow right.
    Right,
    /// A function key, 1 to 12.
    F(u8),
}

/// One key press: a key and the modifiers held with it.
///
/// In JSON and on a command line it is one text such as `ctrl+c`, `enter` or `shift+f5`; the canonical spelling
/// lists modifiers in the order `ctrl`, `alt`, `shift` and writes lower case. Parsing is lenient about case, the
/// order of modifiers and a few aliases (`escape`, `return`, `pgup`, `page_up`), printing is not.
// TEST:commands_model[keys_parse_and_print_in_one_canonical_form, keys_outside_the_subset_are_refused, a_key_becomes_the_rex_key_event]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    /// The key.
    pub code: KeyCode,
    /// Control is held.
    pub ctrl: bool,
    /// Alt (Option on a Mac) is held.
    pub alt: bool,
    /// Shift is held.
    pub shift: bool,
}

/// An error for a key name that is not usable; nothing was sent.
fn bad_key(text: &str) -> Error {
    Error::new(
        ErrorKind::Protocol,
        format!("not a key the library can send on every backend: {text:?}"),
    )
    .with_action(ActionRequired::InvalidInput)
}

impl Key {
    /// A key with no modifier.
    ///
    /// * `code` - the key.
    pub fn plain(code: KeyCode) -> Key {
        Key {
            code,
            ctrl: false,
            alt: false,
            shift: false,
        }
    }

    /// The key event that a Rex block takes through `block.event` (and `client.key`).
    ///
    /// Rex names the physical key after its W3C code in snake case (`key_c`, `arrow_up`) and wants the text the key
    /// would type next to it. The text is empty when control or alt is held, as a real keyboard does.
    ///
    /// Returns the `key` payload with `action` set to `press`; a press alone is enough for a terminal program.
    pub fn rex_event(&self) -> Value {
        let (name, text, codepoint): (String, String, u32) = match self.code {
            KeyCode::Char(c) if c.is_ascii_digit() => {
                (format!("digit_{c}"), c.to_string(), c as u32)
            }
            KeyCode::Char(c) => (
                format!("key_{c}"),
                if self.shift {
                    c.to_ascii_uppercase().to_string()
                } else {
                    c.to_string()
                },
                c as u32,
            ),
            KeyCode::Space => ("space".into(), " ".into(), 32),
            KeyCode::Enter => ("enter".into(), "\r".into(), 13),
            KeyCode::Escape => ("escape".into(), String::new(), 27),
            KeyCode::Tab => ("tab".into(), "\t".into(), 9),
            KeyCode::Backspace => ("backspace".into(), String::new(), 127),
            KeyCode::Delete => ("delete".into(), String::new(), 0),
            KeyCode::Insert => ("insert".into(), String::new(), 0),
            KeyCode::Home => ("home".into(), String::new(), 0),
            KeyCode::End => ("end".into(), String::new(), 0),
            KeyCode::PageUp => ("page_up".into(), String::new(), 0),
            KeyCode::PageDown => ("page_down".into(), String::new(), 0),
            KeyCode::Up => ("arrow_up".into(), String::new(), 0),
            KeyCode::Down => ("arrow_down".into(), String::new(), 0),
            KeyCode::Left => ("arrow_left".into(), String::new(), 0),
            KeyCode::Right => ("arrow_right".into(), String::new(), 0),
            KeyCode::F(n) => (format!("f{n}"), String::new(), 0),
        };
        // Rex lists modifiers in the order shift, ctrl, alt.
        let mut mods = Vec::new();
        if self.shift {
            mods.push("shift");
        }
        if self.ctrl {
            mods.push("ctrl");
        }
        if self.alt {
            mods.push("alt");
        }
        let text = if self.ctrl || self.alt {
            String::new()
        } else {
            text
        };
        json!({
            "key": name,
            "mods": mods.join("+"),
            "consumed_mods": if self.shift && text.chars().any(char::is_alphabetic) { "shift" } else { "" },
            "text": text,
            "unshifted_codepoint": codepoint,
            "composing": false,
            "action": "press",
        })
    }
}

impl fmt::Display for Key {
    /// Writes the canonical text: modifiers in the order `ctrl`, `alt`, `shift`, then the key name in lower case.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ctrl {
            f.write_str("ctrl+")?;
        }
        if self.alt {
            f.write_str("alt+")?;
        }
        if self.shift {
            f.write_str("shift+")?;
        }
        match self.code {
            KeyCode::Char(c) => write!(f, "{c}"),
            KeyCode::Space => f.write_str("space"),
            KeyCode::Enter => f.write_str("enter"),
            KeyCode::Escape => f.write_str("esc"),
            KeyCode::Tab => f.write_str("tab"),
            KeyCode::Backspace => f.write_str("backspace"),
            KeyCode::Delete => f.write_str("delete"),
            KeyCode::Insert => f.write_str("insert"),
            KeyCode::Home => f.write_str("home"),
            KeyCode::End => f.write_str("end"),
            KeyCode::PageUp => f.write_str("pageup"),
            KeyCode::PageDown => f.write_str("pagedown"),
            KeyCode::Up => f.write_str("up"),
            KeyCode::Down => f.write_str("down"),
            KeyCode::Left => f.write_str("left"),
            KeyCode::Right => f.write_str("right"),
            KeyCode::F(n) => write!(f, "f{n}"),
        }
    }
}

impl FromStr for Key {
    type Err = Error;

    /// Reads `ctrl+c`, `enter`, `shift+left`, `f5` and the like.
    ///
    /// # Errors
    /// `Protocol` with `InvalidInput` for an empty text, an unknown modifier or key, a repeated modifier, or a name
    /// outside the common subset.
    fn from_str(text: &str) -> Result<Key, Error> {
        let lower = text.trim().to_ascii_lowercase();
        let mut parts: Vec<&str> = lower.split('+').collect();
        // A lone plus sign is the key `+`, which is outside the subset; `ctrl+` has an empty key.
        let name = parts
            .pop()
            .filter(|n| !n.is_empty())
            .ok_or_else(|| bad_key(text))?;
        let mut key = Key::plain(KeyCode::Space);
        let (mut ctrl, mut alt, mut shift) = (false, false, false);
        for modifier in parts {
            let slot = match modifier {
                "ctrl" | "control" => &mut ctrl,
                "alt" | "option" => &mut alt,
                "shift" => &mut shift,
                _ => return Err(bad_key(text)),
            };
            if *slot {
                return Err(bad_key(text));
            }
            *slot = true;
        }
        key.ctrl = ctrl;
        key.alt = alt;
        key.shift = shift;
        key.code = match name {
            "space" => KeyCode::Space,
            "enter" | "return" => KeyCode::Enter,
            "esc" | "escape" => KeyCode::Escape,
            "tab" => KeyCode::Tab,
            "backspace" => KeyCode::Backspace,
            "delete" | "del" => KeyCode::Delete,
            "insert" | "ins" => KeyCode::Insert,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" | "page_up" | "pgup" => KeyCode::PageUp,
            "pagedown" | "page_down" | "pgdn" => KeyCode::PageDown,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            other => {
                let mut chars = other.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) if c.is_ascii_lowercase() || c.is_ascii_digit() => {
                        KeyCode::Char(c)
                    }
                    (Some('f'), Some(_)) => match other[1..].parse::<u8>() {
                        Ok(n) if (1..=12).contains(&n) => KeyCode::F(n),
                        _ => return Err(bad_key(text)),
                    },
                    _ => return Err(bad_key(text)),
                }
            }
        };
        Ok(key)
    }
}

impl Serialize for Key {
    /// Writes the canonical text.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Key {
    /// Reads the text form; an unusable name is a deserialization error.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Key, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}
