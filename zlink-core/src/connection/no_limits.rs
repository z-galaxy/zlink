//! The counterpart of `limits.rs` for builds without `std`. Connections have no file descriptors
//! there, so nothing counts them.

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
}
