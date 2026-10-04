#[cfg(unix)]
mod adapter;
mod merged;
mod ops;
mod ready_gate;

#[cfg(target_os = "macos")]
mod platform_darwin;
#[cfg(target_os = "linux")]
mod platform_linux;

#[cfg(unix)]
pub use adapter::{ArtifactFuse, MountedSession, mount_repo_with_gate};
pub use merged::{ReaddirEntry, ResolvedNode, Resolver};
pub use ops::Engine;
pub use ready_gate::ReadyGate;
