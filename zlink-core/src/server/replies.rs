//! The replies that a method call gets from the stream of a method that can send more than one.

use core::{
    future::poll_fn,
    pin::{Pin, pin},
    task::{Context, Poll, ready},
    time::Duration,
};
#[cfg(feature = "std")]
use std::time::Instant;

use futures_util::{
    Stream, StreamExt,
    future::{Either, select},
};

use super::service::ReplyStreamItem;
use crate::{
    Connection,
    connection::{Socket, Usage},
};

/// The replies that a method call gets from the stream that its method returned, as the Varlink
/// specification has them be.
///
/// A call that set `more` gets the replies that the stream gives up to the final one: the first
/// that doesn't set `continues`, or an error reply. Any other call gets the first reply alone,
/// without `continues`. The stream is dropped as soon as it gave the final reply. A stream that
/// ends before it does leaves the client waiting for it, so that's an error ([`Unfinished`]).
#[derive(Debug)]
pub(super) struct Replies<St> {
    /// The stream, until it gives the final reply.
    stream: Option<St>,
    /// Whether the call set `more`.
    more: bool,
    /// Tells when there's room for the next reply. It's `None` if the server has no limits.
    usage: Option<Usage>,
    /// When we last looked for the client and found it there, if we did.
    ///
    /// We keep it here because `MultiServer` starts to wait for the next reply anew each time that
    /// it accepts a connection.
    last_look: Option<Instant>,
}

impl<St> Replies<St> {
    /// The replies to a call, which set `more` or not, from `stream`.
    ///
    /// `usage` is further counters for the connection of the client, if the server has limits.
    pub(super) fn new(stream: St, more: bool, usage: Option<Usage>) -> Self {
        Self {
            stream: Some(stream),
            more,
            usage,
            last_look: None,
        }
    }

    /// The next reply, to send to the client of `conn`.
    ///
    /// If the client leaves before there is one, or we fail to read from it, this gives
    /// [`Unfinished`], as it does if the stream ends before the final reply. The log says which it
    /// was.
    pub(super) async fn next_for<Params, Error, Sock>(
        &mut self,
        conn: &mut Connection<Sock>,
    ) -> Option<Result<ReplyStreamItem<Params, Error>, Unfinished>>
    where
        St: Stream<Item = ReplyStreamItem<Params, Error>> + Unpin,
        Sock: Socket,
    {
        let id = conn.id();
        loop {
            let last_look = self.last_look;
            let client_left = async {
                if let Some(last_look) = last_look {
                    // Nothing tells us when the client leaves later, before we send it the next
                    // reply. So we look for it again when something else wakes the server.
                    poll_fn(|_| {
                        if last_look.elapsed() < LOOK_INTERVAL {
                            Poll::Pending
                        } else {
                            Poll::Ready(())
                        }
                    })
                    .await;
                }

                conn.peer_left().await
            };
            // The stream comes first, so that we don't look for the client while there's a reply
            // ready.
            let reply = match select(self.next(), pin!(client_left)).await {
                Either::Left((reply, _)) => {
                    if let Some(Err(Unfinished)) = &reply {
                        warn!(
                            "The replies to client {} ended without the final one, closing it",
                            id
                        );
                    }

                    reply
                }
                Either::Right((Ok(true), _)) => {
                    debug!("Client {} left before the final reply", id);

                    return Some(Err(Unfinished));
                }
                Either::Right((Ok(false), _)) => {
                    self.last_look = Some(Instant::now());

                    continue;
                }
                Either::Right((Err(e), _)) => {
                    debug!("Error reading from client {}: {:?}", id, e);

                    return Some(Err(Unfinished));
                }
            };
            if self.stream.is_none() {
                // The service is done with the call and with the file descriptors that came with
                // it.
                conn.read_mut().count_fds();
            }

            return reply;
        }
    }
}

impl<St, Params, Error> Stream for Replies<St>
where
    St: Stream<Item = ReplyStreamItem<Params, Error>> + Unpin,
{
    type Item = Result<ReplyStreamItem<Params, Error>, Unfinished>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let Some(stream) = &mut this.stream else {
            return Poll::Ready(None);
        };
        // The stream makes the next reply, with its file descriptors, only once there's room.
        if let Some(usage) = &this.usage {
            ready!(usage.poll_room_for_reply(cx));
        }
        let Some(item) = ready!(stream.poll_next_unpin(cx)) else {
            this.stream = None;

            return Poll::Ready(Some(Err(Unfinished)));
        };
        #[cfg(feature = "std")]
        let (reply, fds) = item;
        #[cfg(not(feature = "std"))]
        let reply = item;
        let continues = matches!(&reply, Ok(reply) if reply.continues() == Some(true));
        let reply = if this.more {
            reply
        } else {
            reply.map(|reply| reply.set_continues(None))
        };
        if !this.more || !continues {
            this.stream = None;
        }

        #[cfg(feature = "std")]
        return Poll::Ready(Some(Ok((reply, fds))));
        #[cfg(not(feature = "std"))]
        Poll::Ready(Some(Ok(reply)))
    }
}

/// The server couldn't send the final reply because the stream ended early, the client
/// disconnected, or a read failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unfinished;

/// How long we wait at least before we look for the same client again.
///
/// Each look takes up to two system calls, which would add up if a busy server looked for its
/// clients all the time.
const LOOK_INTERVAL: Duration = Duration::from_secs(1);

/// The time in builds without `std`, which have no clock. It stands still, so we never look for a
/// client again.
#[cfg(not(feature = "std"))]
#[derive(Debug, Clone, Copy)]
struct Instant;

#[cfg(not(feature = "std"))]
impl Instant {
    fn now() -> Self {
        Self
    }

    fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    #[cfg(all(feature = "std", any(target_os = "linux", target_os = "android")))]
    use core::cell::Cell;
    use core::{future::Future, task::Waker};

    #[cfg(all(feature = "std", any(target_os = "linux", target_os = "android")))]
    use futures_util::FutureExt;
    use futures_util::stream;
    #[cfg(feature = "std")]
    use serde::de::IgnoredAny;

    use super::*;
    #[cfg(all(feature = "std", any(target_os = "linux", target_os = "android")))]
    use crate::test_utils::fds::file;
    use crate::{Reply, test_utils::mock_socket::MockSocket};
    #[cfg(feature = "std")]
    use crate::{connection::Limits, test_utils::fds::fd};

    #[test]
    fn client_that_stopped_writing_is_looked_for_once_per_interval() {
        let mut conn = Connection::new(MockSocket::with_responses(&[]));
        let mut replies = Replies::new(stream::pending::<ReplyStreamItem<(), ()>>(), true, None);
        let mut cx = Context::from_waker(Waker::noop());
        let mut num_looks = |replies: &mut Replies<_>| {
            // `MultiServer` starts to wait anew each time that it accepts a connection.
            for _ in 0..3 {
                let next = pin!(replies.next_for(&mut conn));
                assert!(next.poll(&mut cx).is_pending());
            }

            conn.read().read_half().num_reads()
        };
        assert_eq!(num_looks(&mut replies), 1);

        // Without `std`, there's no clock.
        #[cfg(feature = "std")]
        {
            replies.last_look = Instant::now().checked_sub(LOOK_INTERVAL);
            assert_eq!(num_looks(&mut replies), 2);
        }
    }

    #[cfg(feature = "std")]
    #[test]
    fn replies_end_if_the_next_call_breaks_the_protocol() {
        // File descriptors have to come with the first byte of a call, not in the middle of it.
        let fd = std::fs::File::open("/dev/null").unwrap().into();
        let reads: [&[u8]; 2] = [b"{\"method\":", b"\"org."];
        let fds = Vec::from([Vec::new(), Vec::from([fd])]);
        let mut conn = Connection::new(MockSocket::with_reads(&reads, fds));
        conn.read_mut().set_receive_fds(true);
        let mut replies = Replies::new(stream::pending::<ReplyStreamItem<(), ()>>(), true, None);

        let mut next = pin!(replies.next_for(&mut conn));
        let mut cx = Context::from_waker(Waker::noop());
        // The connection lets others run between the two reads.
        assert!(next.as_mut().poll(&mut cx).is_pending());
        let next = next.poll(&mut cx);
        assert!(
            matches!(next, Poll::Ready(Some(Err(Unfinished)))),
            "{next:?}"
        );
    }

    #[cfg(feature = "std")]
    #[tokio::test]
    async fn fds_of_the_call_make_room_once_the_stream_gave_the_final_reply() {
        let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Watch\",\"more\":true}\0"];
        let fds = Vec::from([Vec::from([fd(), fd(), fd()])]);
        let mut conn = Connection::new(MockSocket::with_reads(&reads, fds).staying_open());
        conn.read_mut().set_receive_fds(true);
        // This has room for 12. The connection takes up 2 of them.
        let mut limits = Limits::with_max_fds(16);
        conn.set_usage(limits.new_usage(None));
        conn.receive_call::<IgnoredAny>().await.unwrap();

        let replies = [Some(true), None].map(|continues| {
            let reply = Reply::new(Some(())).set_continues(continues);

            (Ok::<_, ()>(reply), Vec::new())
        });
        let mut replies = Replies::new(stream::iter(replies), true, conn.another_usage());
        let mut rooms = Vec::new();
        while replies.next_for(&mut conn).await.is_some() {
            rooms.push(limits.room());
        }
        assert_eq!(rooms, [7, 10]);
    }

    // Only Linux limits the file descriptors that are sent but not read yet.
    #[cfg(all(feature = "std", any(target_os = "linux", target_os = "android")))]
    #[test]
    fn stream_makes_the_next_reply_only_once_there_is_room_for_it() {
        // This has room for 12.
        let mut limits = Limits::with_max_fds(16);
        let mut conn = Connection::new(MockSocket::with_responses(&[]).staying_open());
        conn.set_usage(limits.new_usage(None));
        let num_made = Cell::new(0);
        let replies = stream::repeat_with(|| {
            num_made.set(num_made.get() + 1);
            let reply = Reply::new(Some(())).set_continues(Some(true));

            (Ok::<_, ()>(reply), Vec::new())
        });
        let mut replies = Replies::new(replies, true, conn.another_usage());
        assert!(replies.next_for(&mut conn).now_or_never().is_some());

        {
            // Another client leaves more than a third of these unread.
            let mut other = Connection::new(MockSocket::with_responses(&[]).never_read());
            other.set_usage(limits.new_usage(None));
            let files = (0..5).map(|_| file().into()).collect();
            other.enqueue(&Reply::<()>::new(None), files).unwrap();
            assert!(other.flush_to_client().now_or_never().is_none());
            assert!(replies.next_for(&mut conn).now_or_never().is_none());
            assert_eq!(num_made.get(), 1);
        }
        assert!(replies.next_for(&mut conn).now_or_never().is_some());
    }

    #[tokio::test]
    async fn calls_with_more_get_the_replies_up_to_the_final_one() {
        // The replies after the final one aren't sent.
        let replies = collect(true, [Ok(Some(true)), Ok(None), Ok(Some(true))]).await;
        assert_eq!(replies, [Ok(Ok(Some(true))), Ok(Ok(None))]);

        let replies = collect(true, [Ok(Some(true)), Ok(Some(false)), Ok(None)]).await;
        assert_eq!(replies, [Ok(Ok(Some(true))), Ok(Ok(Some(false)))]);

        // An error reply is final.
        let replies = collect(true, [Ok(Some(true)), Err(()), Ok(None)]).await;
        assert_eq!(replies, [Ok(Ok(Some(true))), Ok(Err(()))]);
    }

    #[tokio::test]
    async fn calls_without_more_get_the_first_reply_alone() {
        for first in [Some(true), Some(false), None] {
            let replies = collect(false, [Ok(first), Ok(None)]).await;
            assert_eq!(replies, [Ok(Ok(None))], "{first:?}");
        }

        let replies = collect(false, [Err(()), Ok(None)]).await;
        assert_eq!(replies, [Ok(Err(()))]);
    }

    #[tokio::test]
    async fn replies_without_the_final_one_are_unfinished() {
        let replies = collect(true, [Ok(Some(true)), Ok(Some(true))]).await;
        assert_eq!(
            replies,
            [Ok(Ok(Some(true))), Ok(Ok(Some(true))), Err(Unfinished)]
        );

        for more in [true, false] {
            let replies = collect(more, []).await;
            assert_eq!(replies, [Err(Unfinished)], "more: {more}");
        }
    }

    /// The replies that a call that set `more`, or not, gets from a stream of replies that set
    /// `continues` as `replies` have it, or of error replies, with whether each set `continues`.
    async fn collect<const N: usize>(
        more: bool,
        replies: [Result<Option<bool>, ()>; N],
    ) -> Vec<Result<Result<Option<bool>, ()>, Unfinished>> {
        let replies = replies.map(|reply| {
            let reply = reply.map(|continues| Reply::new(Some(())).set_continues(continues));

            #[cfg(feature = "std")]
            return (reply, Vec::new());
            #[cfg(not(feature = "std"))]
            reply
        });

        Replies::new(stream::iter(replies), more, None)
            .map(|item| {
                let reply = item?;
                #[cfg(feature = "std")]
                let (reply, _fds) = reply;

                Ok(reply.map(|reply| reply.continues()))
            })
            .collect()
            .await
    }
}
