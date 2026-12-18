//! Decision-layer protocol contracts. Provider I/O remains in the host/runtime;
//! these types cannot execute tools or mutate the ledger.

pub mod action;
pub mod context;
pub mod endpoint;
pub mod engine;
pub mod evidence;
pub mod model;
pub mod settings;
pub mod trigger;

pub use action::{DecisionAction, DecisionReply};
pub use context::Snapshot;
pub use endpoint::{DecisionEndpointResolver, EndpointSelection, ResolvedEndpoint};
pub use engine::{DecisionLayer, drive_decided};
pub use model::DecisionResponse;
pub use settings::{DecisionSettings, DecisionWire, InstalledDecision, install, installed};
pub use trigger::{Trigger, TriggerCandidate, TriggerKind};
