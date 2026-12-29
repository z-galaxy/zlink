//! The counterpart of `limits.rs` for builds without `std`. Connections have no file descriptors
//! there, and nothing limits their memory.

use core::task::{Context, Poll};

/// No limits.
#[derive(Debug)]
pub(crate) struct Limits;

impl Limits {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn new_usage(&mut self, _user: Option<u32>) -> Usage {
        Usage
    }
}

/// The counters of a connection. They count nothing.
#[derive(Debug)]
pub(crate) struct Usage;

impl Usage {
    pub(crate) fn add_connection(&mut self) -> bool {
        true
    }

    pub(super) fn add_buffer(&mut self, _size: usize) -> bool {
        true
    }

    pub(super) fn set_buffer(&mut self, _size: usize) {}

    pub(crate) fn poll_room_for_reply(&self, _cx: &mut Context<'_>) -> Poll<()> {
        Poll::Ready(())
    }

    pub(super) fn another(&self) -> Self {
        Self
    }
}
