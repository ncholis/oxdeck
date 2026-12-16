//! Workspace definitions, lifecycle rules and durable configuration.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod config;
pub mod layout;
mod lifecycle;
mod store;

pub use config::{
    AppCard, DeckConfig, ResourcePolicy, ValidationError, Workspace, check_executable,
};
pub use lifecycle::{AppLifecycleState, InvalidTransition, TelemetrySnapshot};
pub use store::{ConfigError, ConfigStore};
