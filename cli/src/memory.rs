//! Resident memory of the processes of a run, read from the system's process table (design section 12.2, `scale`).
//!
//! A number of the benchmark is the memory the *client* needs (this tool and the helper it starts) and the memory the
//! *backend* needs (herdr-core's daemon and its terminal holders, or Rex's server). Both come from one `ps` call, so
//! the numbers are of one moment. The reading is the resident set size the system reports: it counts what the
//! allocator has kept as well as what is in use, so a later reading can only fall when the system took pages back.
//! Read it as a high-water mark and compare readings of one run with each other, not with a number of another tool.
//!
//! The terminals' own programs (the shell, the probe) are not counted for either backend: they belong to the
//! terminal, not to the way it is reached, and they are the same on both.

use std::process::Command;

use dogr_shell::BackendKind;

/// One row of the process table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The process id.
    pub pid: u32,
    /// The id of its parent.
    pub ppid: u32,
    /// Its resident set size in KiB, as `ps` reports it.
    pub rss_kib: u64,
    /// Its command line.
    pub command: String,
}

/// What the memory of a run was at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    /// Resident bytes of this process and everything below it (the helper a backend's connection starts).
    pub client: u64,
    /// Resident bytes of the backend's own processes that were not there before the instance started, or `None` when
    /// the run has no list of what was there before (a backend that was already running).
    pub server: Option<u64>,
}

/// Reads the process table with one `ps` call.
///
/// Returns the rows, or none when `ps` cannot be run (a system without it): a reading then says zero, which a
/// reader sees at once in the record.
pub fn table() -> Vec<Row> {
    let Ok(out) = Command::new("ps")
        .args(["-axo", "pid=,ppid=,rss=,command="])
        .output()
    else {
        return Vec::new();
    };
    parse_table(&String::from_utf8_lossy(&out.stdout))
}

/// Turns the output of `ps -axo pid=,ppid=,rss=,command=` into rows. A line that does not start with three numbers is
/// skipped.
///
/// * `text` - the output.
// TEST:bench_scenarios[the_process_table_is_read_and_its_tree_followed]
pub fn parse_table(text: &str) -> Vec<Row> {
    text.lines()
        .filter_map(|line| {
            let mut rest = line.trim_start();
            let mut numbers = [0u64; 3];
            for number in &mut numbers {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                *number = rest[..end].parse().ok()?;
                rest = rest[end..].trim_start();
            }
            Some(Row {
                pid: u32::try_from(numbers[0]).ok()?,
                ppid: u32::try_from(numbers[1]).ok()?,
                rss_kib: numbers[2],
                command: rest.trim_end().to_owned(),
            })
        })
        .collect()
}

/// The ids of a process and of everything below it (children, their children and so on).
///
/// * `rows` - the process table.
/// * `root` - the process id to start from; it is the first of the result.
// TEST:bench_scenarios[the_process_table_is_read_and_its_tree_followed]
pub fn tree(rows: &[Row], root: u32) -> Vec<u32> {
    let mut found = vec![root];
    let mut next = 0;
    while next < found.len() {
        let parent = found[next];
        next += 1;
        for row in rows {
            if row.ppid == parent && !found.contains(&row.pid) {
                found.push(row.pid);
            }
        }
    }
    found
}

/// Whether a command line is `ssh` or `sshd` itself. A forward of a backend's socket names that socket in its own
/// arguments (`ssh -L <local>:<.../herdr-core/...sock>`), which must not make it count as the backend.
///
/// * `command` - the command line.
// TEST:bench_scenarios[the_backend_processes_are_told_by_their_command_lines]
fn is_ssh_command(command: &str) -> bool {
    let program = command.split_whitespace().next().unwrap_or_default();
    let name = program.rsplit('/').next().unwrap_or_default();
    name == "ssh" || name == "sshd" || name.starts_with("sshd-")
}

/// Whether a command line is one of herdr-core's processes: the daemon, a terminal's holder or the `connect` helper.
///
/// * `command` - the command line.
// TEST:bench_scenarios[the_backend_processes_are_told_by_their_command_lines]
pub fn is_core_command(command: &str) -> bool {
    !is_ssh_command(command)
        && (command.contains("herdr-core")
            || command.contains("/hc ")
            || command.contains("hc connect"))
}

/// Whether a command line is one of dogr-backend's processes: the daemon (`dogr-backend`), the `dgrn` command or the
/// `connect` helper. Its sockets sit in a folder of the same name, so a process that names the socket counts too.
///
/// * `command` - the command line.
// TEST:bench_scenarios[the_backend_processes_are_told_by_their_command_lines]
pub fn is_dogr_backend_command(command: &str) -> bool {
    !is_ssh_command(command)
        && (command.contains("dogr-backend")
            || command.contains("/dgrn ")
            || command.contains("dgrn connect"))
}

/// Whether a command line is a Rex server process.
///
/// * `command` - the command line.
// TEST:bench_scenarios[the_backend_processes_are_told_by_their_command_lines]
pub fn is_rex_command(command: &str) -> bool {
    !is_ssh_command(command)
        && (command.contains("rex server run") || command.contains("Rex Server.rex"))
}

/// The processes of a backend that are on the machine now: the ones its own command lines name.
///
/// * `kind` - the backend.
/// * `rows` - the process table.
pub fn backend_pids(kind: BackendKind, rows: &[Row]) -> Vec<u32> {
    rows.iter()
        .filter(|row| match kind {
            BackendKind::Herdr => is_core_command(&row.command),
            BackendKind::DogrBackend => is_dogr_backend_command(&row.command),
            BackendKind::Rex => is_rex_command(&row.command),
            // A backend added later has no command line known here, so no process is claimed for it.
            _ => false,
        })
        .map(|row| row.pid)
        .collect()
}

/// The resident bytes of some processes.
///
/// * `rows` - the process table.
/// * `pids` - the processes to add up; one that is not in the table counts nothing.
// TEST:bench_scenarios[the_process_table_is_read_and_its_tree_followed]
pub fn resident_bytes(rows: &[Row], pids: &[u32]) -> u64 {
    rows.iter()
        .filter(|row| pids.contains(&row.pid))
        .map(|row| row.rss_kib * 1024)
        .sum()
}

/// Whether a command line is the helper a client starts to reach a backend (herdr-core's `connect`), which is part of
/// the client and not of the backend.
///
/// * `kind` - the backend.
/// * `command` - the command line.
// TEST:bench_scenarios[a_memory_reading_names_its_two_sides]
fn is_connection_helper(kind: BackendKind, command: &str) -> bool {
    kind.speaks_herdr() && command.split_whitespace().any(|word| word == "connect")
}

/// Reads the memory of this process, of what it started and of the backend's own processes, at this moment.
///
/// * `kind` - the backend (which command lines count as its own).
/// * `baseline` - the backend processes that were there before the instance of this run started; `None` when the
///   backend was already running and its processes cannot be told from other people's.
///
/// Returns the reading (see [`read_from`]).
// TEST:bench_scenarios[a_memory_reading_names_its_two_sides]
pub fn read(kind: BackendKind, baseline: Option<&[u32]>) -> Reading {
    read_from(&table(), std::process::id(), kind, baseline)
}

/// Works out a reading from a process table.
///
/// * `rows` - the process table.
/// * `own` - the id of this process.
/// * `kind` - the backend.
/// * `baseline` - see [`read`].
///
/// Returns the reading. The backend's side is every process of the backend that is not in `baseline` and is not the
/// connection helper of a client; its resident bytes alone, without the terminals' programs below it. The client's side
/// is this process and everything below it, except what lies below the backend's own processes (a Rex server that this
/// process started is its child, with the terminals' programs below it).
// TEST:bench_scenarios[a_memory_reading_names_its_two_sides]
pub fn read_from(rows: &[Row], own: u32, kind: BackendKind, baseline: Option<&[u32]>) -> Reading {
    let theirs: Option<Vec<u32>> = baseline.map(|before| {
        rows.iter()
            .filter(|row| {
                backend_pids(kind, rows).contains(&row.pid)
                    && !before.contains(&row.pid)
                    && !is_connection_helper(kind, &row.command)
            })
            .map(|row| row.pid)
            .collect()
    });
    let below: Vec<u32> = theirs
        .iter()
        .flatten()
        .flat_map(|pid| tree(rows, *pid))
        .collect();
    let client: Vec<u32> = tree(rows, own)
        .into_iter()
        .filter(|pid| !below.contains(pid))
        .collect();
    Reading {
        client: resident_bytes(rows, &client),
        server: theirs.map(|pids| resident_bytes(rows, &pids)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table of three processes: a client with a helper, and a server of its own.
    const TABLE: &str = "  100     1   2000 /usr/bin/dgrs bench run\n\
                           101   100   1000 /Users/a/.local/bin/herdr-core connect\n\
                           200     1   8000 /x/herdr-core hold --socket /tmp/s.sock\n\
                           not a row\n\
                           300     1   4000 Rex Server.rex/Contents/MacOS/rex server run\n";

    /// The table has its numbers and whole command lines, and a line that is not a row is left out.
    // TEST:bench_scenarios[the_process_table_is_read_and_its_tree_followed]
    #[test]
    fn the_process_table_is_read_and_its_tree_followed() {
        let rows = parse_table(TABLE);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].pid, 100);
        assert_eq!(rows[1].ppid, 100);
        assert_eq!(rows[2].rss_kib, 8000);
        assert_eq!(rows[2].command, "/x/herdr-core hold --socket /tmp/s.sock");
        // The tree of the client is the client and its helper, nothing else.
        assert_eq!(tree(&rows, 100), vec![100, 101]);
        assert_eq!(tree(&rows, 999), vec![999]);
        assert_eq!(resident_bytes(&rows, &[100, 101]), 3000 * 1024);
        assert_eq!(resident_bytes(&rows, &[999]), 0);
    }

    /// Each backend is told by its own command lines, and the other's are not taken for it.
    // TEST:bench_scenarios[the_backend_processes_are_told_by_their_command_lines]
    #[test]
    fn the_backend_processes_are_told_by_their_command_lines() {
        let rows = parse_table(TABLE);
        assert_eq!(backend_pids(BackendKind::Herdr, &rows), vec![101, 200]);
        assert_eq!(backend_pids(BackendKind::Rex, &rows), vec![300]);
        assert!(!is_core_command("-zsh"));
        // A forward of a backend's socket names the socket but is `ssh`, not the backend.
        let forward = "/usr/bin/ssh -N -L /tmp/a/l.sock:/tmp/b/herdr-core/x.sock -p 2222 host";
        assert!(!is_core_command(forward));
        assert!(!is_rex_command(
            "ssh -L /tmp/a/l.sock:/tmp/b/Rex Server.rex/s.sock host"
        ));
        assert!(is_core_command("/opt/herdr-core/bin/hc server"));
        assert!(!is_rex_command("/usr/bin/dgrs probe echo"));
    }

    /// A reading has a client side that is the process and its helper, and a backend side that is only the backend's
    /// own new processes, without the terminals' programs below them; a Rex server that is the client's child is not
    /// the client's.
    // TEST:bench_scenarios[a_memory_reading_names_its_two_sides]
    #[test]
    fn a_memory_reading_names_its_two_sides() {
        let rows = parse_table(TABLE);
        // herdr-core: the process 100 and its `connect` helper are the client; the holder (200) is the backend's, and
        // one that was there before the run is not.
        let both = read_from(&rows, 100, BackendKind::Herdr, Some(&[]));
        assert_eq!(both.client, 3000 * 1024);
        assert_eq!(both.server, Some(8000 * 1024));
        let held = read_from(&rows, 100, BackendKind::Herdr, Some(&[200]));
        assert_eq!(held.server, Some(0));
        // No list of what was there before: no backend side.
        assert_eq!(read_from(&rows, 100, BackendKind::Herdr, None).server, None);
        // Rex: the server started by this process (pid 300 below 100) is the backend's, with a shell below it that
        // is nobody's.
        let rows = parse_table(
            "  100     1   2000 /usr/bin/dgrs bench run\n\
               300   100   4000 Rex Server.rex/Contents/MacOS/rex server run\n\
               301   300    900 -zsh\n",
        );
        let rex = read_from(&rows, 100, BackendKind::Rex, Some(&[]));
        assert_eq!(rex.client, 2000 * 1024);
        assert_eq!(rex.server, Some(4000 * 1024));
        // The live table gives this test's own process a client side.
        assert!(read(BackendKind::Herdr, None).client > 0);
    }
}
