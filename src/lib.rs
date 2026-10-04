//! ArtifactFS library root. Subsystem modules are introduced in milestone order;
//! platform-specific FUSE adapters and daemon wiring remain future milestones.

pub mod auth;
pub mod cli;
pub mod daemon;
pub mod fusefs;
pub mod gitstore;
pub mod hydrator;
pub mod logging;
pub mod meta;
pub mod model;
pub mod overlay;
pub mod registry;
pub mod snapshot;
pub mod watcher;

#[cfg(test)]
mod test_support;
