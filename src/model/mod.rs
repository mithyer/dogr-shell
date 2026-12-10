//! The unified model: identities, capabilities, the world and the checks that keep a world consistent.
//!
//! Everything here is plain data with serde. The types are the one source of truth for the JSON output of the
//! command-line tool (design decision D6).

mod capability;
mod ids;
mod redact;
mod validate;
mod world;

pub use capability::{BackendInfo, BackendKind, Capability, CapabilityScope, ScopedCapability};
pub use ids::{ConnectionId, MachineId, ObjectId, PaneId, ScopedMachineId, TabId, WorkspaceId};
// Only the command layer (herdr or rex feature) hides secrets; a build without a backend has no user of it.
#[cfg(any(feature = "herdr", feature = "rex"))]
pub(crate) use redact::Redactor;
pub use validate::ValidationProblem;
pub use world::{
    Activity, ActivityState, Axis, Bounds, Exit, Foreground, Layer, LayerKind, Layout, LayoutNode,
    LinkState, Machine, Origin, Pane, Route, RouteKind, Size, SizeOwner, Tab, WORLD_SCHEMA,
    Workspace, World,
};
