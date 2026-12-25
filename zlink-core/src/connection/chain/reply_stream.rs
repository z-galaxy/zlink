use core::{
    fmt::{self, Debug},
    pin::Pin,
    task::{Context, Poll},
};
use futures_util::stream::{Stream, unfold};
use pin_project_lite::pin_project;
use serde::de::DeserializeOwned;

use super::Calls;
use crate::{
    Error, Result,
    connection::{Connection, Socket, write_connection::QueuedCalls},
    reply,
};

#[cfg(feature = "std")]
use std::os::fd::OwnedFd;

/// Type alias for chain reply results.
///
/// In std mode, includes file descriptors received with the reply.
/// In no_std mode, just the reply result.
#[cfg(feature = "std")]
pub(crate) type ChainResult<Params, ReplyError> =
    (reply::Result<Params, ReplyError>, alloc::vec::Vec<OwnedFd>);

#[cfg(not(feature = "std"))]
pub(crate) type ChainResult<Params, ReplyError> = reply::Result<Params, ReplyError>;

/// The stream of the replies to `reply_count` method calls, which `connection` receives. Before the
/// first of these, it discards the replies to the `earlier_calls`, made before them, that weren't
/// received yet.
///
/// A call made with `more`, whose index among the calls is in `calls.more_calls`, gets replies
/// until one doesn't continue, and any other call one reply, which mustn't continue. An error reply
/// is the last reply to its call. The stream ends after any other error, as it can't tell which
/// call the replies after it belong to.
///
/// The replies to a call whose index is in `calls.fds_calls` come with their file descriptors (see
/// `Calls::expected_fds`).
///
/// If the stream is `sending`, it sends what `connection` still has queued while it receives the
/// replies, and ends only once all of that is sent, or after an error.
pub(super) fn new<'c, S, Params, ReplyError>(
    connection: &'c mut Connection<S>,
    earlier_calls: QueuedCalls,
    reply_count: usize,
    calls: Calls,
    sending: bool,
) -> ReplyStream<impl Stream<Item = Result<ChainResult<Params, ReplyError>>> + 'c>
where
    S: Socket,
    Params: DeserializeOwned + Debug,
    ReplyError: DeserializeOwned + Debug,
{
    // State is (connection, current_index, calls, sending). The connection moves into the future
    // that receives each reply, and back out with the reply, so that the read in flight stays in
    // that future from one poll to the next: `ReadHalf::read` has to be cancel safe, but a read
    // dropped while pending needn't have its task woken, so a stream that created the read afresh
    // on each poll could wait for good.
    let replies = unfold(
        (connection, 0, calls, sending),
        move |(conn, mut current_index, calls, mut sending)| async move {
            if current_index >= reply_count {
                if !sending {
                    return None;
                }
                // Only `oneway` calls can be left to write. The peer sends no replies to them, so
                // it reads them all even though we read nothing meanwhile.
                let error = conn.write.flush().await.err()?;

                return Some((Err(error), (conn, current_index, calls, false)));
            }

            let more = calls.more_calls.binary_search(&current_index).is_ok();
            #[cfg(feature = "std")]
            let fds = calls.expected_fds(current_index);
            // This future holds no reply across an `.await`, so that the stream is `Send` even if
            // the replies aren't.
            let item = async {
                if sending {
                    sending = conn
                        .flush_until_reply(
                            earlier_calls,
                            #[cfg(feature = "std")]
                            fds,
                        )
                        .await?;
                }

                let read = &mut conn.read;
                read.discard_replies(
                    earlier_calls,
                    #[cfg(feature = "std")]
                    fds,
                )
                .await?;

                read.receive_reply_to::<Params, ReplyError>(
                    more,
                    #[cfg(feature = "std")]
                    fds,
                )
                .await
            }
            .await;
            let item_ref = item.as_ref();
            #[cfg(feature = "std")]
            // In std mode, we need to ignore the FDs.
            let item_ref = item_ref.map(|r| &r.0);

            // Update index based on result.
            match item_ref {
                Ok(Ok(r)) if r.continues() != Some(true) => {
                    current_index += 1;
                }
                Ok(Ok(_)) => {
                    // Streaming reply, don't increment index yet.
                }
                Ok(Err(_)) | Err(Error::VarlinkService(_) | Error::UnknownErrorReply(_)) => {
                    // For error replies, including those of the `org.varlink.service`
                    // interface and unknown ones, always increment since there won't be more
                    // replies to the call.
                    current_index += 1;
                }
                Err(_) => {
                    // General error, mark stream as done, and leave the rest of the calls queued.
                    current_index = reply_count;
                    sending = false;
                }
            }

            Some((item, (conn, current_index, calls, sending)))
        },
    );

    ReplyStream { replies }
}

pin_project! {
    /// A stream of replies from a chain of method calls.
    ///
    /// It holds the stream of the replies itself, not in a box as a `dyn Stream`, which would hide
    /// whether that stream is `Send`. That stream can't implement `Debug`, as it holds the future
    /// of an `async` block, so this type implements it instead.
    pub(super) struct ReplyStream<S> {
        #[pin]
        replies: S,
    }
}

impl<S> Debug for ReplyStream<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplyStream").finish_non_exhaustive()
    }
}

impl<S> Stream for ReplyStream<S>
where
    S: Stream,
{
    type Item = S::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.project().replies.poll_next(cx)
    }
}
