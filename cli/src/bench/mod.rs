//! The benchmark (design sections 11 and 12): `dgrs bench run` measures one scenario on one backend and writes JSON
//! Lines; `dgrs bench compare` puts the summaries of two runs side by side.
//!
//! Every number comes from the same library calls a desktop client makes, through the one [`Live`](crate::live::Live)
//! trait, so a difference between two runs is a difference between backends and not between two ways of calling them.

pub mod compare;
pub mod flood;
pub mod harness;
pub mod input_integrity;
pub mod launch;
#[cfg(unix)]
pub mod reconnect;
pub mod record;
pub mod scale;
pub mod scenarios;
pub mod stats;
#[cfg(unix)]
pub mod transport;
pub mod world_latency;

pub use launch::{
    BackendChoice, Target, TransportChoice, check_target_flags, parse_grid, run_target,
};
pub use scenarios::{Plan, Scenario, run};
