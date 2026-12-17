//! The questions an operating system asks on behalf of a backend before it may open a protected folder (design D59).
//!
//! macOS puts a dialog on the screen of the computer where a program first reaches a folder such as Documents, and
//! the program waits until someone answers. A backend that runs from the Dogr Backend app (dogr-backend) watches for
//! these dialogs and reports them in its status, so a client can tell the person which folder is asked about and
//! where to turn the question off for good (Full Disk Access) instead of leaving a terminal that seems to hang.
//!
//! The call is [`crate::Terminals::folder_access`], and it needs [`crate::Capability::FolderAccess`]: only a
//! dogr-backend that runs from the app on a Mac has it. herdr-core, Rex and every other dogr-backend answer
//! `Unsupported` without sending anything.
//!
//! The types follow the backend's own JSON (`server.status`, field `folder_access`, in `schema/dgrn.openrpc.json` of
//! dogr-backend), so a report can be written to a file and read back. A field the backend adds later is ignored on
//! reading, and a folder this library does not know reads as [`ProtectedFolder::Other`].

use serde::{Deserialize, Serialize};

/// A folder macOS guards: the first program to reach it makes macOS ask the person.
///
/// The enum is `non_exhaustive`: a folder this library does not know reads as [`ProtectedFolder::Other`], which a
/// caller shows with a general sentence instead of a name.
// TEST:access_wire[a_report_is_read_with_its_questions_and_an_unknown_folder_is_other]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProtectedFolder {
    /// The Desktop folder.
    Desktop,
    /// The Documents folder.
    Documents,
    /// The Downloads folder.
    Downloads,
    /// A volume on the network (a file server).
    NetworkVolumes,
    /// A removable volume (a USB disk, a card) and, for a program kept on an external disk, that disk.
    RemovableVolumes,
    /// A folder this library does not know.
    #[serde(other)]
    Other,
}

/// One question that is on the screen of the computer and that nobody has answered yet.
// TEST:access_wire[a_report_is_read_with_its_questions_and_an_unknown_folder_is_other]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FolderQuestion {
    /// Which folder macOS asks about.
    pub folder: ProtectedFolder,
    /// When the question appeared, in Unix milliseconds. A client tells a new question from one it has already shown
    /// by this number: a folder that is asked about again later has a later time.
    pub since_ms: u64,
}

/// What a backend says about the folder questions of its operating system at one moment.
// TEST:access_wire[a_report_is_read_with_its_questions_and_an_unknown_folder_is_other]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderAccess {
    /// Whether Full Disk Access is on for the backend: `Some(true)` means macOS asks no more folder questions,
    /// `Some(false)` that it still refuses what only Full Disk Access allows, and `None` that this cannot be told (yet).
    #[serde(default)]
    pub full_disk_access: Option<bool>,
    /// The questions on the screen now, oldest first; empty when nothing waits for an answer. Each is asked once and
    /// its answer covers every program the backend runs.
    #[serde(default)]
    pub asking: Vec<FolderQuestion>,
    /// The path of the app that has to be added under System Settings, Privacy & Security, Full Disk Access.
    pub app: String,
}

impl FolderAccess {
    /// Tells whether some question waits for an answer.
    ///
    /// Returns true when [`FolderAccess::asking`] is not empty.
    pub fn is_asking(&self) -> bool {
        !self.asking.is_empty()
    }
}
