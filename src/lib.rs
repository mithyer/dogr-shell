//! Shared terminal backend library for Dogr.
//!
//! One client works with different terminal backends (first herdr-core, then Rex) through one model.
//! Milestone 1 provides the unified model ([`model`]), the typed error ([`error`]), the minimal
//! [`backend::Backend`] trait, a fixture backend with synthetic worlds ([`fixture`]) and the pure change
//! detection of the world ([`change`]). No real backend adapter exists yet; see `docs/design.md` for the plan.

#![forbid(unsafe_code)]

pub mod backend;
pub mod cancel;
pub mod change;
pub mod error;
pub mod fixture;
#[cfg(feature = "herdr")]
pub mod herdr;
pub mod limits;
pub mod model;
pub mod transport;

pub use backend::Backend;
pub use cancel::{CallOptions, CancelToken};
pub use error::{ActionRequired, Error, ErrorKind};
pub use fixture::FixtureBackend;
pub use limits::{LimitKind, Limits};
pub use model::*;
