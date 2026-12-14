//! `dgrs bench compare`: puts the summaries of two runs side by side, and refuses when the two were not measured the
//! same way (design section 11). A ratio between two numbers is only worth something when the grid, the credit
//! policy, the probe and the route were the same, so those must match unless the person forces it.

use std::collections::BTreeMap;

use dogr_shell::{ActionRequired, Error, ErrorKind};
use serde_json::{Value, json};

use super::record::SCHEMA;
use super::scenarios::format_value;

/// What identifies a series across two runs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    /// The scenario's name.
    pub scenario: String,
    /// The metric's name.
    pub metric: String,
    /// The history lines of the series.
    pub history_lines: u64,
}

impl Key {
    /// A short text for a person.
    fn label(&self) -> String {
        format!(
            "{} {} history={}",
            self.scenario, self.metric, self.history_lines
        )
    }
}

/// The summary of one series, with everything that says how it was measured.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// The run the summary came from.
    pub run_id: String,
    /// `us` or `bytes`.
    pub unit: String,
    /// The number of counted samples.
    pub count: u64,
    /// The median.
    pub p50: Option<u64>,
    /// The 95th percentile.
    pub p95: Option<u64>,
    /// The 99th percentile.
    pub p99: Option<u64>,
    /// The number of censored samples.
    pub censored: u64,
    /// The size of the terminal the attachments asked for.
    pub grid: String,
    /// When credit went back to the backend.
    pub credit_policy: String,
    /// The probe protocol.
    pub probe: String,
    /// `unix-socket` or `ssh-forward`.
    pub transport: String,
    /// Processes between the library and the backend.
    pub hops: u64,
    /// `herdr` or `rex`.
    pub backend_kind: String,
    /// The backend's version text.
    pub backend_version: String,
    /// The processor the run was measured on.
    pub cpu: String,
}

/// Reads the summaries of one run's output.
///
/// * `text` - JSON Lines as `dgrs bench run` writes them; other record types are skipped.
///
/// Returns the summaries by key (the last one wins when a file holds two runs), and the keys that appeared twice.
/// An error names the line when a line is not JSON or carries another schema.
// TEST:bench_compare[summaries_are_read_and_other_records_skipped]
pub fn read_summaries(text: &str) -> Result<(BTreeMap<Key, Row>, Vec<Key>), Error> {
    let mut rows = BTreeMap::new();
    let mut repeated = Vec::new();
    for (number, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|_| refuse(&format!("line {} is not JSON", number + 1)))?;
        if value["schema"] != SCHEMA {
            return Err(refuse(&format!(
                "line {} does not have the schema {SCHEMA}",
                number + 1
            )));
        }
        if value["type"] != "summary" {
            continue;
        }
        let text_of = |v: &Value| v.as_str().unwrap_or("").to_owned();
        let key = Key {
            scenario: text_of(&value["scenario"]),
            metric: text_of(&value["metric"]),
            history_lines: value["config"]["history_lines"].as_u64().unwrap_or(0),
        };
        let row = Row {
            run_id: text_of(&value["run_id"]),
            unit: text_of(&value["unit"]),
            count: value["count"].as_u64().unwrap_or(0),
            p50: value["p50"].as_u64(),
            p95: value["p95"].as_u64(),
            p99: value["p99"].as_u64(),
            censored: value["censored"].as_u64().unwrap_or(0),
            grid: text_of(&value["config"]["grid"]),
            credit_policy: text_of(&value["config"]["credit_policy"]),
            probe: text_of(&value["config"]["probe"]),
            transport: text_of(&value["transport"]),
            hops: value["config"]["hops"].as_u64().unwrap_or(0),
            backend_kind: text_of(&value["backend"]["kind"]),
            backend_version: text_of(&value["backend"]["version"]),
            cpu: text_of(&value["env"]["cpu"]),
        };
        if rows.insert(key.clone(), row).is_some() {
            repeated.push(key);
        }
    }
    Ok((rows, repeated))
}

/// An error for something the person must change.
///
/// * `text` - what is wrong.
fn refuse(text: &str) -> Error {
    Error::new(ErrorKind::Unsupported, text).with_action(ActionRequired::InvalidInput)
}

/// Two summaries of the same series.
#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    /// What they are summaries of.
    pub key: Key,
    /// The first run's summary.
    pub a: Row,
    /// The second run's summary.
    pub b: Row,
}

/// The result of comparing two runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Comparison {
    /// The series both runs have.
    pub pairs: Vec<Pair>,
    /// Series only the first run has.
    pub only_a: Vec<Key>,
    /// Series only the second run has.
    pub only_b: Vec<Key>,
    /// Things worth knowing that do not stop the comparison.
    pub warnings: Vec<String>,
}

/// Compares two runs.
///
/// * `a` - the summaries of the first run.
/// * `b` - the summaries of the second run.
/// * `force` - compare even when the two were measured differently.
///
/// Returns the comparison. It is an error when the runs have no series in common, or, without `force`, when a common
/// series was measured with a different grid, credit policy, probe protocol or transport.
// TEST:bench_compare[a_different_way_of_measuring_is_refused_unless_forced]
pub fn compare(
    a: &BTreeMap<Key, Row>,
    b: &BTreeMap<Key, Row>,
    force: bool,
) -> Result<Comparison, Error> {
    compare_across(a, b, force, false)
}

/// Compares two runs, optionally across transports: the same backend reached straight on its socket and through an
/// `ssh` forward (what the forward costs), or two backends each reached through one.
///
/// * `a` - the summaries of the first run.
/// * `b` - the summaries of the second run.
/// * `force` - compare even when the two were measured differently.
/// * `across_transport` - accept a difference of transport (and so of hops), which is then the thing compared; it
///   is written as a warning so that nobody reads the numbers as a comparison of backends alone. A difference of
///   grid, credit policy, probe or unit is still refused.
///
/// Returns the comparison, with the same errors as [`compare`].
// TEST:bench_compare[a_comparison_across_transports_needs_the_flag]
pub fn compare_across(
    a: &BTreeMap<Key, Row>,
    b: &BTreeMap<Key, Row>,
    force: bool,
    across_transport: bool,
) -> Result<Comparison, Error> {
    let mut pairs = Vec::new();
    let mut problems = Vec::new();
    let mut warnings = Vec::new();
    for (key, row_a) in a {
        let Some(row_b) = b.get(key) else { continue };
        for (what, left, right) in [
            ("grid", &row_a.grid, &row_b.grid),
            ("credit policy", &row_a.credit_policy, &row_b.credit_policy),
            ("probe", &row_a.probe, &row_b.probe),
            ("transport", &row_a.transport, &row_b.transport),
            ("unit", &row_a.unit, &row_b.unit),
        ] {
            if left == right {
                continue;
            }
            if what == "transport" && across_transport {
                warnings.push(format!(
                    "{}: across transports ({left} and {right}); the difference includes what the transport adds",
                    key.label()
                ));
                continue;
            }
            problems.push(format!(
                "{}: {what} differs ({left} and {right})",
                key.label()
            ));
        }
        if row_a.hops != row_b.hops {
            warnings.push(format!(
                "{}: the routes have {} and {} processes between the library and the backend",
                key.label(),
                row_a.hops,
                row_b.hops
            ));
        }
        pairs.push(Pair {
            key: key.clone(),
            a: row_a.clone(),
            b: row_b.clone(),
        });
    }
    if pairs.is_empty() {
        return Err(refuse("the two runs have no scenario in common"));
    }
    if !problems.is_empty() && !force {
        return Err(refuse(&format!(
            "the two runs were not measured the same way (use --force to compare anyway): {}",
            problems.join("; ")
        )));
    }
    warnings.extend(problems.into_iter().map(|p| format!("forced: {p}")));
    let first = &pairs[0];
    if first.a.cpu != first.b.cpu {
        warnings.push("the two runs were measured on different processors".to_owned());
    }
    if first.a.backend_kind == first.b.backend_kind
        && first.a.backend_version != first.b.backend_version
    {
        warnings.push(format!(
            "the two {} backends have different versions ({} and {})",
            first.a.backend_kind, first.a.backend_version, first.b.backend_version
        ));
    }
    Ok(Comparison {
        pairs,
        only_a: a.keys().filter(|k| !b.contains_key(*k)).cloned().collect(),
        only_b: b.keys().filter(|k| !a.contains_key(*k)).cloned().collect(),
        warnings,
    })
}

/// Formats one value for the table.
///
/// * `unit` - `us` or `bytes`.
/// * `value` - the value, when there is one.
fn show(unit: &str, value: Option<u64>) -> String {
    match (unit, value) {
        (_, None) => "-".to_owned(),
        (_, Some(v)) => format_value(unit, v),
    }
}

/// The ratio of the second value to the first, as a text.
///
/// * `a` - the first value.
/// * `b` - the second value.
fn ratio(a: Option<u64>, b: Option<u64>) -> String {
    match (a, b) {
        (Some(a), Some(b)) if a > 0 => format!("{:.2}x", b as f64 / a as f64),
        _ => "-".to_owned(),
    }
}

/// Draws the comparison as a table for a person.
///
/// * `comparison` - the comparison.
/// * `label_a` - the name of the first run (its backend and version).
/// * `label_b` - the name of the second run.
// TEST:bench_compare[the_table_and_the_json_say_the_same]
pub fn render_table(comparison: &Comparison, label_a: &str, label_b: &str) -> String {
    let mut rows: Vec<[String; 8]> = vec![[
        "series".into(),
        format!("p50 {label_a}"),
        format!("p50 {label_b}"),
        "b/a".into(),
        format!("p95 {label_a}"),
        format!("p95 {label_b}"),
        format!("p99 {label_a}"),
        format!("p99 {label_b}"),
    ]];
    for pair in &comparison.pairs {
        let unit = pair.a.unit.as_str();
        rows.push([
            pair.key.label(),
            show(unit, pair.a.p50),
            show(unit, pair.b.p50),
            ratio(pair.a.p50, pair.b.p50),
            show(unit, pair.a.p95),
            show(unit, pair.b.p95),
            show(unit, pair.a.p99),
            show(unit, pair.b.p99),
        ]);
    }
    let widths: Vec<usize> = (0..8)
        .map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0))
        .collect();
    let mut text = String::new();
    for row in &rows {
        let cells: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(c, cell)| format!("{cell:<width$}", width = widths[c]))
            .collect();
        text.push_str(cells.join("  ").trim_end());
        text.push('\n');
    }
    for key in &comparison.only_a {
        text.push_str(&format!("only in {label_a}: {}\n", key.label()));
    }
    for key in &comparison.only_b {
        text.push_str(&format!("only in {label_b}: {}\n", key.label()));
    }
    text
}

/// The comparison as JSON, for scripts.
///
/// * `comparison` - the comparison.
// TEST:bench_compare[the_table_and_the_json_say_the_same]
pub fn to_json(comparison: &Comparison) -> Value {
    let side = |row: &Row| {
        json!({
            "run_id": row.run_id,
            "backend": {"kind": row.backend_kind, "version": row.backend_version},
            "count": row.count,
            "censored": row.censored,
            "p50": row.p50,
            "p95": row.p95,
            "p99": row.p99,
        })
    };
    let key = |key: &Key| {
        json!({
            "scenario": key.scenario,
            "metric": key.metric,
            "history_lines": key.history_lines,
        })
    };
    let rows: Vec<Value> = comparison
        .pairs
        .iter()
        .map(|pair| {
            let mut value = key(&pair.key);
            value["unit"] = json!(pair.a.unit);
            value["a"] = side(&pair.a);
            value["b"] = side(&pair.b);
            value["ratio_p50"] = match (pair.a.p50, pair.b.p50) {
                (Some(a), Some(b)) if a > 0 => json!(b as f64 / a as f64),
                _ => Value::Null,
            };
            value
        })
        .collect();
    json!({
        "schema": "dogr-shell.compare/1",
        "rows": rows,
        "only_a": comparison.only_a.iter().map(key).collect::<Vec<_>>(),
        "only_b": comparison.only_b.iter().map(key).collect::<Vec<_>>(),
        "warnings": comparison.warnings,
    })
}

/// The name of a run for the table: backend kind and version.
///
/// * `rows` - the run's summaries.
pub fn label_of(rows: &BTreeMap<Key, Row>) -> String {
    rows.values().next().map_or_else(
        || "-".to_owned(),
        |r| format!("{} {}", r.backend_kind, r.backend_version),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A summary line.
    ///
    /// * `kind` - `herdr` or `rex`.
    /// * `grid` - the grid text.
    /// * `p50` - the median in microseconds.
    fn summary(kind: &str, grid: &str, p50: u64) -> String {
        json!({
            "schema": SCHEMA, "type": "summary", "run_id": format!("run-{kind}"),
            "scenario": "echo_latency", "metric": "echo", "unit": "us",
            "config": {"history_lines": 0, "grid": grid, "credit_policy": "on_take",
                       "hops": 0, "probe": "dgr-probe/1", "settle_ms": 100},
            "backend": {"kind": kind, "version": "1.0", "revision": null},
            "transport": "unix-socket", "env": {"os": "macos", "arch": "aarch64", "cpu": "X"},
            "count": 200, "censored": 0, "p50": p50, "p95": p50 * 2, "p99": p50 * 3,
        })
        .to_string()
    }

    /// Reads the summaries of a text.
    fn read(text: &str) -> BTreeMap<Key, Row> {
        read_summaries(text).unwrap().0
    }

    /// Sample and skipped records are skipped; a line that is not JSON, or has another schema, names its number.
    // TEST:bench_compare[summaries_are_read_and_other_records_skipped]
    #[test]
    fn summaries_are_read_and_other_records_skipped() {
        let sample = json!({"schema": SCHEMA, "type": "sample", "scenario": "echo_latency"});
        let text = format!("{sample}\n{}\n", summary("herdr", "100x30", 120));
        let rows = read(&text);
        assert_eq!(rows.len(), 1);
        let row = rows.values().next().unwrap();
        assert_eq!((row.p50, row.backend_kind.as_str()), (Some(120), "herdr"));
        let error = read_summaries("{\"schema\":\"other/1\"}\n").unwrap_err();
        assert!(error.message.contains("line 1"), "{}", error.message);
        let error = read_summaries("not json\n").unwrap_err();
        assert!(error.message.contains("not JSON"));
        // Two runs in one file: the last wins and the key is reported.
        let twice = format!(
            "{}\n{}\n",
            summary("herdr", "100x30", 1),
            summary("herdr", "100x30", 2)
        );
        let (rows, repeated) = read_summaries(&twice).unwrap();
        assert_eq!(rows.values().next().unwrap().p50, Some(2));
        assert_eq!(repeated.len(), 1);
    }

    /// A different grid is refused; `force` compares anyway and says so.
    // TEST:bench_compare[a_different_way_of_measuring_is_refused_unless_forced]
    #[test]
    fn a_different_way_of_measuring_is_refused_unless_forced() {
        let a = read(&summary("herdr", "100x30", 100));
        let same = read(&summary("rex", "100x30", 150));
        let other = read(&summary("rex", "120x40", 150));
        assert!(compare(&a, &same, false).is_ok());
        let error = compare(&a, &other, false).unwrap_err();
        assert_eq!(error.action, Some(ActionRequired::InvalidInput));
        assert!(error.message.contains("grid differs"), "{}", error.message);
        let forced = compare(&a, &other, true).unwrap();
        assert!(forced.warnings.iter().any(|w| w.starts_with("forced: ")));
        // No series in common is an error even when forced.
        let none = BTreeMap::new();
        assert!(compare(&a, &none, true).is_err());
    }

    /// A different transport is refused until the person says it is the thing compared; then it is a warning, and a
    /// different grid is still refused.
    // TEST:bench_compare[a_comparison_across_transports_needs_the_flag]
    #[test]
    fn a_comparison_across_transports_needs_the_flag() {
        let a = read(&summary("herdr", "100x30", 100));
        let forwarded = summary("herdr", "100x30", 160).replace("unix-socket", "ssh-forward");
        let b = read(&forwarded);
        let error = compare(&a, &b, false).unwrap_err();
        assert!(
            error.message.contains("transport differs"),
            "{}",
            error.message
        );
        let across = compare_across(&a, &b, false, true).unwrap();
        assert!(
            across
                .warnings
                .iter()
                .any(|w| w.contains("across transports (unix-socket and ssh-forward)")),
            "{:?}",
            across.warnings
        );
        // The flag opens one door only: the grid must still match.
        let other = read(&forwarded.replace("100x30", "120x40"));
        let error = compare_across(&a, &other, false, true).unwrap_err();
        assert!(error.message.contains("grid differs"), "{}", error.message);
    }

    /// The table has the ratio and the JSON has the same numbers.
    // TEST:bench_compare[the_table_and_the_json_say_the_same]
    #[test]
    fn the_table_and_the_json_say_the_same() {
        let a = read(&summary("herdr", "100x30", 1_000));
        let b = read(&summary("rex", "100x30", 1_500));
        let comparison = compare(&a, &b, false).unwrap();
        let table = render_table(&comparison, "herdr", "rex");
        assert!(table.contains("echo_latency echo history=0"), "{table}");
        assert!(table.contains("1.0 ms"), "{table}");
        assert!(table.contains("1.5 ms"), "{table}");
        assert!(table.contains("1.50x"), "{table}");
        let json = to_json(&comparison);
        assert_eq!(json["schema"], "dogr-shell.compare/1");
        assert_eq!(json["rows"][0]["a"]["p50"], 1_000);
        assert_eq!(json["rows"][0]["b"]["p50"], 1_500);
        assert_eq!(json["rows"][0]["ratio_p50"], 1.5);
        assert_eq!(label_of(&a), "herdr 1.0");
    }
}
