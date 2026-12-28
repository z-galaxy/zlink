//! The limits on what the connections of a server take up.

use alloc::{collections::BTreeMap, sync::Arc};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use super::SMALL_BUFFER_SIZE;
use crate::unix_utils::max_open_fds;

/// The limits on what the connections of a server take up.
///
/// Without them, clients could use up what the process has, with many connections or by sending a
/// lot. The limits also keep the clients of one user from shutting out those of other users. The
/// server closes the connections that go over a limit.
#[derive(Debug)]
pub(crate) struct Limits {
    /// The limit on the file descriptors of the process.
    fds: Limit,
    /// The limit on the memory that messages take up, in bytes.
    memory: Limit,
}

impl Limits {
    /// The limits of a server that starts to run now.
    pub(crate) fn new() -> Self {
        Self::with_max_fds(max_open_fds())
    }

    /// The counters for another connection of the server. They start at zero.
    ///
    /// `user` is the ID of the user that the client runs as. It's `None` if that isn't known (see
    /// [`Connection::peer_user`]).
    ///
    /// [`Connection::peer_user`]: super::Connection::peer_user
    pub(crate) fn new_usage(&mut self, user: Option<u32>) -> Usage {
        Usage {
            fds: self.fds.new_count(user),
            memory: self.memory.new_count(user),
        }
    }

    /// The limits for a process that can have `max_fds` file descriptors open.
    pub(crate) fn with_max_fds(max_fds: usize) -> Self {
        // The remaining quarter is for the service. There's always room for one connection.
        let fds = (max_fds - max_fds / 4).max(Usage::FDS_PER_CONNECTION);

        Self {
            fds: Limit::new("file descriptors (see `RLIMIT_NOFILE`)", fds),
            memory: Limit::new("bytes of memory", MAX_MEMORY),
        }
    }

    /// The limits of a server whose clients can take up `max_memory` bytes with their messages.
    #[cfg(test)]
    pub(crate) fn with_max_memory(max_memory: usize) -> Self {
        Self {
            memory: Limit::new("bytes of memory", max_memory),
            ..Self::new()
        }
    }

    /// The number of further file descriptors that all clients together can take up.
    #[cfg(test)]
    pub(crate) fn room(&self) -> usize {
        self.fds.total.room()
    }

    /// How many more bytes of memory the messages of all clients together can take up.
    #[cfg(test)]
    pub(crate) fn room_for_messages(&self) -> usize {
        self.memory.total.room()
    }
}

/// What one half of a connection of a server takes up.
///
/// It counts towards the limits of the server until this is dropped.
#[derive(Debug)]
pub(crate) struct Usage {
    /// The number of file descriptors.
    ///
    /// The read half counts those of the connection itself, and those that the client sent. The
    /// latter count until the service is done with them.
    ///
    /// The write half counts those of the replies that wait for the client to make room. On macOS,
    /// it also counts the sockets that it sent, because it keeps them open until the connection
    /// ends.
    pub(super) fds: Count,
    /// The size of the buffer, if it's larger than [`SMALL_BUFFER_SIZE`].
    ///
    /// The read half counts its buffer all the time. The write half counts its buffer from when a
    /// flush starts to write the messages in it until they're written.
    memory: Count,
}

impl Usage {
    /// Count what a connection itself takes up, unless there's no room for it. The output tells
    /// whether it counts now.
    pub(crate) fn add_connection(&mut self) -> bool {
        self.fds.add(Self::FDS_PER_CONNECTION)
    }

    /// Make sure that a buffer of `size` bytes counts, unless there's no room for it. The output
    /// tells whether there is.
    pub(super) fn add_buffer(&mut self, size: usize) -> bool {
        self.memory.raise_to(Self::memory_of_buffer(size))
    }

    /// Set the size of the buffer that counts, even if that goes over the limit.
    pub(super) fn set_buffer(&mut self, size: usize) {
        self.memory.set(Self::memory_of_buffer(size));
    }

    /// The counters for the other half of the connection. They start at zero.
    pub(super) fn of_other_half(&self) -> Self {
        Self {
            fds: self.fds.of_other_half(),
            memory: self.memory.of_other_half(),
        }
    }

    /// How many bytes a buffer of `size` bytes counts as.
    fn memory_of_buffer(size: usize) -> usize {
        // There's always room for small messages.
        if size <= SMALL_BUFFER_SIZE { 0 } else { size }
    }

    /// The number of file descriptors that a connection itself takes up: its socket, and the pidfd
    /// of its client. The pidfd is part of the credentials of the client.
    pub(super) const FDS_PER_CONNECTION: usize = 2;
}

/// The number of file descriptors, or of bytes of memory, that one half of a connection takes up.
#[derive(Debug)]
pub(super) struct Count {
    amount: usize,
    /// How much all connections of the same user take up. It's `None` if the user isn't known.
    by_user: Option<Arc<AtomicUsize>>,
    total: Arc<Total>,
}

impl Count {
    /// Make sure that at least this amount counts, unless there's no room for it. The output tells
    /// whether there is.
    ///
    /// What counts already keeps its room, even if the share of the user has shrunk since.
    pub(super) fn raise_to(&mut self, amount: usize) -> bool {
        self.add(amount.saturating_sub(self.amount))
    }

    /// Count more, unless there's no room for all of it. The output tells whether it counts now.
    pub(super) fn add(&mut self, amount: usize) -> bool {
        // A server is a single task, so nothing else takes up the room before `set` does.
        if amount > self.room() {
            if !self.total.reached.swap(true, Relaxed) {
                warn!(
                    "Clients reached the limit on {}. All clients together can take up {}. Those \
                     of one user can take up three quarters of what the others leave. The server \
                     closes the connections that go over the limit",
                    self.total.name, self.total.limit
                );
            }

            return false;
        }
        self.set(self.amount + amount);

        true
    }

    /// The amount that counts.
    pub(super) fn amount(&self) -> usize {
        self.amount
    }

    /// Set the amount that counts, even if that goes over the limit.
    pub(super) fn set(&mut self, amount: usize) {
        if amount == self.amount {
            return;
        }
        // The change wraps around if the amount shrinks. Both additions wrap around too, and thus
        // subtract.
        let change = amount.wrapping_sub(self.amount);
        self.total.amount.fetch_add(change, Relaxed);
        if let Some(by_user) = &self.by_user {
            by_user.fetch_add(change, Relaxed);
        }
        self.amount = amount;
    }

    /// The count for the other half of the connection. It starts at zero.
    fn of_other_half(&self) -> Self {
        Self {
            amount: 0,
            by_user: self.by_user.clone(),
            total: self.total.clone(),
        }
    }

    /// How much more there's room for.
    fn room(&self) -> usize {
        let Some(by_user) = &self.by_user else {
            return self.total.room();
        };
        // The clients of one user can take up three quarters of what the others leave.
        let by_user = by_user.load(Relaxed);
        let by_others = self.total.amount.load(Relaxed) - by_user;
        let left = self.total.limit.saturating_sub(by_others);

        (left - left / 4).saturating_sub(by_user)
    }
}

impl Drop for Count {
    fn drop(&mut self) {
        self.set(0);
    }
}

/// The limit on the file descriptors, or on the bytes of memory, that all connections of a server
/// take up.
#[derive(Debug)]
struct Limit {
    total: Arc<Total>,
    /// How much the connections of each user take up.
    by_user: BTreeMap<u32, Arc<AtomicUsize>>,
}

impl Limit {
    /// A limit. `name` says in the log what it's on.
    fn new(name: &'static str, limit: usize) -> Self {
        Self {
            total: Arc::new(Total {
                name,
                limit,
                amount: AtomicUsize::new(0),
                reached: AtomicBool::new(false),
            }),
            by_user: BTreeMap::new(),
        }
    }

    /// The count for another connection. It starts at zero.
    fn new_count(&mut self, user: Option<u32>) -> Count {
        // Forget the users without connections. Each connection shares the count of its user.
        self.by_user
            .retain(|_, amount| Arc::strong_count(amount) > 1);

        Count {
            amount: 0,
            by_user: user.map(|user| self.by_user.entry(user).or_default().clone()),
            total: self.total.clone(),
        }
    }
}

/// The number of file descriptors, or of bytes of memory, that all connections of a server take up.
#[derive(Debug)]
struct Total {
    /// Which of the two this is, for the log.
    name: &'static str,
    limit: usize,
    amount: AtomicUsize,
    /// Whether a connection reached the limit already.
    reached: AtomicBool,
}

impl Total {
    /// How much more there's room for.
    fn room(&self) -> usize {
        self.limit.saturating_sub(self.amount.load(Relaxed))
    }
}

/// How many bytes of memory the messages of all clients of a server can take up.
const MAX_MEMORY: usize = 512 * 1024 * 1024;

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use core::iter;

    use super::*;

    #[test]
    fn connections_take_up_three_quarters_of_the_fds_at_most() {
        for (max_fds, num_connections) in [(0, 1), (3, 1), (16, 6), (1024, 384)] {
            let mut limits = Limits::with_max_fds(max_fds);
            assert_eq!(
                connect(&mut limits, None).len(),
                num_connections,
                "{max_fds}"
            );
        }
    }

    #[test]
    fn received_fds_take_the_room_of_connections() {
        // This has room for 12.
        let mut limits = Limits::with_max_fds(16);
        let mut usage = limits.new_usage(None);
        assert!(usage.add_connection());
        assert!(!usage.fds.add(11));
        assert!(usage.fds.add(5));
        assert!(usage.fds.add(1));
        assert_eq!(connect(&mut limits, None).len(), 2);

        // Once the service is done with them, they make room again.
        usage.fds.set(Usage::FDS_PER_CONNECTION);
        assert_eq!(connect(&mut limits, None).len(), 5);
    }

    #[test]
    fn usage_over_the_limit_counts_until_it_ends() {
        let mut limits = Limits::with_max_fds(16);
        {
            let mut usage = limits.new_usage(None);
            usage.fds.set(100);
            assert!(!usage.fds.add(1));
            assert!(connect(&mut limits, None).is_empty());
        }

        assert_eq!(connect(&mut limits, None).len(), 6);
    }

    #[test]
    fn each_user_takes_up_three_quarters_of_what_others_leave_at_most() {
        let mut limits = Limits::with_max_fds(1024);
        let users: Vec<_> = (0..7)
            .map(|user| connect(&mut limits, Some(user)))
            .collect();
        let num_connections: Vec<_> = users.iter().map(Vec::len).collect();
        assert_eq!(num_connections, [288, 72, 18, 4, 1, 1, 0]);
    }

    #[test]
    fn received_fds_take_the_room_of_connections_of_the_same_user() {
        // This has room for 12, and for 9 of a single user.
        let mut limits = Limits::with_max_fds(16);
        let mut usage = limits.new_usage(Some(1));
        assert!(usage.add_connection());
        assert!(!usage.fds.add(8));
        assert!(usage.fds.add(7));
        assert!(connect(&mut limits, Some(1)).is_empty());
        assert_eq!(connect(&mut limits, Some(2)).len(), 1);

        usage.fds.set(Usage::FDS_PER_CONNECTION);
        assert_eq!(connect(&mut limits, Some(1)).len(), 3);
    }

    #[test]
    fn users_without_connections_are_forgotten() {
        let mut limits = Limits::with_max_fds(1024);
        let _usage = limits.new_usage(Some(0));
        for user in 1..100 {
            assert_eq!(connect(&mut limits, Some(user)).len(), 288);
        }
        assert_eq!(limits.fds.by_user.len(), 2);
    }

    /// Connect clients of `user` until `limits` have no room for more. The output counts them.
    fn connect(limits: &mut Limits, user: Option<u32>) -> Vec<Usage> {
        iter::from_fn(|| {
            let mut usage = limits.new_usage(user);

            usage.add_connection().then_some(usage)
        })
        .collect()
    }
}
