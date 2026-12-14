//! `dgrs`: shows what a terminal backend reports, and measures it.
//!
//! The command line itself is [`dogr_shell_cli::command`]; this binary only starts it, so that the same code can also be
//! carried by another program (design D55).
use std::process::ExitCode;

/// Starts the command line and ends with its exit status.
fn main() -> ExitCode {
    ExitCode::from(dogr_shell_cli::command::run())
}
