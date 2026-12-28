//! The limit on the file descriptors that the connections of a server take up.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use crate::unix_utils::max_open_fds;

/// The limit on the file descriptors of the process that the connections of a server take up.
///
/// Without it, clients could use up all file descriptors of the process, with many connections or
/// by sending many file descriptors. The server closes the connections that go over the limit.
#[derive(Debug)]
pub(crate) struct FdLimit {
    total: Arc<Total>,
}

impl FdLimit {
    /// The limit of a server that starts to run now.
    pub(crate) fn new() -> Self {
        Self::with_max_fds(max_open_fds())
    }

    /// The counter for another connection of the server. It starts at zero.
    pub(crate) fn new_usage(&self) -> FdUsage {
        FdUsage {
            num_fds: 0,
            total: self.total.clone(),
        }
    }

    /// The limit for a process that can have `max_fds` file descriptors open.
    pub(crate) fn with_max_fds(max_fds: usize) -> Self {
        // The remaining quarter is for the service. There's always room for one connection.
        let limit = (max_fds - max_fds / 4).max(FdUsage::FDS_PER_CONNECTION);

        Self {
            total: Arc::new(Total {
                limit,
                num_fds: AtomicUsize::new(0),
                reached: AtomicBool::new(false),
            }),
        }
    }

    /// The number of further file descriptors that the clients can take up.
    #[cfg(test)]
    pub(crate) fn room(&self) -> usize {
        self.total.room()
    }
}

/// The number of file descriptors that a connection of a server takes up.
///
/// They count towards the limit of the server until this is dropped.
///
/// They are those of the connection itself, and those that the client sent. The latter count until
/// the service is done with them.
#[derive(Debug)]
pub(crate) struct FdUsage {
    num_fds: usize,
    total: Arc<Total>,
}

impl FdUsage {
    /// The number of file descriptors that a connection itself takes up: its socket, and the pidfd
    /// of its client. The pidfd is part of the credentials of the client.
    pub(crate) const FDS_PER_CONNECTION: usize = 2;

    /// Count further file descriptors, unless there's no room for all of them. The output tells
    /// whether they count now.
    pub(crate) fn add(&mut self, num_fds: usize) -> bool {
        // A server is a single task, so nothing else takes up the room before `set` does.
        if num_fds > self.total.room() {
            if !self.total.reached.swap(true, Relaxed) {
                warn!(
                    "Clients reached the limit on file descriptors. They can take up {}. The \
                     server closes the connections that go over the limit. Raise `RLIMIT_NOFILE` \
                     to raise it",
                    self.total.limit
                );
            }

            return false;
        }
        self.set(self.num_fds + num_fds);

        true
    }

    /// Set the number of file descriptors, even if that goes over the limit.
    pub(super) fn set(&mut self, num_fds: usize) {
        if num_fds > self.num_fds {
            self.total
                .num_fds
                .fetch_add(num_fds - self.num_fds, Relaxed);
        } else if num_fds < self.num_fds {
            self.total
                .num_fds
                .fetch_sub(self.num_fds - num_fds, Relaxed);
        }
        self.num_fds = num_fds;
    }
}

impl Drop for FdUsage {
    fn drop(&mut self) {
        self.set(0);
    }
}

/// The number of file descriptors that all connections of a server take up.
#[derive(Debug)]
struct Total {
    limit: usize,
    num_fds: AtomicUsize,
    /// Whether a connection reached the limit already.
    reached: AtomicBool,
}

impl Total {
    /// The number of further file descriptors that there's room for.
    fn room(&self) -> usize {
        self.limit.saturating_sub(self.num_fds.load(Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use core::iter;

    use super::*;

    #[test]
    fn connections_take_up_three_quarters_of_the_fds_at_most() {
        for (max_fds, num_connections) in [(0, 1), (3, 1), (16, 6), (1024, 384)] {
            let limit = FdLimit::with_max_fds(max_fds);
            assert_eq!(connect(&limit).len(), num_connections, "{max_fds}");
        }
    }

    #[test]
    fn received_fds_take_the_room_of_connections() {
        // This has room for 12.
        let limit = FdLimit::with_max_fds(16);
        let mut usage = limit.new_usage();
        assert!(usage.add(FdUsage::FDS_PER_CONNECTION));
        assert!(!usage.add(11));
        assert!(usage.add(5));
        assert!(usage.add(1));
        assert_eq!(connect(&limit).len(), 2);

        // Once the service is done with them, they make room again.
        usage.set(FdUsage::FDS_PER_CONNECTION);
        assert_eq!(connect(&limit).len(), 5);
    }

    #[test]
    fn usage_over_the_limit_counts_until_it_ends() {
        let limit = FdLimit::with_max_fds(16);
        {
            let mut usage = limit.new_usage();
            usage.set(100);
            assert!(!usage.add(1));
            assert!(connect(&limit).is_empty());
        }

        assert_eq!(connect(&limit).len(), 6);
    }

    /// Connect clients until `limit` has no room for more. The output counts them.
    fn connect(limit: &FdLimit) -> Vec<FdUsage> {
        iter::from_fn(|| {
            let mut usage = limit.new_usage();

            usage.add(FdUsage::FDS_PER_CONNECTION).then_some(usage)
        })
        .collect()
    }
}
