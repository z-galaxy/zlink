//! Testing utilities for zlink-core.
//!
//! This module provides mock implementations and testing utilities that are shared
//! across different test modules in the crate.

#[cfg(feature = "std")]
pub mod fds;
#[cfg(all(feature = "std", target_os = "linux"))]
pub mod inotify;
pub mod mock_socket;
#[cfg(test)]
pub mod polling;
#[cfg(all(feature = "std", any(target_os = "linux", target_os = "android")))]
pub mod unread;
