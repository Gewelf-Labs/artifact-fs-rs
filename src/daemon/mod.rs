//! Repository lifecycle workers.

pub mod service;
pub mod size_update_batcher;

#[cfg(target_os = "macos")]
mod mount_check_darwin;
#[cfg(target_os = "linux")]
mod mount_check_linux;
