//! The records a benchmark writes (design section 11): JSON Lines, one object per sample, one summary per series.
//!
//! A record carries everything that decides whether two numbers may be compared (the configuration, the backend, the
//! route, the probe protocol) and what was lost on the way (`loss`). It never carries terminal text, paths, hosts or
//! user names: the probe prints generated data only, and the facts about the machine are the system's own names.

use std::borrow::Cow;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use dogr_shell::{BackendInfo, BackendKind, Size};
use serde_json::{Map, Value, json};

use super::stats::{Summary, summarize};

/// The name and version of the record format.
pub const SCHEMA: &str = "dogr-shell.bench/1";

/// What was lost around one sample, or around a whole series (a sum of its samples).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Loss {
    /// Requests the benchmark sent.
    pub sent: u32,
    /// Replies it received for them.
    pub received: u32,
    /// Inputs the library refused (`Full` or `Unsupported`).
    pub inputs_rejected: u32,
    /// Inputs the backend reported as failed (`InputFailed` items).
    pub input_failed: u32,
    /// Samples cut short because the attachment ended.
    pub ended_early: u32,
}

impl Loss {
    /// Adds another loss to this one.
    ///
    /// * `other` - what to add.
    pub fn add(&mut self, other: &Loss) {
        self.sent += other.sent;
        self.received += other.received;
        self.inputs_rejected += other.inputs_rejected;
        self.input_failed += other.input_failed;
        self.ended_early += other.ended_early;
    }

    /// The JSON form of the loss.
    fn to_json(self) -> Value {
        json!({
            "sent": self.sent,
            "received": self.received,
            "inputs_rejected": self.inputs_rejected,
            "input_failed": self.input_failed,
            "ended_early": self.ended_early,
        })
    }
}

/// How one sample ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The value was measured.
    Ok,
    /// Nothing arrived in time; the value is the time waited, a lower bound (a censored sample).
    Timeout,
    /// The attachment ended before the sample finished; there is no value.
    Ended,
    /// The backend refused the step (for example a size change when another viewer owns the size); no value.
    Refused(String),
    /// The input did not have the thing to measure (for example no ready offset); no value.
    Missing(String),
    /// What arrived was not what was sent (`input_integrity`): the thing measured happened, but wrongly; no value,
    /// because a time to a wrong result is not a time to anything.
    Wrong(String),
}

impl Outcome {
    /// The text written in the record's `outcome` field.
    pub fn text(&self) -> String {
        match self {
            Outcome::Ok => "ok".to_owned(),
            Outcome::Timeout => "timeout".to_owned(),
            Outcome::Ended => "ended".to_owned(),
            Outcome::Refused(why) => format!("refused:{why}"),
            Outcome::Missing(why) => format!("missing:{why}"),
            Outcome::Wrong(what) => format!("wrong:{what}"),
        }
    }
}

/// One measured sample.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// The value in the series' unit, when there is one.
    pub value: Option<u64>,
    /// How it ended.
    pub outcome: Outcome,
    /// Whether it is a warm-up sample (written, but left out of the summary).
    pub warmup: bool,
    /// What was lost around it.
    pub loss: Loss,
    /// Extra numbers of this scenario (written as `extra`).
    pub extra: Map<String, Value>,
}

impl Sample {
    /// A measured sample.
    ///
    /// * `value` - the measured value.
    /// * `warmup` - whether it is a warm-up sample.
    pub fn measured(value: u64, warmup: bool) -> Sample {
        Sample {
            value: Some(value),
            outcome: Outcome::Ok,
            warmup,
            loss: Loss::default(),
            extra: Map::new(),
        }
    }

    /// A sample that could not be measured.
    ///
    /// * `value` - the lower bound for a timeout, none otherwise.
    /// * `outcome` - why.
    /// * `warmup` - whether it is a warm-up sample.
    pub fn failed(value: Option<u64>, outcome: Outcome, warmup: bool) -> Sample {
        Sample {
            value,
            outcome,
            warmup,
            loss: Loss::default(),
            extra: Map::new(),
        }
    }

    /// Whether the value is only a lower bound.
    pub fn censored(&self) -> bool {
        self.outcome == Outcome::Timeout
    }
}

/// All samples of one metric in one configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    /// The scenario's name.
    pub scenario: &'static str,
    /// The metric's name (a scenario that runs with a count in it, such as `scale`, makes its names at run time).
    pub metric: Cow<'static, str>,
    /// The unit of the values: `us` (microseconds) or `bytes`.
    pub unit: &'static str,
    /// The history lines the attachments asked for.
    pub history_lines: usize,
    /// The snapshot version the backend sent, when it sent a snapshot.
    pub snapshot_version: Option<u16>,
    /// The samples in the order they were taken.
    pub samples: Vec<Sample>,
    /// Why this metric cannot be measured on this backend, when it cannot; the series is then written as one
    /// `skipped` record and has no samples.
    pub skipped: Option<String>,
}

impl Series {
    /// Starts an empty series.
    ///
    /// * `scenario` - the scenario's name.
    /// * `metric` - the metric's name.
    /// * `unit` - `us` or `bytes`.
    /// * `history_lines` - the history lines asked for.
    pub fn new(
        scenario: &'static str,
        metric: impl Into<Cow<'static, str>>,
        unit: &'static str,
        history_lines: usize,
    ) -> Series {
        Series {
            scenario,
            metric: metric.into(),
            unit,
            history_lines,
            snapshot_version: None,
            samples: Vec::new(),
            skipped: None,
        }
    }

    /// The numbers of the samples that count (not warm-up, with a value). A censored sample counts at the time it
    /// waited, so a slow backend cannot look faster by timing out.
    pub fn counted_values(&self) -> Vec<u64> {
        self.samples
            .iter()
            .filter(|s| !s.warmup)
            .filter_map(|s| s.value)
            .collect()
    }

    /// The percentiles of the counted values, when there are any.
    // TEST:bench_stats[percentiles_are_nearest_rank]
    pub fn summary(&self) -> Option<Summary> {
        summarize(&self.counted_values())
    }
}

/// What the run is, repeated in every record so a line stands on its own.
#[derive(Debug, Clone)]
pub struct Header {
    /// The run's id, `<UTC time>-<4 hex>`.
    pub run_id: String,
    /// What the backend said it is.
    pub backend: BackendInfo,
    /// The kind of path to the backend (`unix-socket` or `ssh-forward`).
    pub transport: &'static str,
    /// Processes between the library and the backend.
    pub hops: u32,
    /// The size the attachments asked for.
    pub grid: Size,
    /// Milliseconds the harness waits between samples.
    pub settle_ms: u64,
    /// The probe protocol's name and version.
    pub probe: &'static str,
}

impl Header {
    /// The `config` object of a record.
    ///
    /// * `history_lines` - the history lines of the series.
    fn config(&self, history_lines: usize) -> Value {
        json!({
            "history_lines": history_lines,
            "grid": format!("{}x{}", self.grid.cols, self.grid.rows),
            "credit_policy": "on_take",
            "hops": self.hops,
            "probe": self.probe,
            "settle_ms": self.settle_ms,
        })
    }

    /// The `backend` object of a record.
    fn backend(&self) -> Value {
        let kind = match self.backend.kind {
            BackendKind::Herdr => "herdr",
            BackendKind::DogrBackend => "dogr_backend",
            BackendKind::Rex => "rex",
            // A backend the library adds later: `compare` still reads the file, the kind just has no name yet.
            _ => "other",
        };
        json!({
            "kind": kind,
            "version": self.backend.version,
            "revision": self.backend.revision,
        })
    }
}

/// Writes records as JSON Lines.
pub struct Recorder<'a> {
    /// The facts every record repeats.
    header: Header,
    /// The system facts (`env`), read once.
    env: Value,
    /// Where the lines go.
    out: &'a mut dyn Write,
}

impl<'a> Recorder<'a> {
    /// Makes a recorder.
    ///
    /// * `header` - the facts every record repeats.
    /// * `out` - where the lines go.
    pub fn new(header: Header, out: &'a mut dyn Write) -> Recorder<'a> {
        Recorder {
            header,
            env: environment(),
            out,
        }
    }

    /// The facts the recorder repeats.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// Writes one line and flushes it, so an interrupted run still leaves what it measured.
    ///
    /// * `value` - the record.
    fn line(&mut self, value: &Value) -> std::io::Result<()> {
        let text = serde_json::to_string(value).map_err(std::io::Error::other)?;
        writeln!(self.out, "{text}")?;
        self.out.flush()
    }

    /// The fields every record has, as an object to add to.
    ///
    /// * `kind` - `sample`, `summary` or `skipped`.
    /// * `series` - the series the record is about.
    fn base(&self, kind: &str, series: &Series) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("schema".into(), json!(SCHEMA));
        map.insert("type".into(), json!(kind));
        map.insert("run_id".into(), json!(self.header.run_id));
        map.insert("scenario".into(), json!(series.scenario));
        map.insert("metric".into(), json!(series.metric));
        map.insert("config".into(), self.header.config(series.history_lines));
        map.insert("backend".into(), self.header.backend());
        map.insert("transport".into(), json!(self.header.transport));
        map.insert("snapshot_version".into(), json!(series.snapshot_version));
        map.insert("env".into(), self.env.clone());
        map
    }

    /// Writes every sample of a series and then its summary.
    ///
    /// * `series` - the finished series.
    ///
    /// Returns an error when the output cannot be written.
    // TEST:bench_record[a_series_is_written_as_samples_then_a_summary]
    pub fn write_series(&mut self, series: &Series) -> std::io::Result<()> {
        for (index, sample) in series.samples.iter().enumerate() {
            let mut map = self.base("sample", series);
            map.insert("index".into(), json!(index));
            map.insert("unit".into(), json!(series.unit));
            map.insert("value".into(), json!(sample.value));
            map.insert("censored".into(), json!(sample.censored()));
            map.insert("warmup".into(), json!(sample.warmup));
            map.insert("outcome".into(), json!(sample.outcome.text()));
            map.insert("loss".into(), sample.loss.to_json());
            map.insert("extra".into(), Value::Object(sample.extra.clone()));
            self.line(&Value::Object(map))?;
        }
        let summary = self.summary_record(series);
        self.line(&summary)
    }

    /// Builds the summary record of a series.
    ///
    /// * `series` - the finished series.
    // TEST:bench_record[a_series_is_written_as_samples_then_a_summary]
    pub fn summary_record(&self, series: &Series) -> Value {
        let mut map = self.base("summary", series);
        let counted: Vec<&Sample> = series.samples.iter().filter(|s| !s.warmup).collect();
        let mut loss = Loss::default();
        for sample in &counted {
            loss.add(&sample.loss);
        }
        map.insert("unit".into(), json!(series.unit));
        map.insert(
            "warmup".into(),
            json!(series.samples.iter().filter(|s| s.warmup).count()),
        );
        map.insert(
            "censored".into(),
            json!(counted.iter().filter(|s| s.censored()).count()),
        );
        map.insert(
            "refused".into(),
            json!(
                counted
                    .iter()
                    .filter(|s| matches!(s.outcome, Outcome::Refused(_)))
                    .count()
            ),
        );
        map.insert(
            "failed".into(),
            json!(
                counted
                    .iter()
                    .filter(|s| matches!(s.outcome, Outcome::Ended | Outcome::Missing(_)))
                    .count()
            ),
        );
        // Samples whose result was not what was sent; kept apart from `failed` because it is a finding about the
        // backend (`input_integrity`), not a run that did not work.
        map.insert(
            "wrong".into(),
            json!(
                counted
                    .iter()
                    .filter(|s| matches!(s.outcome, Outcome::Wrong(_)))
                    .count()
            ),
        );
        map.insert("loss".into(), loss.to_json());
        // Attach attempts the backend refused before one worked (see `Case::attach_timed`); not part of any time.
        map.insert(
            "attach_conflicts".into(),
            json!(
                counted
                    .iter()
                    .filter_map(|s| s.extra.get("attach_conflicts").and_then(Value::as_u64))
                    .sum::<u64>()
            ),
        );
        match series.summary() {
            Some(s) => {
                map.insert("count".into(), json!(s.count));
                map.insert("min".into(), json!(s.min));
                map.insert("p50".into(), json!(s.p50));
                map.insert("p95".into(), json!(s.p95));
                map.insert("p99".into(), json!(s.p99));
                map.insert("max".into(), json!(s.max));
            }
            None => {
                map.insert("count".into(), json!(0));
            }
        }
        Value::Object(map)
    }

    /// Writes a record that says a scenario was not run on this backend, and why.
    ///
    /// * `series` - the series that would have been measured (it has no samples).
    /// * `reason` - why it was skipped.
    ///
    /// Returns an error when the output cannot be written.
    // TEST:bench_record[a_skipped_series_says_why]
    pub fn write_skipped(&mut self, series: &Series, reason: &str) -> std::io::Result<()> {
        let mut map = self.base("skipped", series);
        map.insert("reason".into(), json!(reason));
        self.line(&Value::Object(map))
    }
}

/// The system facts of a record: operating system, architecture, processor name.
// TEST:bench_record[the_environment_has_no_personal_facts]
pub fn environment() -> Value {
    json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cpu": cpu_name(),
    })
}

/// The processor's marketing name, or `unknown`.
fn cpu_name() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("sysctl")
            .args(["-n", "machdep.cpu.brand_string"])
            .output()
        {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !text.is_empty() {
                return text;
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/cpuinfo")
            && let Some(line) = text.lines().find(|l| l.starts_with("model name"))
            && let Some((_, name)) = line.split_once(':')
        {
            return name.trim().to_owned();
        }
    }
    "unknown".to_owned()
}

/// Formats seconds since the Unix epoch as `yyyymmddThhmmssZ` (UTC), without a date library.
///
/// * `secs` - seconds since 1970-01-01T00:00:00Z.
// TEST:bench_record[utc_stamps_are_right]
pub fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rest = secs % 86_400;
    // Civil date from a day count (Howard Hinnant's algorithm), valid for every date this tool will see.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// Some entropy from the clock and the process id; enough to tell two runs and two nonces apart, not for secrets.
pub fn entropy() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    // One round of splitmix64 so that two calls a nanosecond apart look unrelated.
    let mut x = nanos ^ (u64::from(std::process::id()) << 32);
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// A random lowercase hex text.
///
/// * `len` - how many digits, at most 16.
pub fn entropy_hex(len: usize) -> String {
    let text = format!("{:016x}", entropy());
    text[..len.min(16)].to_owned()
}

/// Makes a run id: the UTC time and four hex digits.
// TEST:bench_record[utc_stamps_are_right]
pub fn new_run_id() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!("{}-{:04x}", utc_stamp(secs), entropy() & 0xffff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dogr_shell::fixture::samples;
    use dogr_shell::{Backend, FixtureBackend};

    /// A header over the stub herdr backend.
    fn header() -> Header {
        let info = FixtureBackend::new(samples::herdr_like()).info().unwrap();
        Header {
            run_id: "20261209T010101Z-abcd".into(),
            backend: info,
            transport: "unix-socket",
            hops: 0,
            grid: Size {
                cols: 100,
                rows: 30,
            },
            settle_ms: 100,
            probe: "dgr-probe/1",
        }
    }

    /// A series with a warm-up sample, two values, a timeout and a refusal.
    fn series() -> Series {
        let mut series = Series::new("echo_latency", "echo", "us", 0);
        series.samples.push(Sample::measured(900, true));
        series.samples.push(Sample::measured(100, false));
        series.samples.push(Sample::measured(300, false));
        series
            .samples
            .push(Sample::failed(Some(10_000_000), Outcome::Timeout, false));
        series.samples.push(Sample::failed(
            None,
            Outcome::Refused("not_owner".into()),
            false,
        ));
        series
    }

    /// Samples come first, then one summary that leaves out the warm-up and the refusal and counts the timeout.
    // TEST:bench_record[a_series_is_written_as_samples_then_a_summary]
    #[test]
    fn a_series_is_written_as_samples_then_a_summary() {
        let mut out = Vec::new();
        Recorder::new(header(), &mut out)
            .write_series(&series())
            .unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 6);
        assert!(lines[..5].iter().all(|l| l["type"] == "sample"));
        assert_eq!(lines[0]["warmup"], true);
        assert_eq!(lines[3]["censored"], true);
        assert_eq!(lines[3]["outcome"], "timeout");
        assert_eq!(lines[4]["value"], Value::Null);
        assert_eq!(lines[4]["outcome"], "refused:not_owner");
        let summary = &lines[5];
        assert_eq!(summary["type"], "summary");
        assert_eq!(summary["schema"], SCHEMA);
        assert_eq!(summary["count"], 3);
        assert_eq!(summary["attach_conflicts"], 0);
        assert_eq!(summary["warmup"], 1);
        assert_eq!(summary["censored"], 1);
        assert_eq!(summary["refused"], 1);
        assert_eq!(summary["wrong"], 0);
        assert_eq!(summary["min"], 100);
        assert_eq!(summary["p50"], 300);
        assert_eq!(summary["max"], 10_000_000);
        assert_eq!(summary["config"]["grid"], "100x30");
        assert_eq!(summary["config"]["credit_policy"], "on_take");
        assert_eq!(summary["config"]["probe"], "dgr-probe/1");
        assert_eq!(summary["backend"]["kind"], "herdr");
        assert_eq!(summary["transport"], "unix-socket");
    }

    /// A wrong result has no value, is counted apart from the failed and the refused, and keeps its reason.
    // TEST:bench_record[a_wrong_result_is_counted_apart]
    #[test]
    fn a_wrong_result_is_counted_apart() {
        let mut series = Series::new("input_integrity", "ascii", "us", 0);
        series.samples.push(Sample::measured(200, false));
        series.samples.push(Sample::failed(
            None,
            Outcome::Wrong("altered".into()),
            false,
        ));
        series.samples.push(Sample::failed(
            None,
            Outcome::Refused("unsupported".into()),
            false,
        ));
        let mut out = Vec::new();
        Recorder::new(header(), &mut out)
            .write_series(&series)
            .unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[1]["outcome"], "wrong:altered");
        assert_eq!(lines[1]["value"], Value::Null);
        assert_eq!(lines[1]["censored"], false);
        let summary = &lines[3];
        assert_eq!(summary["wrong"], 1);
        assert_eq!(summary["refused"], 1);
        assert_eq!(summary["failed"], 0);
        assert_eq!(summary["count"], 1);
    }

    /// A skipped scenario is one record with the reason, and no numbers.
    // TEST:bench_record[a_skipped_series_says_why]
    #[test]
    fn a_skipped_series_says_why() {
        let mut out = Vec::new();
        let empty = Series::new("ready_offset", "ready_offset", "bytes", 0);
        Recorder::new(header(), &mut out)
            .write_skipped(&empty, "herdr-core sends no restore snapshot")
            .unwrap();
        let line: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(line["type"], "skipped");
        assert_eq!(line["reason"], "herdr-core sends no restore snapshot");
        assert!(line.get("value").is_none());
    }

    /// The system facts are only the operating system, the architecture and the processor.
    // TEST:bench_record[the_environment_has_no_personal_facts]
    #[test]
    fn the_environment_has_no_personal_facts() {
        let env = environment();
        let mut keys: Vec<&String> = env.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(keys, ["arch", "cpu", "os"]);
    }

    /// The date arithmetic agrees with known dates, a leap day included.
    // TEST:bench_record[utc_stamps_are_right]
    #[test]
    fn utc_stamps_are_right() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        assert_eq!(utc_stamp(951_782_400), "20000229T000000Z");
        assert_eq!(utc_stamp(1_800_000_000), "20270115T080000Z");
        assert_eq!(utc_stamp(1_796_778_061), "20261209T010101Z");
        let id = new_run_id();
        assert_eq!(id.len(), "20261209T010101Z-abcd".len());
    }
}
