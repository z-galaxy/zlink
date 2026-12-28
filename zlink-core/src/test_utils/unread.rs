//! A check of [`WriteHalf::wait_until_read`], for the tests of the runtime crates.

use core::{cell::Cell, future::poll_fn, pin::pin};
use std::{io::Read, net::Shutdown, os::unix::net::UnixStream};

use futures_util::future::{FutureExt, join};

use super::fds::write_fd;
use crate::connection::socket::WriteHalf;

/// Check that a write half waits until the peer has read everything, or has closed the socket. That
/// goes for a peer that shut the connection down before too, as it can still read what it got.
///
/// `make_half` makes a write half, along with its peer. `sleep` waits a while.
pub async fn check_wait_until_read<Half, Sleep>(
    make_half: impl Fn() -> (Half, UnixStream),
    sleep: impl Fn() -> Sleep,
) where
    Half: WriteHalf,
    Sleep: Future<Output = ()>,
{
    for (shuts_down, closes) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut half, peer) = make_half();
        // Nothing was written yet, so this doesn't wait.
        half.wait_until_read().await.unwrap();

        assert_eq!(write_fd(&mut half).await.unwrap(), 1);
        // The socket still has room. So once we give up waiting, the next write goes at once.
        assert!(half.wait_until_read().now_or_never().is_none());
        assert_eq!(write_fd(&mut half).now_or_never().unwrap().unwrap(), 1);
        let is_done = Cell::new(false);
        let mut num_polls = 0;
        let waiting = async {
            let mut wait = pin!(half.wait_until_read());
            let counted = poll_fn(|cx| {
                num_polls += 1;

                wait.as_mut().poll(cx)
            });
            counted.await.unwrap();
            assert!(is_done.get(), "the peer still has something to read");
        };
        let reading = async {
            let mut peer = peer;
            sleep().await;
            if shuts_down {
                peer.shutdown(Shutdown::Both).unwrap();
                sleep().await;
            }
            peer.read_exact(&mut [0]).unwrap();
            sleep().await;
            is_done.set(true);
            // After this, only the socket wakes the task.
            if closes {
                return None;
            }
            peer.read_exact(&mut [0]).unwrap();

            Some(peer)
        };
        join(waiting, reading).await;
        // The wait doesn't keep the runtime busy.
        assert!(num_polls < 100, "{num_polls} polls");
    }
}
