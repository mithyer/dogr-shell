//! Shared terminal backend library for Dogr.
//!
//! One client works with different terminal backends (first herdr-core, then Rex) through one model.
//!
//! - The unified model ([`model`]), the typed error ([`error`]), the minimal [`backend::Backend`] trait, a fixture
//!   backend with synthetic worlds ([`fixture`]) and the pure change detection of the world ([`change`]).
//! - The neutral services a desktop needs besides watching and attaching ([`services`]): documents, machine
//!   administration, running a program on a machine, starting and killing terminals, and file transfer. The
//!   `herdr` feature implements them on a herdr-core connection ([`herdr::Connection`]).
//! - The herdr-core adapter itself ([`herdr`], behind the `herdr` feature): connection, watch, attachment.
//! - The backend versions this release was tested with, and how a running backend's version compares ([`tested`]).
//!
//! See `docs/design.md` for the plan and the decisions.

#![forbid(unsafe_code)]

// The questions the operating system asks on behalf of a backend (design D59).
pub mod access;
pub mod attachment;
pub mod backend;
// Base64 for the herdr-core wire and for the bytes a command carries in JSON; a build without any adapter has no caller.
#[cfg(any(feature = "herdr", feature = "rex"))]
pub(crate) mod base64;
pub mod cancel;
pub mod change;
// The terminal commands (`ls`, `send`, `keys`, ...) both adapters answer; a build without any has no caller.
#[cfg(any(feature = "herdr", feature = "rex"))]
pub mod commands;
pub mod error;
pub mod fixture;
#[cfg(feature = "herdr")]
pub mod herdr;
pub mod history;
pub mod limits;
// The calls both adapters share (show, start, attach, stop, close); a build without any has no caller.
#[cfg(any(feature = "herdr", feature = "rex"))]
pub mod live;
pub mod model;
pub mod resume;
// The writer queue and the bounded join serve the backend adapters; a build without any has no caller.
#[cfg(any(feature = "herdr", feature = "rex"))]
pub(crate) mod queue;
#[cfg(feature = "rex")]
pub mod rex;
pub mod services;
pub mod ssh;
pub mod stream;
// The backend versions this release was tested with (design D50).
pub mod tested;
pub mod transport;
// The life cycle both watches share; a build without any adapter has no watch.
#[cfg(any(feature = "herdr", feature = "rex"))]
pub mod watch;

pub use access::{FolderAccess, FolderQuestion, ProtectedFolder};
pub use attachment::{Attachment, AttachmentControl, AttachmentHandle, ItemSource};
pub use backend::Backend;
pub use cancel::{CallOptions, CancelToken};
pub use error::{ActionRequired, Error, ErrorKind};
pub use fixture::FixtureBackend;
pub use history::{
    BUILDING_RETRY, HISTORY_PAGE_MAX_ROWS, HISTORY_TIMEOUT, HistoryAnchor, HistoryAround,
    HistoryColor, HistoryCursor, HistoryFetch, HistoryHit, HistoryMetrics, HistoryPage,
    HistoryRange, HistoryRow, HistoryRun, HistorySearch, HistorySearchPage, HistoryState,
    HistoryStyle, HistoryTarget, TerminalHistory, Underline,
};
pub use limits::{LimitKind, Limits};
pub use model::*;
pub use resume::ResumeArgs;
pub use services::{
    AddMachine, Document, Documents, EXEC_DEFAULT_TIMEOUT, EXEC_MAX_INPUT, EXEC_SLACK, EditFile,
    ExecProgram, ExecReply, ExecRequest, FILE_WRITE_TIMEOUT, FileAccess, FileSaved, FileText,
    FileTransfer, MACHINE_DIAL_TIMEOUT, MachineAdmin, MachineExec, ReadFile, RunOptions,
    TerminalAdmin, TextEdit, WriteFile,
};
pub use stream::{
    AckMode, AttachMode, AttachOptions, AttachmentCounters, AutomaticOutcome, ColorScheme,
    DisplayFacts, EndReason, Input, InputError, OwnershipOutcome, ResizeOutcome, Restore,
    RestoreFormat, SizeClaim, StreamItem, Theme, Ticket,
};
