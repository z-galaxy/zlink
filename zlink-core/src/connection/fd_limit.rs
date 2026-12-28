//! The limit on the file descriptors that the connections of a server take up.

use alloc::{collections::BTreeMap, sync::Arc};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use crate::unix_utils::max_open_fds;

/// The limit on the file descriptors of the process that the connections of a server take up.
///
/// Without it, clients could use up all file descriptors of the process, with many connections or
/// by sending many file descriptors. The limit also keeps the clients of one user from shutting out
/// those of other users. The server closes the connections that go over the limit.
#[derive(Debug)]
pub(crate) struct FdLimit {
    total: Arc<Total>,
    /// The number of file descriptors that the connections of each user take up.
    by_user: BTreeMap<u32, Arc<AtomicUsize>>,
}

impl FdLimit {
    /// The limit of a server that starts to run now.
    pub(crate) fn new() -> Self {
        Self::with_max_fds(max_open_fds())
    }

    /// The counter for another connection of the server. It starts at zero.
    ///
    /// `user` is the ID of the user that the client runs as. It's `None` if that isn't known (see
    /// [`Connection::peer_user`]).
    ///
    /// [`Connection::peer_user`]: super::Connection::peer_user
    pub(crate) fn new_usage(&mut self, user: Option<u32>) -> FdUsage {
        // Forget the users without connections. Each connection shares the count of its user.
        self.by_user
            .retain(|_, num_fds| Arc::strong_count(num_fds) > 1);

        FdUsage {
            num_fds: 0,
            by_user: user.map(|user| self.by_user.entry(user).or_default().clone()),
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
            by_user: BTreeMap::new(),
        }
    }

    /// The number of further file descriptors that all clients together can take up.
    #[cfg(test)]
    pub(crate) fn room(&self) -> usize {
        self.total.room()
    }
}

/// The number of file descriptors that one half of a connection of a server takes up.
///
/// They count towards the limit of the server until this is dropped.
///
/// The read half counts those of the connection itself, and those that the client sent. The latter
/// count until the service is done with them.
///
/// The write half counts those of the replies that wait for the client to make room. On macOS, it
/// also counts the sockets that it sent, because it keeps them open until the connection ends.
#[derive(Debug)]
pub(crate) struct FdUsage {
    num_fds: usize,
    /// The number of file descriptors that all connections of the same user take up. It's `None`
    /// if the user isn't known.
    by_user: Option<Arc<AtomicUsize>>,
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
        if num_fds > self.room() {
            if !self.total.reached.swap(true, Relaxed) {
                warn!(
                    "Clients reached the limit on file descriptors. All clients together can take \
                     up {}. Those of one user can take up three quarters of what the others leave. \
                     The server closes the connections that go over the limit. Raise \
                     `RLIMIT_NOFILE` to raise it",
                    self.total.limit
                );
            }

            return false;
        }
        self.set(self.num_fds + num_fds);

        true
    }

    /// The counter for the other half of the connection. It starts at zero.
    pub(super) fn of_other_half(&self) -> Self {
        Self {
            num_fds: 0,
            by_user: self.by_user.clone(),
            total: self.total.clone(),
        }
    }

    /// The number of file descriptors.
    pub(super) fn num_fds(&self) -> usize {
        self.num_fds
    }

    /// Set the number of file descriptors, even if that goes over the limit.
    pub(super) fn set(&mut self, num_fds: usize) {
        if num_fds == self.num_fds {
            return;
        }
        // The change wraps around if the number shrinks. Both additions wrap around too, and thus
        // subtract.
        let change = num_fds.wrapping_sub(self.num_fds);
        self.total.num_fds.fetch_add(change, Relaxed);
        if let Some(by_user) = &self.by_user {
            by_user.fetch_add(change, Relaxed);
        }
        self.num_fds = num_fds;
    }

    /// The number of further file descriptors that there's room for.
    fn room(&self) -> usize {
        let Some(by_user) = &self.by_user else {
            return self.total.room();
        };
        // The clients of one user can take up three quarters of what the others leave.
        let by_user = by_user.load(Relaxed);
        let by_others = self.total.num_fds.load(Relaxed) - by_user;
        let left = self.total.limit.saturating_sub(by_others);

        (left - left / 4).saturating_sub(by_user)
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
            let mut limit = FdLimit::with_max_fds(max_fds);
            assert_eq!(
                connect(&mut limit, None).len(),
                num_connections,
                "{max_fds}"
            );
        }
    }

    #[test]
    fn received_fds_take_the_room_of_connections() {
        // This has room for 12.
        let mut limit = FdLimit::with_max_fds(16);
        let mut usage = limit.new_usage(None);
        assert!(usage.add(FdUsage::FDS_PER_CONNECTION));
        assert!(!usage.add(11));
        assert!(usage.add(5));
        assert!(usage.add(1));
        assert_eq!(connect(&mut limit, None).len(), 2);

        // Once the service is done with them, they make room again.
        usage.set(FdUsage::FDS_PER_CONNECTION);
        assert_eq!(connect(&mut limit, None).len(), 5);
    }

    #[test]
    fn usage_over_the_limit_counts_until_it_ends() {
        let mut limit = FdLimit::with_max_fds(16);
        {
            let mut usage = limit.new_usage(None);
            usage.set(100);
            assert!(!usage.add(1));
            assert!(connect(&mut limit, None).is_empty());
        }

        assert_eq!(connect(&mut limit, None).len(), 6);
    }

    #[test]
    fn each_user_takes_up_three_quarters_of_what_others_leave_at_most() {
        let mut limit = FdLimit::with_max_fds(1024);
        let users: Vec<_> = (0..7).map(|user| connect(&mut limit, Some(user))).collect();
        let num_connections: Vec<_> = users.iter().map(Vec::len).collect();
        assert_eq!(num_connections, [288, 72, 18, 4, 1, 1, 0]);
    }

    #[test]
    fn received_fds_take_the_room_of_connections_of_the_same_user() {
        // This has room for 12, and for 9 of a single user.
        let mut limit = FdLimit::with_max_fds(16);
        let mut usage = limit.new_usage(Some(1));
        assert!(usage.add(FdUsage::FDS_PER_CONNECTION));
        assert!(!usage.add(8));
        assert!(usage.add(7));
        assert!(connect(&mut limit, Some(1)).is_empty());
        assert_eq!(connect(&mut limit, Some(2)).len(), 1);

        usage.set(FdUsage::FDS_PER_CONNECTION);
        assert_eq!(connect(&mut limit, Some(1)).len(), 3);
    }

    #[test]
    fn users_without_connections_are_forgotten() {
        let mut limit = FdLimit::with_max_fds(1024);
        let _usage = limit.new_usage(Some(0));
        for user in 1..100 {
            assert_eq!(connect(&mut limit, Some(user)).len(), 288);
        }
        assert_eq!(limit.by_user.len(), 2);
    }

    /// Connect clients of `user` until `limit` has no room for more. The output counts them.
    fn connect(limit: &mut FdLimit, user: Option<u32>) -> Vec<FdUsage> {
        iter::from_fn(|| {
            let mut usage = limit.new_usage(user);

            usage.add(FdUsage::FDS_PER_CONNECTION).then_some(usage)
        })
        .collect()
    }
}
