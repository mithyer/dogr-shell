//! The terminal records that herdr-core's event stream describes, kept up to date line by line.
//!
//! DOGR: derived from `EventLines` of herdr-app `src/hc.rs` at 2d1464e (Apache-2.0); see NOTICE. Changes: lines and
//! the record count are bounded, an overlong line is a protocol error, and the `herdr.seen` test aid and the
//! parent-address rewriting (no consumer in the unified model) are not carried.
//!
//! The stream is JSON lines; the boundaries of the frames that carry them can fall anywhere in a line, so bytes
//! are collected until a newline arrives.

use serde_json::Value;

use crate::error::{Error, ErrorKind};

/// What one push of bytes changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pushed {
    /// A document changed, or events were missed: read the documents again.
    pub(crate) docs: bool,
    /// A terminal record changed, appeared or went away.
    pub(crate) terminals: bool,
    /// A fresh snapshot replaced every record (`missed`): anything held before may be stale.
    pub(crate) resynced: bool,
}

/// The terminals the event stream describes, in its order.
// TEST:herdr_events[events_update_their_terminal, partial_lines_are_joined, missed_replaces_everything]
#[derive(Debug, Default)]
pub(crate) struct EventLines {
    /// Bytes of an unfinished line.
    pending: Vec<u8>,
    /// The sequence number of the last event applied: older events were already in the snapshot.
    seq: u64,
    /// Every terminal the stream describes.
    terminals: Vec<Value>,
    /// The most bytes one line may take.
    max_line: usize,
    /// The most terminal records held.
    max_terminals: usize,
}

impl EventLines {
    /// Starts from the reply of `events.subscribe`.
    ///
    /// * `snapshot` - the reply: its `seq` and `terminals`.
    /// * `max_line` - the longest line accepted (`Limits::line_bytes`).
    /// * `max_terminals` - the most records kept (`Limits::records`).
    ///
    /// Returns the state, or `LimitExceeded` when the snapshot holds more records than allowed.
    pub(crate) fn new(
        snapshot: &Value,
        max_line: usize,
        max_terminals: usize,
    ) -> Result<Self, Error> {
        let terminals = snapshot["terminals"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if terminals.len() > max_terminals {
            return Err(too_many());
        }
        Ok(Self {
            pending: Vec::new(),
            seq: snapshot["seq"].as_u64().unwrap_or(0),
            terminals,
            max_line,
            max_terminals,
        })
    }

    /// The live terminal records, in the stream's order.
    pub(crate) fn live(&self) -> Vec<Value> {
        self.terminals
            .iter()
            .filter(|t| t["state"] == "live")
            .cloned()
            .collect()
    }

    /// Takes bytes of the stream.
    ///
    /// * `bytes` - the next bytes; they may end inside a line.
    ///
    /// Returns what changed, `LimitExceeded` when a line grows past the limit without ending (the stream is broken, the
    /// caller drops it), or `LimitExceeded` when the stream describes more records than allowed. A line that is not
    /// JSON is skipped: an event this build cannot read must not stop the others.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Result<Pushed, Error> {
        self.pending.extend_from_slice(bytes);
        let mut pushed = Pushed::default();
        let mut start = 0;
        while let Some(end) = self.pending[start..].iter().position(|b| *b == b'\n') {
            let end = start + end;
            if end - start > self.max_line {
                return Err(too_long());
            }
            let line: Value = serde_json::from_slice(&self.pending[start..end]).unwrap_or_default();
            start = end + 1;
            self.apply_line(&line, &mut pushed)?;
        }
        self.pending.drain(..start);
        if self.pending.len() > self.max_line {
            return Err(too_long());
        }
        Ok(pushed)
    }

    /// Applies one parsed line.
    fn apply_line(&mut self, line: &Value, pushed: &mut Pushed) -> Result<(), Error> {
        let p = &line["params"];
        match line["method"].as_str() {
            Some("missed") => {
                let terminals = p["terminals"].as_array().cloned().unwrap_or_default();
                if terminals.len() > self.max_terminals {
                    return Err(too_many());
                }
                self.terminals = terminals;
                self.seq = p["seq"].as_u64().unwrap_or(self.seq);
                pushed.docs = true;
                pushed.terminals = true;
                pushed.resynced = true;
            }
            Some("event") if p["seq"].as_u64().is_none_or(|s| s > self.seq) => {
                self.seq = p["seq"].as_u64().unwrap_or(self.seq);
                if p["type"] == "doc" {
                    pushed.docs = true;
                } else {
                    pushed.terminals |= self.apply(p)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// One event's change to the terminal it names.
    ///
    /// Returns whether a record changed.
    fn apply(&mut self, p: &Value) -> Result<bool, Error> {
        let (kind, address, data) = (
            p["type"].as_str().unwrap_or_default(),
            &p["terminal"],
            &p["data"],
        );
        let at = self.terminals.iter().position(|t| &t["address"] == address);
        let whole = match kind {
            "created" | "restarted" => Some(data),
            "labels" => data.get("record"),
            _ => None,
        };
        if let Some(record) = whole {
            match at {
                Some(i) => self.terminals[i] = record.clone(),
                None => {
                    if self.terminals.len() >= self.max_terminals {
                        return Err(too_many());
                    }
                    self.terminals.push(record.clone());
                }
            }
            return Ok(true);
        }
        let Some(i) = at else { return Ok(false) };
        if kind == "removed" {
            self.terminals.remove(i);
            return Ok(true);
        }
        let t = &mut self.terminals[i];
        let mut set = |keys: &[&str]| keys.iter().for_each(|k| t[*k] = data[*k].clone());
        match kind {
            "finished" | "lost" => {
                set(&["reason", "exit_code", "signal", "finished_ms"]);
                t["state"] = if kind == "lost" { "live" } else { "finished" }.into();
                if kind == "lost" {
                    t["pid"] = Value::Null;
                }
                if let Some(record) = t.as_object_mut() {
                    record.remove("foreground");
                }
            }
            "status" => {
                set(&["status", "records", "reported"]);
                // The time the root state last changed (core 0.1.23 and later). It is taken when the event has it
                // (null included); an older core that omits it leaves the last known one in place.
                if let Some(ms) = data.get("status_ms") {
                    t["status_ms"] = ms.clone();
                }
            }
            "turn" => set(&["turn"]),
            "title" => set(&["title"]),
            "labels" => set(&["labels"]),
            "keep" => set(&["keep"]),
            "size" => set(&["cols", "rows"]),
            "foreground" => t["foreground"] = data.clone(),
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// The error for a line that does not end in time.
fn too_long() -> Error {
    Error::new(
        ErrorKind::LimitExceeded,
        "the event stream sent a line longer than the limit",
    )
}

/// The error for a stream that describes too many terminals.
fn too_many() -> Error {
    Error::new(
        ErrorKind::LimitExceeded,
        "the event stream describes more terminals than the limit",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A snapshot at sequence 5 with one live terminal `t1`.
    fn lines() -> EventLines {
        EventLines::new(
            &json!({"seq": 5, "terminals": [
                {"address": "t1", "state": "live", "labels": {}, "cols": 80, "rows": 24}
            ]}),
            4096,
            8,
        )
        .unwrap()
    }

    /// One event line, newline included.
    fn event(seq: u64, kind: &str, terminal: &str, data: Value) -> Vec<u8> {
        format!(
            "{}\n",
            json!({"method": "event", "params": {"seq": seq, "type": kind, "terminal": terminal, "data": data}})
        )
        .into_bytes()
    }

    // TEST:herdr_events[events_update_their_terminal]
    #[test]
    fn events_update_their_terminal() {
        let mut l = lines();
        let pushed = l
            .push(&event(6, "title", "t1", json!({"title": "hello"})))
            .unwrap();
        assert!(pushed.terminals && !pushed.docs && !pushed.resynced);
        l.push(&event(7, "size", "t1", json!({"cols": 100, "rows": 30})))
            .unwrap();
        l.push(&event(
            8,
            "status",
            "t1",
            json!({"status": {"state": "working"}, "records": {}, "reported": true}),
        ))
        .unwrap();
        l.push(&event(9, "foreground", "t1", json!({"name": "vim"})))
            .unwrap();
        let live = l.live();
        assert_eq!(live[0]["title"], "hello");
        assert_eq!(
            (live[0]["cols"].as_u64(), live[0]["rows"].as_u64()),
            (Some(100), Some(30))
        );
        assert_eq!(live[0]["status"]["state"], "working");
        assert_eq!(live[0]["foreground"]["name"], "vim");
        // A terminal that is not known changes nothing, and neither does a kind this build does not know.
        assert!(
            !l.push(&event(10, "title", "t9", json!({"title": "x"})))
                .unwrap()
                .terminals
        );
        assert!(
            !l.push(&event(11, "future-kind", "t1", json!({})))
                .unwrap()
                .terminals
        );
    }

    // TEST:herdr_events[a_status_time_is_kept_unless_the_event_has_one]
    #[test]
    fn a_status_time_is_kept_unless_the_event_has_one() {
        let mut l = EventLines::new(
            &json!({"seq": 1, "terminals": [{"address": "t1", "state": "live", "status_ms": 1000}]}),
            4096,
            8,
        )
        .unwrap();
        // A core before 0.1.23 leaves the time out: the last known one stays.
        l.push(&event(
            2,
            "status",
            "t1",
            json!({"status": {"state": "idle"}}),
        ))
        .unwrap();
        assert_eq!(l.live()[0]["status_ms"], 1000);
        l.push(&event(
            3,
            "status",
            "t1",
            json!({"status": {"state": "working"}, "status_ms": 5000}),
        ))
        .unwrap();
        assert_eq!(l.live()[0]["status_ms"], 5000);
    }

    // TEST:herdr_events[a_turn_event_sets_the_count_of_ended_turns]
    #[test]
    fn a_turn_event_sets_the_count_of_ended_turns() {
        let mut l = EventLines::new(
            &json!({"seq": 1, "terminals": [{"address": "t1", "state": "live", "turn": 2}]}),
            4096,
            8,
        )
        .unwrap();
        l.push(&event(2, "turn", "t1", json!({"turn": 3}))).unwrap();
        assert_eq!(l.live()[0]["turn"], 3);
    }

    // TEST:herdr_events[created_removed_finished_and_lost_terminals]
    #[test]
    fn created_removed_finished_and_lost_terminals() {
        let mut l = lines();
        l.push(&event(
            6,
            "created",
            "t2",
            json!({"address": "t2", "state": "live", "labels": {}}),
        ))
        .unwrap();
        assert_eq!(l.live().len(), 2);
        l.push(&event(
            7,
            "finished",
            "t2",
            json!({"reason": "exit", "exit_code": 0}),
        ))
        .unwrap();
        assert_eq!(l.live().len(), 1, "a finished terminal is not live");
        // A lost terminal is still running: it is live again, with no pid.
        l.push(&event(8, "lost", "t2", json!({}))).unwrap();
        assert_eq!(l.live().len(), 2);
        l.push(&event(9, "removed", "t2", json!({}))).unwrap();
        assert_eq!(l.live().len(), 1);
        // A `labels` event that carries a whole record replaces the terminal.
        l.push(&event(
            10,
            "labels",
            "t1",
            json!({"record": {"address": "t1", "state": "live", "labels": {"a": "b"}}}),
        ))
        .unwrap();
        assert_eq!(l.live()[0]["labels"]["a"], "b");
    }

    // TEST:herdr_events[partial_lines_are_joined]
    #[test]
    fn partial_lines_are_joined() {
        let mut l = lines();
        let line = event(6, "title", "t1", json!({"title": "split"}));
        let (a, b) = line.split_at(17);
        assert_eq!(l.push(a).unwrap(), Pushed::default());
        assert!(l.push(b).unwrap().terminals);
        assert_eq!(l.live()[0]["title"], "split");
        // Two lines in one push, and a line that is not JSON in between.
        let mut both = event(7, "title", "t1", json!({"title": "one"}));
        both.extend_from_slice(b"not json at all\n");
        both.extend(event(8, "title", "t1", json!({"title": "two"})));
        l.push(&both).unwrap();
        assert_eq!(l.live()[0]["title"], "two");
    }

    // TEST:herdr_events[old_events_are_ignored]
    #[test]
    fn old_events_are_ignored() {
        let mut l = lines();
        // The snapshot was at sequence 5: an event at or below it is already in it.
        assert!(
            !l.push(&event(5, "title", "t1", json!({"title": "old"})))
                .unwrap()
                .terminals
        );
        assert!(l.live()[0].get("title").is_none());
        assert!(
            l.push(&event(6, "title", "t1", json!({"title": "new"})))
                .unwrap()
                .terminals
        );
        assert!(
            !l.push(&event(6, "title", "t1", json!({"title": "again"})))
                .unwrap()
                .terminals
        );
        assert_eq!(l.live()[0]["title"], "new");
    }

    // TEST:herdr_events[missed_replaces_everything]
    #[test]
    fn missed_replaces_everything() {
        let mut l = lines();
        let missed = format!(
            "{}\n",
            json!({"method": "missed", "params": {"seq": 40, "terminals": [{"address": "t7", "state": "live"}]}})
        );
        let pushed = l.push(missed.as_bytes()).unwrap();
        assert!(pushed.docs && pushed.terminals && pushed.resynced);
        assert_eq!(l.live()[0]["address"], "t7");
        // The sequence moved on: an event below the new one is ignored.
        assert!(
            !l.push(&event(20, "title", "t7", json!({"title": "x"})))
                .unwrap()
                .terminals
        );
    }

    // TEST:herdr_events[a_document_event_asks_for_the_documents]
    #[test]
    fn a_document_event_asks_for_the_documents() {
        let mut l = lines();
        let pushed = l
            .push(&event(6, "doc", "", json!({"name": "herdr-app"})))
            .unwrap();
        assert!(pushed.docs && !pushed.terminals);
    }

    // TEST:herdr_events[limits_hold]
    #[test]
    fn limits_hold() {
        let empty = json!({"seq": 1, "terminals": []});
        let mut l = EventLines::new(&empty, 64, 2).unwrap();
        // A line that never ends is refused once it passes the limit, before a newline comes.
        assert_eq!(
            l.push(&[b'x'; 100]).unwrap_err().kind,
            ErrorKind::LimitExceeded
        );
        // So is a complete line that is too long.
        let mut l = EventLines::new(&empty, 64, 2).unwrap();
        let mut long = vec![b'x'; 100];
        long.push(b'\n');
        assert_eq!(l.push(&long).unwrap_err().kind, ErrorKind::LimitExceeded);
        // Too many records: in the snapshot, from a creation event and from `missed`.
        let many =
            json!({"seq": 1, "terminals": [{"address": "a"}, {"address": "b"}, {"address": "c"}]});
        assert_eq!(
            EventLines::new(&many, 64, 2).unwrap_err().kind,
            ErrorKind::LimitExceeded
        );
        let two = json!({"seq": 1, "terminals": [{"address": "a"}, {"address": "b"}]});
        let mut l = EventLines::new(&two, 4096, 2).unwrap();
        let created = event(2, "created", "c", json!({"address": "c", "state": "live"}));
        assert_eq!(l.push(&created).unwrap_err().kind, ErrorKind::LimitExceeded);
        let mut l = EventLines::new(&two, 4096, 2).unwrap();
        let missed = format!(
            "{}\n",
            json!({"method": "missed", "params": {"seq": 9, "terminals": [{"address": "a"}, {"address": "b"}, {"address": "c"}]}})
        );
        assert_eq!(
            l.push(missed.as_bytes()).unwrap_err().kind,
            ErrorKind::LimitExceeded
        );
    }
}
