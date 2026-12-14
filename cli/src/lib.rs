//! The parts of the `dgrs` tool that tests and other programs may use (design sections 11 to 13).
//!
//! The binary in `main.rs` only starts [`command`], the command line itself (a library function, so another program can
//! carry it, design D55). Everything it does lives here: the command line ([`command`]), where a world comes from
//! ([`source`]), a running backend that can start and attach to terminals ([`live`]), the probe program and its protocol
//! ([`probe`]), the benchmark ([`mod@bench`]) and the memory it reads ([`memory`]), the isolated backend instances the
//! benchmark and the live tests start ([`instance`], Unix only) and the tables printed for a person ([`render`]).

pub mod bench;
pub mod command;
#[cfg(unix)]
pub mod cut;
#[cfg(unix)]
pub mod instance;
pub mod live;
pub mod memory;
pub mod probe;
pub mod render;
pub mod saved;
#[cfg(unix)]
pub mod scratch;
pub mod source;
#[cfg(unix)]
pub mod sshd;
pub mod term;
