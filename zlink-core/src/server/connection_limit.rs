use crate::{Connection, connection::Socket};

/// The limit on the number of connections that a server serves at once.
///
/// It keeps clients from using up the file descriptors of the process when they connect. The server
/// refuses the connections beyond it: it closes them, as the Varlink specification recommends.
#[derive(Debug)]
pub(super) struct ConnectionLimit {
    max: usize,
    /// Whether the server refused a connection already.
    reached: bool,
}

impl ConnectionLimit {
    /// The limit of a server that starts to run now.
    pub(super) fn new() -> Self {
        #[cfg(feature = "std")]
        let max_fds = crate::unix_utils::max_open_fds();
        // Without `std`, there's no limit to ask for.
        #[cfg(not(feature = "std"))]
        let max_fds = usize::MAX;

        Self::with_max_fds(max_fds)
    }

    /// Whether a server that serves `num_served` connections has room for another one.
    pub(super) fn has_room(&self, num_served: usize) -> bool {
        num_served < self.max
    }

    /// Close `conn`, which the server has no room for.
    pub(super) fn refuse<Sock>(&mut self, conn: Connection<Sock>)
    where
        Sock: Socket,
    {
        if !self.reached {
            self.reached = true;
            warn!(
                "Reached the limit of {} connections, which `RLIMIT_NOFILE` sets: closing the \
                 connections of further clients until others leave",
                self.max
            );
        }
        debug!("Closing client {}, as there's no room for it", conn.id());
    }

    /// The limit where the process can have `max_fds` file descriptors open.
    pub(super) fn with_max_fds(max_fds: usize) -> Self {
        // Three quarters of them are for the connections, and the rest is for the service. Each
        // connection can take up two: its socket, and the pidfd of the client, which we keep with
        // the credentials that a service looks up. The server serves at least one connection,
        // however few there are.
        let max = (max_fds.saturating_mul(3) / 8).max(1);

        Self {
            max,
            reached: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_take_up_three_quarters_of_the_fds_at_most() {
        for (max_fds, max) in [(0, 1), (16, 6), (1024, 384), (usize::MAX, usize::MAX / 8)] {
            let limit = ConnectionLimit::with_max_fds(max_fds);
            assert!(limit.has_room(max - 1), "{max_fds}");
            assert!(!limit.has_room(max), "{max_fds}");
        }
    }
}
