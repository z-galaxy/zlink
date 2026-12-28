mod earlier_calls_tests;
mod large_chain_tests;
#[cfg(feature = "server")]
mod memory_tests;
mod read_connection_tests;
mod write_connection_tests;

#[cfg(feature = "std")]
mod chain_fds_tests;
#[cfg(feature = "std")]
mod connection_tests;
#[cfg(feature = "std")]
mod read_connection_fds_tests;
#[cfg(all(feature = "std", feature = "server"))]
mod unread_fds_tests;
#[cfg(all(feature = "std", feature = "server"))]
mod waiting_fds_tests;
#[cfg(all(feature = "std", target_os = "linux"))]
mod write_connection_credentials_tests;
#[cfg(feature = "std")]
mod write_connection_fds_tests;

use core::{
    pin::pin,
    task::{Context, Poll, Waker},
};

#[cfg(all(feature = "std", feature = "server"))]
use crate::{
    Connection, Fd, Reply,
    test_utils::{fds::file, mock_socket::MockSocket},
};

/// Polls `future` up to `num_polls` times and then drops it, as a timeout does.
fn poll_times<F>(future: F, num_polls: usize) -> Option<F::Output>
where
    F: Future,
{
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());

    (0..num_polls).find_map(|_| match future.as_mut().poll(&mut cx) {
        Poll::Ready(output) => Some(output),
        Poll::Pending => None,
    })
}

/// Enqueue a reply for each number in `num_fds`, along with that many files.
#[cfg(all(feature = "std", feature = "server"))]
fn enqueue_replies(conn: &mut Connection<MockSocket>, num_fds: &[usize]) {
    for num_fds in num_fds {
        enqueue_reply(conn, (0..*num_fds).map(|_| file().into()).collect());
    }
}

/// Enqueue a reply along with `fds`.
#[cfg(all(feature = "std", feature = "server"))]
fn enqueue_reply(conn: &mut Connection<MockSocket>, fds: Vec<Fd<'static>>) {
    conn.enqueue(&Reply::<()>::new(None), fds).unwrap();
}
