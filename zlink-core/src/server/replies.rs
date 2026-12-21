//! The replies that a method call gets from the stream of a method that can send more than one.

use core::{
    pin::Pin,
    task::{Context, Poll, ready},
};

use futures_util::{Stream, StreamExt};

use super::service::ReplyStreamItem;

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
}

impl<St> Replies<St> {
    /// The replies to a call, which set `more` or not, from `stream`.
    pub(super) fn new(stream: St, more: bool) -> Self {
        Self {
            stream: Some(stream),
            more,
        }
    }
}

impl<St, Params, Error> Stream for Replies<St>
where
    St: Stream<Item = ReplyStreamItem<Params, Error>> + Unpin,
{
    type Item = Result<ReplyStreamItem<Params, Error>, Unfinished>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let Some(stream) = &mut self.stream else {
            return Poll::Ready(None);
        };
        let Some(item) = ready!(stream.poll_next_unpin(cx)) else {
            self.stream = None;

            return Poll::Ready(Some(Err(Unfinished)));
        };
        #[cfg(feature = "std")]
        let (reply, fds) = item;
        #[cfg(not(feature = "std"))]
        let reply = item;
        let continues = matches!(&reply, Ok(reply) if reply.continues() == Some(true));
        let reply = if self.more {
            reply
        } else {
            reply.map(|reply| reply.set_continues(None))
        };
        if !self.more || !continues {
            self.stream = None;
        }

        #[cfg(feature = "std")]
        return Poll::Ready(Some(Ok((reply, fds))));
        #[cfg(not(feature = "std"))]
        Poll::Ready(Some(Ok(reply)))
    }
}

/// The stream of a method ended before it gave the final reply to the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unfinished;

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use futures_util::stream;

    use super::*;
    use crate::Reply;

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

        Replies::new(stream::iter(replies), more)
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
