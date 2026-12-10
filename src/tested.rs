//! The backend versions this release of the library was built and tested against (design D50).
//!
//! These numbers answer "what was this tried with?", not "what may run?". Whether a backend can be used is decided at
//! connection time from what it reports (its protocol generation or revision and the methods it has, see
//! [`crate::BackendInfo::capabilities`]); an older or newer version only gets a [`Relation`] a person can read.
//! The library never refuses a backend because of the version text.

use serde::{Deserialize, Serialize};

use crate::model::{BackendInfo, BackendKind};

/// The version of this library, as written in its `Cargo.toml`.
pub const LIBRARY_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The API revision of Rex this library says in its hello. The Rex adapter's own constant must equal it
/// (`rex::API_REVISION`, checked by a test), so there is one number to read when the adapter is not compiled in.
pub const REX_API_REVISION: u32 = 31;

/// One backend and the version the library was tested against.
///
/// The struct is `non_exhaustive`: more facts may join, so a consumer reads fields and never builds one.
// TEST:tested[the_table_names_every_kind_once, the_rex_revision_is_the_adapter_revision]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Tested {
    /// The backend.
    pub kind: BackendKind,
    /// The version the library was tested with, written as the backend writes it (`0.1.23`, `1.0.1`).
    pub version: &'static str,
    /// The protocol generation the backend had (herdr-core), when it has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<u32>,
    /// The protocol revision the library speaks (Rex's API revision), when the backend has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u32>,
}

/// Every backend and the version it was tested with, in the order they are shown.
// TEST:tested[the_table_names_every_kind_once]
pub const TESTED: [Tested; 2] = [
    Tested {
        kind: BackendKind::Herdr,
        version: "0.1.23",
        generation: Some(1),
        revision: None,
    },
    Tested {
        kind: BackendKind::Rex,
        version: "1.0.1",
        generation: None,
        revision: Some(REX_API_REVISION),
    },
];

/// How a running backend's version stands against the tested one.
///
/// The enum is `non_exhaustive`: more members may join, so a consumer keeps a catch-all arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Relation {
    /// The same three numbers.
    Same,
    /// A higher version than the tested one: it may work, it was not tried.
    Newer,
    /// A lower version than the tested one: it may lack what the library uses.
    Older,
    /// One of the two texts holds no version number, so they cannot be compared.
    Unknown,
}

impl Relation {
    /// The name as it is written in JSON and on a command line: `same`, `newer`, `older` or `unknown`.
    pub fn as_str(self) -> &'static str {
        match self {
            Relation::Same => "same",
            Relation::Newer => "newer",
            Relation::Older => "older",
            Relation::Unknown => "unknown",
        }
    }
}

/// Finds what the library was tested with for a kind of backend.
///
/// * `kind` - the kind of backend.
///
/// Returns the entry, or `None` for a kind that this release does not list.
// TEST:tested[the_table_names_every_kind_once]
pub fn tested_for(kind: BackendKind) -> Option<&'static Tested> {
    TESTED.iter().find(|entry| entry.kind == kind)
}

/// Compares two version texts by their first three numbers.
///
/// A leading word such as `hc ` or a `v` is skipped, and a suffix after the third number (`-rc1`) is ignored, so
/// `hc 0.1.23` and `0.1.23-rc1` both count as `0.1.23`. A missing number counts as 0 when at least one number is
/// there.
///
/// * `running` - the version of the backend that answered.
/// * `tested` - the version the library was tested with.
///
/// Returns how `running` stands against `tested`, or [`Relation::Unknown`] when either text has no number at all.
// TEST:tested[versions_are_compared_by_their_first_three_numbers]
pub fn relation(running: &str, tested: &str) -> Relation {
    match (numbers(running), numbers(tested)) {
        (Some(a), Some(b)) => match a.cmp(&b) {
            std::cmp::Ordering::Equal => Relation::Same,
            std::cmp::Ordering::Greater => Relation::Newer,
            std::cmp::Ordering::Less => Relation::Older,
        },
        _ => Relation::Unknown,
    }
}

/// The first three numbers of a version text.
///
/// Returns `None` when the text holds no number at all (a version such as `unknown`).
fn numbers(text: &str) -> Option<(u64, u64, u64)> {
    // The version starts at the first digit: `hc 0.1.23` and `v1.0.1` both lose their prefix.
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let mut parts = text[start..].split(['.', '-', '+', ' ']).map(|part| {
        // `1rc1` is a part whose digits are the number; a part with no leading digits (`rc1`) counts as 0.
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u64>().ok()
    });
    let mut next = || parts.next().flatten().unwrap_or(0);
    Some((next(), next(), next()))
}

impl Tested {
    /// How a connected backend's version stands against this entry.
    ///
    /// * `info` - what the backend said about itself during the handshake.
    ///
    /// Returns [`Relation::Unknown`] when `info` is of another kind than this entry (a caller that mixes them up learns
    /// nothing wrong) or the version has no number.
    // TEST:tested[a_running_version_is_compared_with_its_own_kind]
    pub fn relation_to(&self, info: &BackendInfo) -> Relation {
        if info.kind != self.kind {
            return Relation::Unknown;
        }
        relation(&info.version, self.version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every listed kind appears once, and a lookup finds each of them.
    #[test]
    fn the_table_names_every_kind_once() {
        let kinds: Vec<_> = TESTED.iter().map(|entry| entry.kind).collect();
        assert_eq!(kinds, [BackendKind::Herdr, BackendKind::Rex]);
        for entry in &TESTED {
            assert_eq!(tested_for(entry.kind), Some(entry));
        }
    }

    /// The number in the table is the one the Rex adapter says in its hello.
    #[cfg(feature = "rex")]
    #[test]
    fn the_rex_revision_is_the_adapter_revision() {
        assert_eq!(REX_API_REVISION, crate::rex::API_REVISION);
    }

    /// Prefixes and suffixes are ignored, a short version is padded with zeros, and a text with no number is unknown.
    #[test]
    fn versions_are_compared_by_their_first_three_numbers() {
        assert_eq!(relation("0.1.23", "0.1.23"), Relation::Same);
        assert_eq!(relation("hc 0.1.23", "0.1.23"), Relation::Same);
        assert_eq!(relation("v1.0.1", "1.0.1"), Relation::Same);
        assert_eq!(relation("0.1.24-rc1", "0.1.23"), Relation::Newer);
        assert_eq!(relation("0.1.22", "0.1.23"), Relation::Older);
        // Numbers are compared as numbers, not as text: 10 is higher than 9.
        assert_eq!(relation("0.1.10", "0.1.9"), Relation::Newer);
        assert_eq!(relation("1.0", "1.0.0"), Relation::Same);
        assert_eq!(relation("1", "0.9.9"), Relation::Newer);
        // The test world's version is a real number with a suffix; it is the caller's job not to compare data.
        assert_eq!(relation("0.0.0-fixture", "0.1.23"), Relation::Older);
        assert_eq!(relation("unknown", "0.1.23"), Relation::Unknown);
        assert_eq!(relation("1.0.1", ""), Relation::Unknown);
    }

    /// A version is compared with the entry of its own kind only.
    #[test]
    fn a_running_version_is_compared_with_its_own_kind() {
        let info = |kind, version: &str| BackendInfo {
            kind,
            version: version.to_owned(),
            generation: None,
            revision: None,
            capabilities: Vec::new(),
        };
        let herdr = tested_for(BackendKind::Herdr).unwrap();
        assert_eq!(
            herdr.relation_to(&info(BackendKind::Herdr, "0.1.23")),
            Relation::Same
        );
        assert_eq!(
            herdr.relation_to(&info(BackendKind::Herdr, "0.2.0")),
            Relation::Newer
        );
        assert_eq!(
            herdr.relation_to(&info(BackendKind::Rex, "1.0.1")),
            Relation::Unknown
        );
    }
}
