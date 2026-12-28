//! The counterpart of `fd_limit.rs` for builds without `std`. Connections have no file descriptors
//! there, so nothing counts them.

/// No limit.
#[derive(Debug)]
pub(crate) struct FdLimit;

impl FdLimit {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn new_usage(&mut self, _user: Option<u32>) -> FdUsage {
        FdUsage
    }
}

/// The counter of a connection. It counts nothing.
#[derive(Debug)]
pub(crate) struct FdUsage;

impl FdUsage {
    pub(crate) const FDS_PER_CONNECTION: usize = 0;

    pub(crate) fn add(&mut self, _num_fds: usize) -> bool {
        true
    }
}
