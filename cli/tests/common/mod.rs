//! What the test files that run the real `dgrs` binary share.
//!
//! Not a test file of its own: Cargo does not build `tests/common/mod.rs` as a test, a file uses it with `mod common;`.

/// The words that stand at the top of the command line: the tool's own commands and the options of the whole program.
/// Every other command talks to a backend and is typed behind `shell` (design D50).
const OWN: [&str; 9] = [
    "use",
    "scratch",
    "bench",
    "version",
    "probe",
    "help",
    "-h",
    "--help",
    "--version",
];

/// Puts `shell` in front of a command that talks to a backend.
///
/// The tests are about what a command does, so they write `ls` or `--stub rex info` and this puts the word `shell` in
/// front, the way a person types it. A command line that starts with one of the tool's own words is left as it is. A
/// test of the grammar itself (the word `shell`, the tip for a command typed without it) builds its arguments by hand.
///
/// * `args` - the arguments as the test wrote them.
///
/// Returns the arguments to give to the program.
pub fn behind_shell<S: AsRef<str>>(args: &[S]) -> Vec<String> {
    let mut out: Vec<String> = args.iter().map(|arg| arg.as_ref().to_owned()).collect();
    let own = out
        .first()
        .is_some_and(|first| OWN.contains(&first.as_str()));
    if !own {
        out.insert(0, "shell".to_owned());
    }
    out
}
