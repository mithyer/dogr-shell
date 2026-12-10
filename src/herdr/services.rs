//! The services of [`crate::services`] on a herdr-core connection (design section 9.1).
//!
//! DOGR: derived from the desktop's `dogr-hc` crate (`layout.rs`, `exec.rs`, `machines.rs`, `core_io.rs` and the
//! terminal calls of `hc.rs`; Apache-2.0, see NOTICE). Each service is one or two calls on the connection; this file
//! only builds the parameters, routes by machine and reads the answers.
//!
//! Routing: a machine other than the one the core runs on is named in the `on` parameter by its persistent id (the
//! core accepts a name or an id there); the core's own machine is left out. A terminal call needs no `on`: the
//! terminal's address (`box/t7`) already says where it lives.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::attachment::display_json;
use super::connection::Connection;
use super::mapping::{self, MapInput};
use crate::base64;
use crate::cancel::CallOptions;
use crate::error::{ActionRequired, Error, ErrorKind};
use crate::limits::LimitKind;
use crate::model::{ConnectionId, Machine, PaneId, ScopedMachineId};
use crate::services::{
    AddMachine, Document, Documents, EXEC_SLACK, EditFile, ExecProgram, ExecReply, ExecRequest,
    FILE_WRITE_TIMEOUT, FileAccess, FileSaved, FileText, FileTransfer, MACHINE_DIAL_TIMEOUT,
    MachineAdmin, MachineExec, ReadFile, RunOptions, TerminalAdmin, WriteFile,
};

/// How long `machine.add` may take: it dials the machine, and a machine that needs a login or a slow link takes a
/// while.
const ADD_TIMEOUT: Duration = MACHINE_DIAL_TIMEOUT;
/// How long `machine.connect` may take: it waits for the dial.
const CONNECT_TIMEOUT: Duration = MACHINE_DIAL_TIMEOUT;
/// The core's own limit for one file put (`terminal.put`), in bytes. It also bounds the replacements of one file
/// edit (`file.edit`) and the content of one file write (`file.write`), which travel as JSON in one call.
const PUT_LIMIT: usize = 8 << 20;

/// An error for a caller's request that is not usable; nothing was sent.
///
/// * `text` - what is wrong, without secrets.
pub(super) fn invalid(text: &str) -> Error {
    Error::new(ErrorKind::Protocol, text).with_action(ActionRequired::InvalidInput)
}

/// Fails with `Unsupported` unless the core lists the method.
///
/// * `connection` - the connection.
/// * `method` - the method the call needs.
// TEST:herdr_services[a_core_without_the_method_is_unsupported]
pub(super) fn require(connection: &Connection, method: &str) -> Result<(), Error> {
    if connection.has_method(method) {
        Ok(())
    } else {
        Err(Error::new(
            ErrorKind::Unsupported,
            format!("the core has no {method}"),
        ))
    }
}

/// Whether a machine is the one the core runs on.
///
/// * `connection` - the connection.
/// * `machine` - the machine.
fn is_local(connection: &Connection, machine: &ScopedMachineId) -> bool {
    machine.machine.as_str() == mapping::local_native_id(connection.hello())
}

/// How long `file.read` may take when the caller names no deadline: the file may be on a machine that is far away,
/// and the core sends up to 8 MB.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Adds `on` to the parameters of a call that runs on another machine.
///
/// * `connection` - the connection.
/// * `params` - the parameters; an object.
/// * `machine` - where the call must run.
fn route(connection: &Connection, params: &mut Value, machine: &ScopedMachineId) {
    if !is_local(connection, machine) {
        params["on"] = machine.machine.as_str().into();
    }
}

/// The options with a default deadline when the caller gave none.
///
/// * `options` - the caller's options.
/// * `default` - the wait to use when `options.timeout` is empty.
pub(super) fn with_default(mut options: CallOptions, default: Duration) -> CallOptions {
    options.timeout.get_or_insert(default);
    options
}

/// Writes labels as the object the core takes; a later pair with the same key wins.
///
/// * `labels` - the pairs.
pub(super) fn label_object(labels: &[(String, String)]) -> Value {
    let mut map = Map::new();
    for (key, value) in labels {
        map.insert(key.clone(), value.as_str().into());
    }
    Value::Object(map)
}

/// Reads a `doc.get` reply.
///
/// Both fields are required: a missing version must not turn into version 0 (a name never written, which a later
/// compare-and-set would then overwrite), and a missing value must not turn into a deleted document.
///
/// * `answer` - the reply's result.
///
/// Returns the document; a deleted one has a `null` value and keeps its version. Fails with `Protocol` when
/// `version` is not an unsigned integer or `value` is absent.
// TEST:herdr_boundaries[a_document_read_requires_an_unsigned_integer_version,
// a_document_read_requires_an_explicit_value, a_deleted_document_keeps_its_version_for_the_next_write]
pub(crate) fn parse_document(answer: &Value) -> Result<Document, Error> {
    let version = answer
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Protocol,
                "doc.get: the reply has no unsigned integer version",
            )
        })?;
    let value = answer
        .get("value")
        .ok_or_else(|| Error::new(ErrorKind::Protocol, "doc.get: the reply has no value"))?;
    Ok(Document {
        version,
        value: value.clone(),
    })
}

impl Documents for Connection {
    // TEST:herdr_services[a_document_is_read_and_written_with_its_version]
    fn get(
        &self,
        owner: &ScopedMachineId,
        name: &str,
        options: CallOptions,
    ) -> Result<Document, Error> {
        require(self, "doc.get")?;
        let mut params = json!({ "name": name });
        route(self, &mut params, owner);
        let answer = self.call("doc.get", params, options)?;
        parse_document(&answer)
    }

    // TEST:herdr_services[a_stale_document_write_is_a_conflict]
    fn compare_set(
        &self,
        owner: &ScopedMachineId,
        name: &str,
        expected_version: u64,
        value: &Value,
        options: CallOptions,
    ) -> Result<Document, Error> {
        require(self, "doc.set")?;
        let mut params = json!({ "name": name, "value": value, "version": expected_version });
        route(self, &mut params, owner);
        let answer = self.call("doc.set", params, options.mutating())?;
        let version = answer["version"]
            .as_u64()
            .ok_or_else(|| Error::new(ErrorKind::Protocol, "doc.set: the reply has no version"))?;
        Ok(Document {
            version,
            value: value.clone(),
        })
    }
}

/// Finds an added machine in the core's list.
///
/// * `connection` - the connection.
/// * `machine` - the machine to find.
/// * `options` - deadline and cancellation of the list call (it is read only, whatever the caller's own call is).
///
/// Returns the name the core calls it: the machine calls of the core take the name only.
fn machine_name(
    connection: &Connection,
    machine: &ScopedMachineId,
    options: &CallOptions,
) -> Result<String, Error> {
    if is_local(connection, machine) {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "the machine the core runs on is not an added machine",
        ));
    }
    let mut read = options.clone();
    read.mutating = false;
    let list = connection.call("machine.list", json!({}), read)?;
    for entry in list["machines"].as_array().into_iter().flatten() {
        let Some(name) = entry["name"].as_str().filter(|n| !n.is_empty()) else {
            continue;
        };
        if mapping::entry_native_id(entry, name) == machine.machine.as_str() {
            return Ok(name.to_owned());
        }
    }
    Err(Error::new(
        ErrorKind::NotFound,
        "the core does not list that machine",
    ))
}

impl MachineAdmin for Connection {
    // TEST:herdr_services[machines_are_listed_host_first]
    fn list(&self, connection: &ConnectionId, options: CallOptions) -> Result<Vec<Machine>, Error> {
        require(self, "machine.list")?;
        let list = self.call("machine.list", json!({}), options)?;
        // The mapping of the world, fed with no terminals and no documents: the machines alone come out.
        Ok(mapping::map_machines(&MapInput {
            connection,
            hello: self.hello(),
            machines: &list,
            terminals: &[],
            docs: &HashMap::new(),
            unplaced_label: None,
        }))
    }

    // TEST:herdr_services[adding_a_machine_returns_it, a_request_needs_exactly_one_way_to_reach]
    fn add(
        &self,
        connection: &ConnectionId,
        request: &AddMachine,
        options: CallOptions,
    ) -> Result<Machine, Error> {
        require(self, "machine.add")?;
        let mut params = Map::new();
        match (&request.target, &request.via) {
            (Some(target), None) => {
                params.insert("target".into(), target.as_str().into());
            }
            (None, Some(via)) => {
                params.insert("via".into(), via.as_str().into());
            }
            _ => return Err(invalid("give either a target or a command, not both")),
        }
        if let Some(name) = &request.name {
            params.insert("name".into(), name.as_str().into());
        }
        if let Some(session) = &request.session {
            params.insert("session".into(), session.as_str().into());
        }
        if request.temporary {
            params.insert("temporary".into(), true.into());
        }
        let options = with_default(options, ADD_TIMEOUT).mutating();
        let record = self.call("machine.add", Value::Object(params), options)?;
        mapping::machine_from_entry(connection, &record)
            .ok_or_else(|| Error::new(ErrorKind::Protocol, "machine.add: the reply has no name"))
    }

    // TEST:herdr_services[a_machine_is_removed_and_connected_by_its_id]
    fn remove(&self, machine: &ScopedMachineId, options: CallOptions) -> Result<(), Error> {
        require(self, "machine.rm")?;
        let name = machine_name(self, machine, &options)?;
        self.call("machine.rm", json!({ "machine": name }), options.mutating())?;
        Ok(())
    }

    // TEST:herdr_services[a_machine_is_removed_and_connected_by_its_id]
    fn connect(&self, machine: &ScopedMachineId, options: CallOptions) -> Result<Machine, Error> {
        require(self, "machine.connect")?;
        let options = with_default(options, CONNECT_TIMEOUT);
        let name = machine_name(self, machine, &options)?;
        let entry = self.call(
            "machine.connect",
            json!({ "machine": name }),
            options.mutating(),
        )?;
        mapping::machine_from_entry(&machine.connection, &entry).ok_or_else(|| {
            Error::new(
                ErrorKind::Protocol,
                "machine.connect: the reply has no name",
            )
        })
    }

    // TEST:herdr_services[a_machine_is_renamed_by_its_id]
    fn rename(
        &self,
        machine: &ScopedMachineId,
        new_name: &str,
        options: CallOptions,
    ) -> Result<Machine, Error> {
        require(self, "machine.rename")?;
        if new_name.trim().is_empty() {
            return Err(invalid("the machine's new name is empty"));
        }
        // The core takes the machine's name as it is now, so the id is turned into it first.
        let name = machine_name(self, machine, &options)?;
        let entry = self.call(
            "machine.rename",
            json!({ "machine": name, "new_name": new_name }),
            options.mutating(),
        )?;
        mapping::machine_from_entry(&machine.connection, &entry)
            .ok_or_else(|| Error::new(ErrorKind::Protocol, "machine.rename: the reply has no name"))
    }
}

impl MachineExec for Connection {
    // TEST:herdr_services[a_program_is_run_and_its_output_is_read, a_program_is_run_with_input_and_environment]
    fn exec_with(
        &self,
        machine: &ScopedMachineId,
        request: &ExecRequest,
        options: CallOptions,
    ) -> Result<ExecReply, Error> {
        require(self, "machine.exec")?;
        request.check()?;
        let program_timeout = request.timeout;
        // The core takes `argv` or `line`, never both; the keys it does not need are left out, so a plain run sends
        // what it always did.
        let mut params = match &request.program {
            ExecProgram::Argv(argv) => json!({ "argv": argv }),
            ExecProgram::Line(line) => json!({ "line": line }),
        };
        params["timeout"] = program_timeout.as_secs_f64().into();
        route(self, &mut params, machine);
        if let Some(cwd) = &request.cwd {
            params["cwd"] = cwd.as_str().into();
        }
        if !request.env.is_empty() {
            params["env"] = json!(request.env);
        }
        if !request.input.is_empty() {
            params["input"] = base64::encode(&request.input).into();
        }
        let options = with_default(options, program_timeout + EXEC_SLACK).mutating();
        let reply = self.call("machine.exec", params, options)?;
        let output = |field: &str| {
            let text = reply[field].as_str().ok_or_else(|| {
                Error::new(
                    ErrorKind::Protocol,
                    format!("machine.exec: `{field}` is missing or not a string"),
                )
            })?;
            base64::decode(text).ok_or_else(|| {
                Error::new(
                    ErrorKind::Protocol,
                    format!("machine.exec: `{field}` is not base64"),
                )
            })
        };
        // The three facts below are required too: a default would hide a cut output or a program that ran out of time.
        let flag = |field: &str| {
            reply[field].as_bool().ok_or_else(|| {
                Error::new(
                    ErrorKind::Protocol,
                    format!("machine.exec: `{field}` is missing or not a boolean"),
                )
            })
        };
        let ms = reply["ms"].as_u64().ok_or_else(|| {
            Error::new(
                ErrorKind::Protocol,
                "machine.exec: `ms` is missing or not an unsigned integer",
            )
        })?;
        Ok(ExecReply {
            code: reply["code"].as_i64().and_then(|c| i32::try_from(c).ok()),
            signal: reply["signal"].as_i64().and_then(|s| i32::try_from(s).ok()),
            stdout: output("stdout")?,
            stderr: output("stderr")?,
            truncated: flag("truncated")?,
            timed_out: flag("timed_out")?,
            elapsed: Duration::from_millis(ms),
        })
    }
}

impl TerminalAdmin for Connection {
    // TEST:herdr_services[a_terminal_is_started_on_a_machine]
    fn run(&self, options: &RunOptions, call: CallOptions) -> Result<PaneId, Error> {
        require(self, "terminal.run")?;
        let mut params = Map::new();
        // An empty program list means the machine's own shell, which the core wants as a missing key.
        if !options.argv.is_empty() {
            params.insert("argv".into(), json!(options.argv));
        }
        if let Some(cwd) = &options.cwd {
            params.insert("cwd".into(), cwd.as_str().into());
        }
        if !options.env.is_empty() {
            params.insert("env".into(), json!(options.env));
        }
        if !options.labels.is_empty() {
            params.insert("labels".into(), label_object(&options.labels));
        }
        if let Some(size) = options.size {
            params.insert(
                "size".into(),
                json!({ "cols": size.cols, "rows": size.rows }),
            );
        }
        if let Some(display) = &options.display {
            params.insert("display".into(), display_json(display));
        }
        if options.keep {
            params.insert("keep".into(), true.into());
        }
        let mut params = Value::Object(params);
        route(self, &mut params, &options.target);
        let reply = self.call("terminal.run", params, call.mutating())?;
        let address = reply["address"].as_str().filter(|a| !a.is_empty());
        let address = address.ok_or_else(|| {
            Error::new(
                ErrorKind::Protocol,
                "terminal.run: the reply has no address",
            )
        })?;
        Ok(PaneId::new(options.target.clone(), address))
    }

    // TEST:herdr_services[a_terminal_is_killed_and_labelled]
    fn kill(&self, pane: &PaneId, call: CallOptions) -> Result<(), Error> {
        require(self, "terminal.kill")?;
        self.call(
            "terminal.kill",
            json!({ "terminal": pane.0.native }),
            call.mutating(),
        )?;
        Ok(())
    }

    // TEST:herdr_services[a_terminal_is_killed_and_labelled]
    fn set_labels(
        &self,
        pane: &PaneId,
        labels: &[(String, String)],
        call: CallOptions,
    ) -> Result<(), Error> {
        require(self, "terminal.label")?;
        if labels.is_empty() {
            return Err(invalid("at least one label is needed"));
        }
        self.call(
            "terminal.label",
            json!({ "terminal": pane.0.native, "labels": label_object(labels) }),
            call.mutating(),
        )?;
        Ok(())
    }
}

impl FileTransfer for Connection {
    // TEST:herdr_services[a_file_is_put_beside_a_terminal, a_file_over_the_limit_is_refused_before_sending]
    fn put_file(
        &self,
        pane: &PaneId,
        name: &str,
        bytes: &[u8],
        options: CallOptions,
    ) -> Result<String, Error> {
        require(self, "terminal.put")?;
        if name.is_empty() || name.contains('/') {
            return Err(invalid("the file name must be a name without a folder"));
        }
        // The core refuses more than 8 MiB in one call; a smaller limit of the connection holds as well. The check
        // comes first, so a file that is too large never fills the writer queue.
        let limit = self.limits().upload_bytes.min(PUT_LIMIT);
        if bytes.len() > limit {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                format!(
                    "the file is {} bytes; at most {limit} can be put at once ({:?})",
                    bytes.len(),
                    LimitKind::UploadBytes
                ),
            ));
        }
        let answer = self.call(
            "terminal.put",
            json!({
                "terminal": pane.0.native,
                "name": name,
                "data": base64::encode(bytes),
            }),
            options.mutating(),
        )?;
        answer["path"]
            .as_str()
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| Error::new(ErrorKind::Protocol, "terminal.put: the reply has no path"))
    }
}

/// Reads a number of the `file.read` reply.
///
/// * `answer` - the reply's result.
/// * `field` - the field's name.
///
/// Fails with `Protocol` when it is not an unsigned integer: a missing count must not turn into 0 lines.
fn file_number(answer: &Value, field: &str) -> Result<u64, Error> {
    answer[field].as_u64().ok_or_else(|| {
        Error::new(
            ErrorKind::Protocol,
            format!("file.read: the reply has no unsigned integer {field}"),
        )
    })
}

impl FileAccess for Connection {
    // TEST:herdr_services[a_text_file_is_read_by_lines]
    fn read_text(
        &self,
        machine: &ScopedMachineId,
        request: &ReadFile,
        options: CallOptions,
    ) -> Result<FileText, Error> {
        require(self, "file.read")?;
        if request.path.is_empty() {
            return Err(invalid("a file read needs a path"));
        }
        // The core counts lines from 1; an offset of 0 would silently mean the first line, so say so before sending.
        if request.offset == Some(0) {
            return Err(invalid("lines are counted from 1: the offset cannot be 0"));
        }
        let mut params = json!({ "path": request.path });
        if let Some(cwd) = &request.cwd {
            params["cwd"] = cwd.as_str().into();
        }
        if let Some(offset) = request.offset {
            params["offset"] = offset.into();
        }
        if let Some(limit) = request.limit {
            params["limit"] = limit.into();
        }
        route(self, &mut params, machine);
        // A read changes nothing, so a lost reply may be asked again by the caller.
        let answer = self.call("file.read", params, with_default(options, READ_TIMEOUT))?;
        let text = answer["text"]
            .as_str()
            .ok_or_else(|| Error::new(ErrorKind::Protocol, "file.read: the reply has no text"))?;
        Ok(FileText {
            text: text.to_owned(),
            first: file_number(&answer, "first")?,
            last: file_number(&answer, "last")?,
            lines: file_number(&answer, "lines")?,
        })
    }

    // TEST:herdr_services[a_text_file_is_edited_by_exact_text]
    fn edit_text(
        &self,
        machine: &ScopedMachineId,
        request: &EditFile,
        options: CallOptions,
    ) -> Result<FileSaved, Error> {
        require(self, "file.edit")?;
        if request.path.is_empty() {
            return Err(invalid("a file edit needs a path"));
        }
        if request.edits.is_empty() {
            return Err(invalid("a file edit needs at least one replacement"));
        }
        // The core refuses an empty `old` too, but only after it read the file; say it before anything is sent.
        if let Some(at) = request.edits.iter().position(|e| e.old.is_empty()) {
            return Err(invalid(&format!(
                "replacement {} has an empty old text",
                at + 1
            )));
        }
        // The texts travel inside one call, so a connection limit smaller than the core's holds as well. The check
        // comes first, so replacements that are too large never fill the writer queue.
        let size: usize = request
            .edits
            .iter()
            .map(|e| e.old.len() + e.new.len())
            .sum();
        let limit = self.limits().upload_bytes.min(PUT_LIMIT);
        if size > limit {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                format!(
                    "the replacements are {size} bytes; at most {limit} can be sent at once ({:?})",
                    LimitKind::UploadBytes
                ),
            ));
        }
        let edits: Vec<Value> = request
            .edits
            .iter()
            .map(|e| json!({ "old": e.old, "new": e.new }))
            .collect();
        let mut params = json!({ "path": request.path, "edits": edits });
        if let Some(cwd) = &request.cwd {
            params["cwd"] = cwd.as_str().into();
        }
        route(self, &mut params, machine);
        // An edit changes the file: a lost reply is never asked again, because the replacements may have been made.
        let answer = self.call(
            "file.edit",
            params,
            with_default(options.mutating(), FILE_WRITE_TIMEOUT),
        )?;
        let path = answer["path"]
            .as_str()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| Error::new(ErrorKind::Protocol, "file.edit: the reply has no path"))?;
        let bytes = answer["bytes"].as_u64().ok_or_else(|| {
            Error::new(
                ErrorKind::Protocol,
                "file.edit: the reply has no unsigned integer bytes",
            )
        })?;
        Ok(FileSaved {
            path: path.to_owned(),
            bytes,
        })
    }

    // TEST:herdr_services[a_file_is_written_when_it_is_not_there, a_file_that_is_there_is_not_replaced_unless_allowed, a_file_write_that_cannot_work_is_refused_before_sending]
    fn write_file(
        &self,
        machine: &ScopedMachineId,
        request: &WriteFile,
        bytes: &[u8],
        options: CallOptions,
    ) -> Result<FileSaved, Error> {
        require(self, "file.write")?;
        if request.path.is_empty() {
            return Err(invalid("a file write needs a path"));
        }
        // The content travels inside one call, so a connection limit smaller than the core's holds as well. The
        // check comes first, so a file that is too large never fills the writer queue.
        let limit = self.limits().upload_bytes.min(PUT_LIMIT);
        if bytes.len() > limit {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                format!(
                    "the file is {} bytes; at most {limit} can be written at once ({:?})",
                    bytes.len(),
                    LimitKind::UploadBytes
                ),
            ));
        }
        // The core's `file.write` always replaces, so "only if it is not there" is made here, by asking first. The
        // question is one line of the file: it costs the core a read of the file but sends almost nothing back.
        if !request.replace {
            self.refuse_if_there(machine, request, &options)?;
        }
        let mut params = json!({ "path": request.path, "data": base64::encode(bytes) });
        if let Some(cwd) = &request.cwd {
            params["cwd"] = cwd.as_str().into();
        }
        route(self, &mut params, machine);
        // A write changes the file: a lost reply is never asked again, because the file may have been written.
        let answer = self.call(
            "file.write",
            params,
            with_default(options.mutating(), FILE_WRITE_TIMEOUT),
        )?;
        let path = answer["path"]
            .as_str()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| Error::new(ErrorKind::Protocol, "file.write: the reply has no path"))?;
        let bytes = answer["bytes"].as_u64().ok_or_else(|| {
            Error::new(
                ErrorKind::Protocol,
                "file.write: the reply has no unsigned integer bytes",
            )
        })?;
        Ok(FileSaved {
            path: path.to_owned(),
            bytes,
        })
    }
}

impl Connection {
    /// Fails with a `Conflict` when something is already at the path of a write, so that the write does not replace
    /// it. A read of one line answers: a file that is there is read, and so is an empty one; a folder, a pipe, a file
    /// over the core's size limit and a file that is not text are refused by the core as invalid input, which is also
    /// "something is there". Only "no such file" lets the write go on; any other failure (the machine is unknown,
    /// the link is down, the folder cannot be read) is passed on unchanged, because it says nothing about the file.
    ///
    /// A link whose target is missing counts as "not there", because the core's read says "no such file". What the
    /// core's write then does with such a link was not tried.
    ///
    /// * `machine` - the machine that holds the path.
    /// * `request` - the path and its start.
    /// * `options` - the caller's options; the question gets its own copy and changes nothing.
    // TEST:herdr_services[a_file_that_is_there_is_not_replaced_unless_allowed]
    fn refuse_if_there(
        &self,
        machine: &ScopedMachineId,
        request: &WriteFile,
        options: &CallOptions,
    ) -> Result<(), Error> {
        let mut question = options.clone();
        // The caller's mark is for the write. The question must be allowed to be asked again if its reply is lost.
        question.mutating = false;
        let read = ReadFile {
            path: request.path.clone(),
            cwd: request.cwd.clone(),
            offset: None,
            limit: Some(1),
        };
        match self.read_text(machine, &read, question) {
            Err(error) if error.backend_kind.as_deref() == Some("not_found") => Ok(()),
            Err(error) if error.action == Some(ActionRequired::InvalidInput) => Err(file_exists()),
            Err(error) => Err(error),
            Ok(_) => Err(file_exists()),
        }
    }
}

/// The error of a write that found a file and was not allowed to replace it.
// TEST:herdr_services[a_file_that_is_there_is_not_replaced_unless_allowed]
fn file_exists() -> Error {
    Error::new(
        ErrorKind::Conflict,
        "something is already at the path: nothing was written (allow replacing to write over it)",
    )
    .with_action(ActionRequired::FileExists)
}
