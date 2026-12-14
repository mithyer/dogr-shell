//! The rules of a request that need no backend to be judged.
//!
//! Each rule here is the one place that decides it: the adapters apply it before they send anything, and a caller that
//! has the request in hand before any backend exists (the `dgrs` tool, which checks the command line before it reads
//! standard input or opens a connection) applies the very same function, so an early refusal and a late one cannot
//! drift apart. Every failure is `Protocol` with `ActionRequired::InvalidInput`.
//!
//! A rule that depends on what the backend is (the shape of its terminal addresses, the limits of its connection) does
//! not belong here; only what is true of every backend does.

use super::machine::invalid;
use crate::error::Error;
use serde_json::Value;

/// Refuses a path that has no sure start: a command that changes a file must say where it lands (design D41).
///
/// An absolute path names its file. A relative one starts where the backend runs (the core's folder, or the home
/// folder of another machine), which a person typing a command rarely has in mind, so the person must name the start
/// with `cwd`. A path that begins with `~` is relative too: the core does not expand it.
///
/// * `path` - the file as typed.
/// * `cwd` - where a relative path starts, when the caller gave it.
///
/// Returns `Ok` when the path has a sure start, and otherwise an invalid-input error for a relative path without `cwd`
/// (nothing is sent) and for an empty path or empty `cwd`.
// TEST:commands_herdr[a_file_is_edited_by_exact_text]
// TEST:commands_check[a_file_needs_a_sure_start]
pub fn needs_a_start(path: &str, cwd: Option<&str>) -> Result<(), Error> {
    if path.is_empty() {
        return Err(invalid("the file needs a path"));
    }
    if cwd.is_some_and(str::is_empty) {
        return Err(invalid("the folder to start from cannot be empty"));
    }
    if !path.starts_with('/') && cwd.is_none() {
        return Err(invalid(format!(
            "{path} is not an absolute path: give the whole path, or the folder it starts from with --cwd"
        )));
    }
    Ok(())
}

/// Refuses a file read that names nothing: the path must be there, and a folder to start from cannot be empty.
///
/// A read changes nothing, so unlike [`needs_a_start`] a relative path may go without `cwd`: it starts where the
/// backend runs, which is what a person reading a file usually wants.
///
/// * `path` - the file as typed.
/// * `cwd` - where a relative path starts, when the caller gave it.
///
/// Returns `Ok` when the read names a file, otherwise an invalid-input error.
// TEST:herdr_services[a_text_file_is_read_by_lines]
// TEST:commands_check[a_file_read_needs_a_path]
pub fn check_read_path(path: &str, cwd: Option<&str>) -> Result<(), Error> {
    if path.is_empty() {
        return Err(invalid("a file read needs a path"));
    }
    if cwd.is_some_and(str::is_empty) {
        return Err(invalid("the folder to start from cannot be empty"));
    }
    Ok(())
}

/// Refuses a file name that is not a plain name: a put leaves its file beside the terminal, in one place the backend
/// chooses, so the name cannot be empty and cannot carry a folder.
///
/// * `name` - the name the file is given on the machine.
///
/// Returns `Ok` for a plain name, otherwise an invalid-input error.
// TEST:herdr_services[a_file_is_put_beside_a_terminal]
// TEST:commands_check[a_put_name_is_a_plain_name]
pub fn check_put_name(name: &str) -> Result<(), Error> {
    if name.is_empty() || name.contains('/') {
        return Err(invalid("the file name must be a name without a folder"));
    }
    Ok(())
}

/// Refuses an edit whose text to find is empty: an empty text is found everywhere, so the core would refuse it, but only
/// after it has read the file.
///
/// * `olds` - the text to find of each replacement, in order.
///
/// Returns `Ok` when none is empty, otherwise an invalid-input error that names the first empty replacement (counted
/// from 1).
// TEST:herdr_services[a_file_edit_that_cannot_work_is_refused_before_sending]
// TEST:commands_check[an_edit_needs_a_text_to_find]
pub fn check_old_texts<'a>(olds: impl IntoIterator<Item = &'a str>) -> Result<(), Error> {
    if let Some(at) = olds.into_iter().position(str::is_empty) {
        return Err(invalid(format!(
            "replacement {} has an empty old text",
            at + 1
        )));
    }
    Ok(())
}

/// Refuses a document value of `null`: the core takes `null` as "delete this document", which a write must never do by
/// accident (design D39).
///
/// * `value` - the value to be stored.
///
/// Returns `Ok` for any other JSON value, otherwise an invalid-input error.
// TEST:herdr_services[a_document_is_read_and_written_with_its_version]
// TEST:commands_check[a_document_is_never_null]
pub fn check_document_value(value: &Value) -> Result<(), Error> {
    if value.is_null() {
        return Err(invalid(
            "a null value would delete the document; a document is written with a value that is not null",
        ));
    }
    Ok(())
}

/// Tells whether a text can be a terminal address at all, whatever the backend: it is not empty and has no blank in it.
///
/// Both backends refuse such a text with a message of their own after they have taken their prefix off, and a caller
/// without a backend can use this to refuse it first.
///
/// * `text` - the address as typed.
///
/// Returns `true` when the text is worth giving to a backend.
// TEST:commands_check[an_address_text_has_no_blank]
pub fn address_text_is_usable(text: &str) -> bool {
    !text.is_empty() && !text.contains(char::is_whitespace)
}
