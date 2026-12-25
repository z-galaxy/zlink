//! Chain method calls.

mod reply_stream;

use crate::{
    Call, Connection, Result,
    connection::{Socket, write_connection::QueuedCalls},
};
#[cfg(feature = "std")]
use crate::{Fd, connection::ExpectedFds};
use alloc::vec::Vec;
use core::fmt::Debug;
use futures_util::stream::Stream;
use reply_stream::ChainResult;
use serde::{Serialize, de::DeserializeOwned};

/// A chain of method calls that will be sent together.
///
/// Use [`Connection::chain_call`] to create a new chain, extend it with [`Chain::append`] and send
/// the entire chain using [`Chain::send`] or [`Chain::send_ignore_replies`].
///
/// A chain can have any number of calls, as long as what the connection has queued takes no more
/// than 100 MiB (see [`Chain::append`]). If it doesn't fit the buffers of the socket, which are
/// much smaller, a part of it is sent while you receive the replies (see [`Chain::send`]).
///
/// Oneway calls (where `Call::oneway() == Some(true)`) do not expect replies and are handled
/// automatically by the chain.
#[derive(Debug)]
pub struct Chain<'c, S: Socket> {
    pub(super) connection: &'c mut Connection<S>,
    pub(super) call_count: usize,
    pub(super) reply_count: usize,
    // The calls of the connection before the first one of the chain.
    earlier_calls: QueuedCalls,
    // The calls that get replies of their own kind.
    calls: Calls,
}

impl<'c, S> Chain<'c, S>
where
    S: Socket,
{
    /// Create a new chain with the first call.
    pub(super) fn new<#[cfg(feature = "std")] 'f, Method>(
        connection: &'c mut Connection<S>,
        call: &Call<Method>,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'f>>,
    ) -> Result<Self>
    where
        Method: Serialize + Debug,
    {
        connection.read.fail_if_broken()?;
        let earlier_calls = connection.write.calls;
        #[cfg(feature = "std")]
        connection.write.enqueue_call(call, fds)?;
        #[cfg(not(feature = "std"))]
        connection.write.enqueue_call(call)?;

        let mut chain = Chain {
            connection,
            call_count: 0,
            reply_count: 0,
            earlier_calls,
            calls: Calls::default(),
        };
        chain.count(call);

        Ok(chain)
    }

    /// Append another method call to the chain.
    ///
    /// The call will be enqueued but not sent until [`Chain::send`] is called, or, if the chain is
    /// dropped instead, until the connection sends its next message or is flushed. Note that one
    /// way calls (where `Call::oneway() == Some(true)`) do not receive replies.
    ///
    /// Calls with `more == Some(true)` will stream multiple replies until a reply with
    /// `continues != Some(true)` is received.
    ///
    /// In std mode, the `fds` parameter contains file descriptors to send along with the call (see
    /// [`Fd`]).
    ///
    /// # Errors
    ///
    /// Fails with [`Error::Json`] if the call can't be serialized, as one with a float that is NaN
    /// or infinite can't (see [`WriteConnection`]), and with [`Error::BufferOverflow`] if the calls
    /// queued on the connection would take more than 100 MiB with it. In std mode, it also fails
    /// with `Error::Io` if a borrowed file descriptor can't be duplicated. The calls appended to
    /// the chain before stay queued in each case: the connection sends them before the next message
    /// that it sends, and their replies come before the reply to that message.
    /// [`Connection::call_method`] and the stream of a later chain discard them first, unless all
    /// of their own calls are `oneway`.
    ///
    /// [`Error::BufferOverflow`]: crate::Error::BufferOverflow
    /// [`Error::Json`]: crate::Error::Json
    /// [`WriteConnection`]: crate::connection::WriteConnection
    pub fn append<#[cfg(feature = "std")] 'f, Method>(
        mut self,
        call: &Call<Method>,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'f>>,
    ) -> Result<Self>
    where
        Method: Serialize + Debug,
    {
        #[cfg(feature = "std")]
        self.connection.write.enqueue_call(call, fds)?;
        #[cfg(not(feature = "std"))]
        self.connection.write.enqueue_call(call)?;
        self.count(call);

        Ok(self)
    }

    /// Send all enqueued calls and return a replies stream.
    ///
    /// This writes the enqueued calls together, and returns a stream that allows reading the
    /// replies.
    ///
    /// In std mode, each reply includes the file descriptors that came with it, if its call returns
    /// them (see `Call::return_fds`) or the connection receives them (see
    /// `ReadConnection::set_receive_fds`).
    ///
    /// Only the replies to a call that set `more` may continue (see [`Call::more`]). Any other
    /// reply that continues breaks the Varlink protocol: the stream ends with
    /// [`Error::ProtocolViolation`] then, and the connection receives nothing after it (see
    /// [`ReadConnection`]).
    ///
    /// The replies are only those to the calls of the chain: before the stream returns the first
    /// one, it waits for the replies to earlier calls that weren't received, and discards them, as
    /// [`Connection::call_method`] does. Dropping this future, or the stream before its end,
    /// doesn't cancel the calls: the service at the other end still sends the rest of the replies,
    /// which are discarded the same way before the reply to a later call is returned. If you don't
    /// want to wait for them, or they have no end, drop the connection. The calls that were already
    /// sent can still take effect then. Drop the connection too if one of the calls whose replies
    /// weren't received asks for an upgrade (see [`Call::upgrade`]): if the service accepted the
    /// upgrade, it takes the next call for data of the other protocol.
    ///
    /// This returns once all of the calls are sent, or once the first reply to them comes,
    /// whichever is first. The service can stop reading the calls until you receive its replies, so
    /// if the calls don't fit the buffers of the socket, the stream sends the rest of them while it
    /// receives the replies, and ends only once all of them are sent, or after an error. So if the
    /// chain ends in `oneway` calls, don't stop at the last reply, but poll the stream until it
    /// returns `None`. If the calls can't be sent, this or the stream fails at once, even if some
    /// of the replies are still to come.
    ///
    /// If you drop the stream before its end, or it ends with an error, the calls that weren't sent
    /// yet stay queued. A connection that can still be used (see [`ReadConnection`]) sends them
    /// before its next message, or when it's flushed. That can wait for good if replies to the
    /// chain are still to come, unless they're received meanwhile. A proxy method,
    /// [`Connection::call_method`] or another chain receives (and discards) them if it makes a call
    /// that gets a reply. `oneway` calls alone, [`Connection::send_call`] and
    /// [`Connection::flush`] receive nothing.
    ///
    /// The replies are of owned types (`DeserializeOwned`), as they can't borrow from the buffer
    /// that the connection reads into, which the next reply reuses. This limitation may be lifted
    /// in the future when Rust supports lending streams.
    ///
    /// The stream is `Send` if the connection and the futures of its socket are, so that a task
    /// that holds it across an `.await` can run on a multi-threaded runtime. It isn't `Unpin`, so
    /// it needs to be pinned to be polled, e.g. with [`core::pin::pin!`], or boxed with
    /// [`StreamExt::boxed`], or [`StreamExt::boxed_local`] if it isn't `Send`, which also gives it
    /// a type that can be named, e.g. to keep it in a field.
    ///
    /// [`StreamExt::boxed`]: futures_util::StreamExt::boxed
    /// [`StreamExt::boxed_local`]: futures_util::StreamExt::boxed_local
    /// [`Error::ProtocolViolation`]: crate::Error::ProtocolViolation
    /// [`ReadConnection`]: super::ReadConnection
    pub async fn send<ReplyParams, ReplyError>(
        self,
    ) -> Result<impl Stream<Item = Result<ChainResult<ReplyParams, ReplyError>>> + Debug + 'c>
    where
        ReplyParams: DeserializeOwned + Debug,
        ReplyError: DeserializeOwned + Debug,
    {
        // Whether we leave calls to the stream, which sends them while it receives the replies.
        let sending = if self.reply_count == 0 {
            self.connection.write.flush().await?;

            false
        } else {
            self.connection
                .flush_until_reply(
                    self.earlier_calls,
                    #[cfg(feature = "std")]
                    self.calls.expected_fds(0),
                )
                .await?
        };

        Ok(reply_stream::new(
            self.connection,
            self.earlier_calls,
            self.reply_count,
            self.calls,
            sending,
        ))
    }

    /// Send all enqueued calls and ignore the replies.
    ///
    /// This writes the enqueued calls together, and reads and discards all replies. Use this when
    /// you don't need to process the responses. As with [`Chain::send`], dropping the future
    /// doesn't cancel the calls.
    ///
    /// Error replies are ignored too, except for those of the `org.varlink.service` interface: this
    /// fails with the first of these once all of the calls are sent and all of the replies
    /// received. Any other error is returned at once.
    ///
    /// Note: Any file descriptors received with replies will also be discarded.
    pub async fn send_ignore_replies(self) -> Result<()> {
        use futures_util::StreamExt;
        use serde::de::IgnoredAny;

        let replies = self.send::<IgnoredAny, IgnoredAny>().await?;
        futures_util::pin_mut!(replies);

        let mut result = Ok(());
        while let Some(reply) = replies.next().await {
            match reply {
                Ok(_) => (),
                // The stream goes on after such an error, and can still have calls to send.
                Err(e @ crate::Error::VarlinkService(_)) => result = result.and(Err(e)),
                Err(e) => return Err(e),
            }
        }

        result
    }

    // Counts an enqueued call.
    fn count<Method>(&mut self, call: &Call<Method>) {
        if !call.oneway() {
            if call.more() {
                self.calls.more_calls.push(self.reply_count);
            }
            #[cfg(feature = "std")]
            if call.return_fds() {
                self.calls.fds_calls.push(self.reply_count);
            }
            #[cfg(feature = "std")]
            if call.upgrade() {
                self.calls.last_upgrade = Some(self.reply_count);
            }
            self.reply_count += 1;
        }
        self.call_count += 1;
    }
}

/// The calls of a chain that get replies of their own kind, by their indices among those that get
/// replies.
#[derive(Debug, Default)]
struct Calls {
    /// The calls that set `more`.
    more_calls: Vec<usize>,
    /// The calls whose replies come with file descriptors (see [`Call::return_fds`]).
    #[cfg(feature = "std")]
    fds_calls: Vec<usize>,
    /// The last call that asks for an upgrade (see [`Call::upgrade`]), after whose reply the peer
    /// can send file descriptors.
    #[cfg(feature = "std")]
    last_upgrade: Option<usize>,
}

#[cfg(feature = "std")]
impl Calls {
    /// The file descriptors that the receive of the replies to the call at `index` expects: those
    /// of its replies, and those that come after them, up to the replies to the last call whose
    /// replies, or what follows them, can come with some.
    ///
    /// A read can return the replies to the calls after the one that it's made for, and what
    /// follows the reply to a call that asks for an upgrade, which belongs to the protocol that the
    /// call upgrades the connection to, so the reads make room for file descriptors up to the
    /// replies to the last call in `fds_calls` or to the call at `last_upgrade`, and not after
    /// them.
    fn expected_fds(&self, index: usize) -> ExpectedFds {
        let before_last_fds = self.fds_calls.last().is_some_and(|last| index < *last);
        let up_to_last_upgrade = self.last_upgrade.is_some_and(|last| index <= last);

        ExpectedFds {
            message: self.fds_calls.binary_search(&index).is_ok(),
            later: before_last_fds || up_to_last_upgrade,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Call,
        connection::socket::{ReadHalf, ReadResult},
    };
    use alloc::{rc::Rc, sync::Arc, task::Wake};
    use core::{
        cell::RefCell,
        pin::{Pin, pin},
        sync::atomic::{AtomicBool, Ordering},
        task::{Context, Poll, Waker},
    };
    use futures_util::{FutureExt, Stream, pin_mut};
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(tag = "method")]
    struct GetUser {
        id: u32,
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct User {
        id: u32,
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct ApiError {
        code: i32,
    }

    // Use consolidated mock socket from test_utils.
    use crate::test_utils::mock_socket::{MockSocket, MockWriteHalf};

    #[tokio::test]
    async fn homogeneous_calls() -> crate::Result<()> {
        let responses = [r#"{"parameters":{"id":1}}"#, r#"{"parameters":{"id":2}}"#];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        let call1 = Call::new(GetUser { id: 1 });
        let call2 = Call::new(GetUser { id: 2 });

        #[cfg(feature = "std")]
        let replies = conn
            .chain_call::<GetUser>(&call1, vec![])?
            .append(&call2, vec![])?
            .send::<User, ApiError>()
            .await?;
        #[cfg(not(feature = "std"))]
        let replies = conn
            .chain_call::<GetUser>(&call1)?
            .append(&call2)?
            .send::<User, ApiError>()
            .await?;

        use futures_util::stream::StreamExt;
        pin_mut!(replies);

        #[cfg(feature = "std")]
        {
            let (user1, _fds) = replies.next().await.unwrap()?;
            let user1 = user1.unwrap();
            assert_eq!(user1.parameters().unwrap().id, 1);

            let (user2, _fds) = replies.next().await.unwrap()?;
            let user2 = user2.unwrap();
            assert_eq!(user2.parameters().unwrap().id, 2);
        }
        #[cfg(not(feature = "std"))]
        {
            let user1 = replies.next().await.unwrap()?.unwrap();
            assert_eq!(user1.parameters().unwrap().id, 1);

            let user2 = replies.next().await.unwrap()?.unwrap();
            assert_eq!(user2.parameters().unwrap().id, 2);
        }

        // No more replies should be available.
        let no_reply = replies.next().await;
        assert!(no_reply.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn replies_after_varlink_service_error() -> crate::Result<()> {
        let responses = [
            r#"{"error":"org.varlink.service.MethodNotFound","parameters":{"method":"GetUser"}}"#,
            r#"{"parameters":{"id":2}}"#,
        ];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        let call1 = Call::new(GetUser { id: 1 });
        let call2 = Call::new(GetUser { id: 2 });

        #[cfg(feature = "std")]
        let replies = conn
            .chain_call::<GetUser>(&call1, vec![])?
            .append(&call2, vec![])?
            .send::<User, ApiError>()
            .await?;
        #[cfg(not(feature = "std"))]
        let replies = conn
            .chain_call::<GetUser>(&call1)?
            .append(&call2)?
            .send::<User, ApiError>()
            .await?;

        use futures_util::stream::StreamExt;
        pin_mut!(replies);

        // The error reply to the first call doesn't end the replies to the others.
        let error = replies.next().await.unwrap().unwrap_err();
        let crate::Error::VarlinkService(error) = error else {
            panic!("unexpected error: {error:?}");
        };
        assert!(matches!(
            error.inner(),
            crate::varlink_service::Error::MethodNotFound { .. }
        ));

        #[cfg(feature = "std")]
        let (user, _fds) = replies.next().await.unwrap()?;
        #[cfg(not(feature = "std"))]
        let user = replies.next().await.unwrap()?;
        assert_eq!(user.unwrap().parameters().unwrap().id, 2);

        assert!(replies.next().await.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn replies_after_unknown_error() -> crate::Result<()> {
        let responses = [
            r#"{"error":"org.example.Unknown"}"#,
            r#"{"parameters":{"id":2}}"#,
        ];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        let call1 = Call::new(GetUser { id: 1 });
        let call2 = Call::new(GetUser { id: 2 });

        #[cfg(feature = "std")]
        let replies = conn
            .chain_call::<GetUser>(&call1, vec![])?
            .append(&call2, vec![])?
            .send::<User, ApiError>()
            .await?;
        #[cfg(not(feature = "std"))]
        let replies = conn
            .chain_call::<GetUser>(&call1)?
            .append(&call2)?
            .send::<User, ApiError>()
            .await?;

        use futures_util::stream::StreamExt;
        pin_mut!(replies);

        // The unknown error reply to the first call doesn't end the replies to the others.
        let error = replies.next().await.unwrap().unwrap_err();
        let crate::Error::UnknownErrorReply(name) = error else {
            panic!("unexpected error: {error:?}");
        };
        assert_eq!(name, "org.example.Unknown");

        #[cfg(feature = "std")]
        let (user, _fds) = replies.next().await.unwrap()?;
        #[cfg(not(feature = "std"))]
        let user = replies.next().await.unwrap()?;
        assert_eq!(user.unwrap().parameters().unwrap().id, 2);

        assert!(replies.next().await.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn replies_to_calls_that_cannot_fail() -> crate::Result<()> {
        let responses = [
            r#"{"error":"org.varlink.service.InvalidParameter","parameters":{"parameter":"id"}}"#,
            r#"{"parameters":{"id":2}}"#,
        ];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        let call1 = Call::new(GetUser { id: 1 });
        let call2 = Call::new(GetUser { id: 2 });

        #[cfg(feature = "std")]
        let replies = conn
            .chain_call::<GetUser>(&call1, vec![])?
            .append(&call2, vec![])?
            .send::<User, crate::reply::Infallible>()
            .await?;
        #[cfg(not(feature = "std"))]
        let replies = conn
            .chain_call::<GetUser>(&call1)?
            .append(&call2)?
            .send::<User, crate::reply::Infallible>()
            .await?;

        use futures_util::stream::StreamExt;
        pin_mut!(replies);

        // An error reply to a call that cannot fail is the error of its item.
        let error = replies.next().await.unwrap().unwrap_err();
        let crate::Error::VarlinkService(error) = error else {
            panic!("unexpected error: {error:?}");
        };
        assert!(matches!(
            error.inner(),
            crate::varlink_service::Error::InvalidParameter { .. }
        ));

        #[cfg(feature = "std")]
        let (user, _fds) = replies.next().await.unwrap()?;
        #[cfg(not(feature = "std"))]
        let user = replies.next().await.unwrap()?;
        assert_eq!(user.unwrap().parameters().unwrap().id, 2);

        assert!(replies.next().await.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn replies_end_at_a_malformed_reply() -> crate::Result<()> {
        let responses = [
            r#"{"parameters":{"id":1},"continues":true}"#,
            r#"{"parameters":{"di":2},"continues":true}"#,
            r#"{"parameters":{"id":3}}"#,
        ];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        let call1 = Call::new(GetUser { id: 1 }).set_more(true);
        let call2 = Call::new(GetUser { id: 3 });

        {
            #[cfg(feature = "std")]
            let replies = conn
                .chain_call::<GetUser>(&call1, vec![])?
                .append(&call2, vec![])?
                .send::<User, ApiError>()
                .await?;
            #[cfg(not(feature = "std"))]
            let replies = conn
                .chain_call::<GetUser>(&call1)?
                .append(&call2)?
                .send::<User, ApiError>()
                .await?;

            use futures_util::stream::StreamExt;
            pin_mut!(replies);

            #[cfg(feature = "std")]
            let (user, _fds) = replies.next().await.unwrap()?;
            #[cfg(not(feature = "std"))]
            let user = replies.next().await.unwrap()?;
            assert_eq!(user.unwrap().parameters().unwrap().id, 1);

            // Whether the malformed reply continues can't be told, nor which call the replies after
            // it belong to, so the replies end with its error.
            let error = replies.next().await.unwrap().unwrap_err();
            assert!(matches!(error, crate::Error::Json(_)), "{error:?}");
            assert!(replies.next().await.is_none());
        }

        // The reply after it is left to receive.
        #[cfg(feature = "std")]
        let (user, _fds) = conn.receive_reply::<User, ApiError>().await?;
        #[cfg(not(feature = "std"))]
        let user = conn.receive_reply::<User, ApiError>().await?;
        assert_eq!(user.unwrap().parameters().unwrap().id, 3);

        Ok(())
    }

    #[tokio::test]
    async fn replies_end_at_a_reply_that_continues_to_a_call_without_more() -> crate::Result<()> {
        let responses = [
            r#"{"parameters":{"id":1},"continues":true}"#,
            r#"{"parameters":{"id":2}}"#,
            r#"{"parameters":{"id":3},"continues":true}"#,
            r#"{"parameters":{"id":4}}"#,
        ];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        // The oneway call gets no reply, so the replies are those of the other two.
        let call1 = Call::new(GetUser { id: 0 }).set_oneway(true);
        let call2 = Call::new(GetUser { id: 1 }).set_more(true);
        let call3 = Call::new(GetUser { id: 3 });

        {
            #[cfg(feature = "std")]
            let replies = conn
                .chain_call::<GetUser>(&call1, vec![])?
                .append(&call2, vec![])?
                .append(&call3, vec![])?
                .send::<User, ApiError>()
                .await?;
            #[cfg(not(feature = "std"))]
            let replies = conn
                .chain_call::<GetUser>(&call1)?
                .append(&call2)?
                .append(&call3)?
                .send::<User, ApiError>()
                .await?;

            use futures_util::stream::StreamExt;
            pin_mut!(replies);

            for id in [1, 2] {
                #[cfg(feature = "std")]
                let (user, _fds) = replies.next().await.unwrap()?;
                #[cfg(not(feature = "std"))]
                let user = replies.next().await.unwrap()?;
                assert_eq!(user.unwrap().parameters().unwrap().id, id);
            }

            // The call without `more` gets one reply, which can't continue.
            let error = replies.next().await.unwrap().unwrap_err();
            assert!(
                matches!(error, crate::Error::ProtocolViolation),
                "{error:?}"
            );
            assert!(replies.next().await.is_none());
        }

        // The connection receives nothing after it.
        let result = conn.receive_reply::<User, ApiError>().await;
        assert!(
            matches!(result, Err(crate::Error::ProtocolViolation)),
            "{result:?}"
        );

        Ok(())
    }

    #[test]
    fn replies_keep_the_read_in_flight() -> crate::Result<()> {
        let wire = Rc::new(RefCell::new(Wire::default()));
        let mut conn = Connection::new(ForgetfulSocket(wire.clone()));
        let call = Call::new(GetUser { id: 1 });
        #[cfg(feature = "std")]
        let chain = conn.chain_call::<GetUser>(&call, vec![])?;
        #[cfg(not(feature = "std"))]
        let chain = conn.chain_call::<GetUser>(&call)?;
        let replies = chain.send::<User, ApiError>().now_or_never();
        let mut replies = pin!(replies.expect("the call isn't sent at once")?);
        let task = Arc::new(Task::default());
        let waker = Waker::from(task.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(replies.as_mut().poll_next(&mut cx).is_pending());

        // The reply comes in, and the socket wakes the read that waits for it, which it couldn't if
        // the stream had dropped that read.
        let data = br#"{"parameters":{"id":1}}"#;
        wire.borrow_mut().data.extend_from_slice(data);
        wire.borrow_mut().data.push(b'\0');
        let waiting = wire.borrow_mut().waiting.take();
        waiting.expect("the read in flight was dropped").wake();
        assert!(task.woken.load(Ordering::Relaxed));

        let Poll::Ready(Some(result)) = replies.as_mut().poll_next(&mut cx) else {
            panic!("the reply isn't received");
        };
        #[cfg(feature = "std")]
        let (user, _fds) = result?;
        #[cfg(not(feature = "std"))]
        let user = result?;
        assert_eq!(user.unwrap().parameters().unwrap().id, 1);
        assert!(matches!(replies.poll_next(&mut cx), Poll::Ready(None)));

        Ok(())
    }

    #[tokio::test]
    async fn oneway_calls_no_reply() -> crate::Result<()> {
        // Only the first call expects a reply; the second is oneway.
        let responses = [r#"{"parameters":{"id":1}}"#];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        let get_user = Call::new(GetUser { id: 1 });
        let oneway_call = Call::new(GetUser { id: 2 }).set_oneway(true);

        #[cfg(feature = "std")]
        let replies = conn
            .chain_call::<GetUser>(&get_user, vec![])?
            .append(&oneway_call, vec![])?
            .send::<User, ApiError>()
            .await?;
        #[cfg(not(feature = "std"))]
        let replies = conn
            .chain_call::<GetUser>(&get_user)?
            .append(&oneway_call)?
            .send::<User, ApiError>()
            .await?;

        use futures_util::stream::StreamExt;
        pin_mut!(replies);

        #[cfg(feature = "std")]
        {
            let (user, _fds) = replies.next().await.unwrap()?;
            let user = user.unwrap();
            assert_eq!(user.parameters().unwrap().id, 1);
        }
        #[cfg(not(feature = "std"))]
        {
            let user = replies.next().await.unwrap()?.unwrap();
            assert_eq!(user.parameters().unwrap().id, 1);
        }

        // No more replies should be available.
        let no_reply = replies.next().await;
        assert!(no_reply.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn more_calls_with_streaming() -> crate::Result<()> {
        let responses = [
            r#"{"parameters":{"id":1},"continues":true}"#,
            r#"{"parameters":{"id":2},"continues":true}"#,
            r#"{"parameters":{"id":3},"continues":false}"#,
            r#"{"parameters":{"id":4}}"#,
        ];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        let more_call = Call::new(GetUser { id: 1 }).set_more(true);
        let regular_call = Call::new(GetUser { id: 2 });

        #[cfg(feature = "std")]
        let replies = conn
            .chain_call::<GetUser>(&more_call, vec![])?
            .append(&regular_call, vec![])?
            .send::<User, ApiError>()
            .await?;
        #[cfg(not(feature = "std"))]
        let replies = conn
            .chain_call::<GetUser>(&more_call)?
            .append(&regular_call)?
            .send::<User, ApiError>()
            .await?;

        use futures_util::stream::StreamExt;
        pin_mut!(replies);

        // First call - streaming replies
        #[cfg(feature = "std")]
        {
            let (user1, _fds) = replies.next().await.unwrap()?;
            let user1 = user1.unwrap();
            assert_eq!(user1.parameters().unwrap().id, 1);
            assert_eq!(user1.continues(), Some(true));

            let (user2, _fds) = replies.next().await.unwrap()?;
            let user2 = user2.unwrap();
            assert_eq!(user2.parameters().unwrap().id, 2);
            assert_eq!(user2.continues(), Some(true));

            let (user3, _fds) = replies.next().await.unwrap()?;
            let user3 = user3.unwrap();
            assert_eq!(user3.parameters().unwrap().id, 3);
            assert_eq!(user3.continues(), Some(false));

            // Second call - single reply
            let (user4, _fds) = replies.next().await.unwrap()?;
            let user4 = user4.unwrap();
            assert_eq!(user4.parameters().unwrap().id, 4);
            assert_eq!(user4.continues(), None);
        }
        #[cfg(not(feature = "std"))]
        {
            let user1 = replies.next().await.unwrap()?.unwrap();
            assert_eq!(user1.parameters().unwrap().id, 1);
            assert_eq!(user1.continues(), Some(true));

            let user2 = replies.next().await.unwrap()?.unwrap();
            assert_eq!(user2.parameters().unwrap().id, 2);
            assert_eq!(user2.continues(), Some(true));

            let user3 = replies.next().await.unwrap()?.unwrap();
            assert_eq!(user3.parameters().unwrap().id, 3);
            assert_eq!(user3.continues(), Some(false));

            // Second call - single reply
            let user4 = replies.next().await.unwrap()?.unwrap();
            assert_eq!(user4.parameters().unwrap().id, 4);
            assert_eq!(user4.continues(), None);
        }

        // No more replies should be available.
        let no_reply = replies.next().await;
        assert!(no_reply.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn stream_interface_works() -> crate::Result<()> {
        use futures_util::stream::StreamExt;

        let responses = [
            r#"{"parameters":{"id":1}}"#,
            r#"{"parameters":{"id":2}}"#,
            r#"{"parameters":{"id":3}}"#,
        ];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        let call1 = Call::new(GetUser { id: 1 });
        let call2 = Call::new(GetUser { id: 2 });
        let call3 = Call::new(GetUser { id: 3 });

        #[cfg(feature = "std")]
        let replies = conn
            .chain_call::<GetUser>(&call1, vec![])?
            .append(&call2, vec![])?
            .append(&call3, vec![])?
            .send::<User, ApiError>()
            .await?;
        #[cfg(not(feature = "std"))]
        let replies = conn
            .chain_call::<GetUser>(&call1)?
            .append(&call2)?
            .append(&call3)?
            .send::<User, ApiError>()
            .await?;

        // Use Stream's collect method to gather all results
        pin_mut!(replies);
        let results: Vec<_> = replies.collect().await;
        assert_eq!(results.len(), 3);

        // Verify all results are successful
        #[cfg(feature = "std")]
        for (i, result) in results.into_iter().enumerate() {
            let (reply, _fds) = result?;
            let user = reply.unwrap();
            assert_eq!(user.parameters().unwrap().id, (i + 1) as u32);
        }
        #[cfg(not(feature = "std"))]
        for (i, result) in results.into_iter().enumerate() {
            let user = result?.unwrap();
            assert_eq!(user.parameters().unwrap().id, (i + 1) as u32);
        }

        Ok(())
    }

    #[tokio::test]
    async fn heterogeneous_calls() -> crate::Result<()> {
        // Types for heterogeneous calls test
        #[derive(Debug, Serialize, Deserialize)]
        #[serde(tag = "method")]
        enum HeterogeneousMethods {
            GetUser { id: u32 },
            GetPost { post_id: u32 },
            DeleteUser { user_id: u32 },
        }

        #[derive(Debug, Serialize, Deserialize)]
        #[serde(untagged)]
        enum HeterogeneousResponses {
            Post(Post),
            User(User),
            DeleteResult(DeleteResult),
        }

        #[derive(Debug, Serialize, Deserialize)]
        struct DeleteResult {
            success: bool,
        }

        #[derive(Debug, Serialize, Deserialize)]
        struct Post {
            id: u32,
            title: String,
        }

        #[derive(Debug, Serialize, Deserialize)]
        #[serde(untagged)]
        enum HeterogeneousErrors {
            User(ApiError),
            Post(PostError),
            Delete(DeleteError),
        }

        #[derive(Debug, Serialize, Deserialize)]
        struct DeleteError {
            reason: String,
        }

        #[derive(Debug, Serialize, Deserialize)]
        struct PostError {
            message: String,
        }

        let responses = [
            r#"{"parameters":{"id":1}}"#,
            r#"{"parameters":{"id":123,"title":"Test Post"}}"#,
            r#"{"parameters":{"success":true}}"#,
        ];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        let get_user_call = Call::new(HeterogeneousMethods::GetUser { id: 1 });
        let get_post_call = Call::new(HeterogeneousMethods::GetPost { post_id: 123 });
        let delete_user_call = Call::new(HeterogeneousMethods::DeleteUser { user_id: 456 });

        #[cfg(feature = "std")]
        let replies = conn
            .chain_call::<HeterogeneousMethods>(&get_user_call, vec![])?
            .append(&get_post_call, vec![])?
            .append(&delete_user_call, vec![])?
            .send::<HeterogeneousResponses, HeterogeneousErrors>()
            .await?;
        #[cfg(not(feature = "std"))]
        let replies = conn
            .chain_call::<HeterogeneousMethods>(&get_user_call)?
            .append(&get_post_call)?
            .append(&delete_user_call)?
            .send::<HeterogeneousResponses, HeterogeneousErrors>()
            .await?;

        use futures_util::stream::StreamExt;
        pin_mut!(replies);

        #[cfg(feature = "std")]
        {
            // First response: User
            let (user_response, _fds) = replies.next().await.unwrap()?;
            let user_response = user_response.unwrap();
            if let HeterogeneousResponses::User(user) = user_response.parameters().unwrap() {
                assert_eq!(user.id, 1);
            } else {
                panic!("Expected User response");
            }

            // Second response: Post
            let (post_response, _fds) = replies.next().await.unwrap()?;
            let post_response = post_response.unwrap();
            if let HeterogeneousResponses::Post(post) = post_response.parameters().unwrap() {
                assert_eq!(post.id, 123);
                assert_eq!(post.title, "Test Post");
            } else {
                panic!("Expected Post response");
            }

            // Third response: DeleteResult
            let (delete_response, _fds) = replies.next().await.unwrap()?;
            let delete_response = delete_response.unwrap();
            if let HeterogeneousResponses::DeleteResult(result) =
                delete_response.parameters().unwrap()
            {
                assert!(result.success);
            } else {
                panic!("Expected DeleteResult response");
            }
        }
        #[cfg(not(feature = "std"))]
        {
            // First response: User
            let user_response = replies.next().await.unwrap()?.unwrap();
            if let HeterogeneousResponses::User(user) = user_response.parameters().unwrap() {
                assert_eq!(user.id, 1);
            } else {
                panic!("Expected User response");
            }

            // Second response: Post
            let post_response = replies.next().await.unwrap()?.unwrap();
            if let HeterogeneousResponses::Post(post) = post_response.parameters().unwrap() {
                assert_eq!(post.id, 123);
                assert_eq!(post.title, "Test Post");
            } else {
                panic!("Expected Post response");
            }

            // Third response: DeleteResult
            let delete_response = replies.next().await.unwrap()?.unwrap();
            if let HeterogeneousResponses::DeleteResult(result) =
                delete_response.parameters().unwrap()
            {
                assert!(result.success);
            } else {
                panic!("Expected DeleteResult response");
            }
        }

        // No more replies should be available.
        let no_reply = replies.next().await;
        assert!(no_reply.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn chain_from_iter() -> crate::Result<()> {
        use futures_util::stream::StreamExt;

        let responses = [
            r#"{"parameters":{"id":1}}"#,
            r#"{"parameters":{"id":2}}"#,
            r#"{"parameters":{"id":3}}"#,
        ];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        let replies = conn
            .chain_from_iter::<GetUser, _, _>((1..=3).map(|id| GetUser { id }))?
            .send::<User, ApiError>()
            .await?;

        pin_mut!(replies);
        let results: Vec<_> = replies.collect().await;
        assert_eq!(results.len(), 3);

        #[cfg(feature = "std")]
        for (i, result) in results.into_iter().enumerate() {
            let (reply, _fds) = result?;
            let user = reply.unwrap();
            assert_eq!(user.parameters().unwrap().id, (i + 1) as u32);
        }
        #[cfg(not(feature = "std"))]
        for (i, result) in results.into_iter().enumerate() {
            let user = result?.unwrap();
            assert_eq!(user.parameters().unwrap().id, (i + 1) as u32);
        }

        Ok(())
    }

    #[tokio::test]
    async fn chain_from_iter_with_calls() -> crate::Result<()> {
        use futures_util::stream::StreamExt;

        let responses = [r#"{"parameters":{"id":1}}"#, r#"{"parameters":{"id":2}}"#];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        let calls = vec![Call::new(GetUser { id: 1 }), Call::new(GetUser { id: 2 })];

        let replies = conn
            .chain_from_iter::<GetUser, _, _>(calls)?
            .send::<User, ApiError>()
            .await?;

        pin_mut!(replies);
        let results: Vec<_> = replies.collect().await;
        assert_eq!(results.len(), 2);

        Ok(())
    }

    #[tokio::test]
    async fn chain_from_empty_iter_fails() -> crate::Result<()> {
        let socket = MockSocket::with_responses(&[]);
        let mut conn = Connection::new(socket);

        let methods: Vec<GetUser> = vec![];

        let result = conn.chain_from_iter::<GetUser, _, _>(methods);

        assert!(matches!(result, Err(crate::Error::EmptyChain)));
        Ok(())
    }

    #[tokio::test]
    #[cfg(feature = "std")]
    async fn chain_from_iter_with_fds() -> crate::Result<()> {
        use crate::{
            connection::socket::{ReadHalf, WriteHalf},
            test_utils::mock_socket::MockWriteHalf,
        };
        use futures_util::stream::StreamExt;
        use std::{
            io::{Read, Write},
            os::{fd::AsFd, unix::net::UnixStream},
        };

        // Create FDs to send with calls.
        let (send1_r, mut send1_w) = UnixStream::pair().unwrap();
        let (send2_r, mut send2_w) = UnixStream::pair().unwrap();
        send1_w.write_all(b"send1").unwrap();
        send2_w.write_all(b"send2").unwrap();

        let responses = [r#"{"parameters":{"id":1}}"#, r#"{"parameters":{"id":2}}"#];
        let socket = MockSocket::new(&responses, vec![]);
        let (read_half, write_half) = socket.split();

        // Socket wrapper that provides access to the write half after use.
        #[derive(Debug)]
        struct TrackingSocket<R, W> {
            read: R,
            write: W,
        }

        impl<R: ReadHalf, W: WriteHalf> crate::connection::Socket for TrackingSocket<R, W> {
            type ReadHalf = R;
            type WriteHalf = W;

            fn split(self) -> (Self::ReadHalf, Self::WriteHalf) {
                (self.read, self.write)
            }

            fn join(read: Self::ReadHalf, write: Self::WriteHalf) -> crate::Result<Self> {
                Ok(Self { read, write })
            }
        }

        #[derive(Debug)]
        struct TrackingWriteHalf {
            mock: MockWriteHalf,
        }

        impl WriteHalf for TrackingWriteHalf {
            async fn write(
                &mut self,
                buf: &[u8],
                fds: &[impl AsFd],
                #[cfg(target_os = "linux")] credentials: Option<
                    &crate::connection::PassedCredentials,
                >,
            ) -> crate::Result<usize> {
                self.mock
                    .write(
                        buf,
                        fds,
                        #[cfg(target_os = "linux")]
                        credentials,
                    )
                    .await
            }
        }

        let tracking_write = TrackingWriteHalf { mock: write_half };
        let mut conn = Connection::new(TrackingSocket {
            read: read_half,
            write: tracking_write,
        });

        let calls_with_fds: Vec<(GetUser, Vec<Fd<'_>>)> = vec![
            (GetUser { id: 1 }, vec![send1_r.into()]),
            (GetUser { id: 2 }, vec![send2_r.into()]),
        ];

        let replies = conn
            .chain_from_iter_with_fds::<GetUser, _, _, _>(calls_with_fds)?
            .send::<User, ApiError>()
            .await?;

        // Collect replies to release borrow on conn.
        let reply_results: Vec<_> = {
            pin_mut!(replies);
            replies.collect().await
        };

        // Verify write-side FD association: WriteConnection sends each message with FDs separately.
        let fds_written = conn.write_mut().socket.mock.fds_written();
        assert_eq!(fds_written.len(), 2, "Should have written FDs twice");
        assert_eq!(fds_written[0].len(), 1, "First call should send 1 FD");
        assert_eq!(fds_written[1].len(), 1, "Second call should send 1 FD");

        // Verify the FDs contain the expected data.
        let mut buf = [0u8; 5];
        UnixStream::from(fds_written[0][0].try_clone().unwrap())
            .read_exact(&mut buf)
            .unwrap();
        assert_eq!(&buf, b"send1");
        UnixStream::from(fds_written[1][0].try_clone().unwrap())
            .read_exact(&mut buf)
            .unwrap();
        assert_eq!(&buf, b"send2");

        // Verify replies.
        assert_eq!(reply_results.len(), 2);
        let (reply1, _) = reply_results[0].as_ref().unwrap();
        assert_eq!(reply1.as_ref().unwrap().parameters().unwrap().id, 1);
        let (reply2, _) = reply_results[1].as_ref().unwrap();
        assert_eq!(reply2.as_ref().unwrap().parameters().unwrap().id, 2);

        Ok(())
    }

    #[tokio::test]
    async fn ignore_replies() -> crate::Result<()> {
        let responses = [r#"{"parameters":{"id":1}}"#, r#"{"parameters":{"id":2}}"#];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        let call1 = Call::new(GetUser { id: 1 });
        let call2 = Call::new(GetUser { id: 2 });

        #[cfg(feature = "std")]
        conn.chain_call::<GetUser>(&call1, vec![])?
            .append(&call2, vec![])?
            .send_ignore_replies()
            .await?;
        #[cfg(not(feature = "std"))]
        conn.chain_call::<GetUser>(&call1)?
            .append(&call2)?
            .send_ignore_replies()
            .await?;

        Ok(())
    }

    #[cfg(feature = "proxy")]
    #[tokio::test]
    async fn more_method_of_a_proxy() -> crate::Result<()> {
        let responses = [
            r#"{"parameters":{"id":1},"continues":true}"#,
            r#"{"parameters":{"id":2}}"#,
        ];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        use futures_util::stream::StreamExt;
        let users = conn.users().await?;
        // The stream implements `Debug`, though the trait doesn't declare it.
        let _: &dyn core::fmt::Debug = &users;
        pin_mut!(users);
        assert_eq!(users.next().await.unwrap()?.unwrap().id, 1);
        assert_eq!(users.next().await.unwrap()?.unwrap().id, 2);
        assert!(users.next().await.is_none());

        Ok(())
    }

    // Without `std`, the macro generates other code for a `more` method, which this builds too.
    #[cfg(feature = "proxy")]
    #[crate::proxy(interface = "org.example.Users", crate = "crate")]
    trait UsersProxy {
        #[zlink(more)]
        async fn users(
            &mut self,
        ) -> crate::Result<
            impl futures_util::stream::Stream<
                Item = crate::Result<core::result::Result<User, ApiError>>,
            >,
        >;
    }

    #[cfg(feature = "proxy")]
    #[tokio::test]
    async fn methods_of_a_proxy_that_cannot_fail() -> crate::Result<()> {
        let responses = [
            r#"{"parameters":{"id":1}}"#,
            r#"{"parameters":{"id":2},"continues":true}"#,
            r#"{"error":"org.example.Users.Gone"}"#,
        ];
        let socket = MockSocket::with_responses(&responses);
        let mut conn = Connection::new(socket);

        assert_eq!(conn.user().await?.id, 1);

        use futures_util::stream::StreamExt;
        let users = conn.all_users().await?;
        pin_mut!(users);
        assert_eq!(users.next().await.unwrap()?.id, 2);
        let error = users.next().await.unwrap().unwrap_err();
        let crate::Error::UnknownErrorReply(name) = error else {
            panic!("unexpected error: {error:?}");
        };
        assert_eq!(name, "org.example.Users.Gone");
        assert!(users.next().await.is_none());

        Ok(())
    }

    // Without `std`, the macro generates other code for methods that cannot fail too.
    #[cfg(feature = "proxy")]
    #[crate::proxy(interface = "org.example.Users", crate = "crate")]
    trait InfallibleUsersProxy {
        async fn user(&mut self) -> crate::Result<User>;

        #[zlink(more)]
        async fn all_users(
            &mut self,
        ) -> crate::Result<impl futures_util::stream::Stream<Item = crate::Result<User>>>;
    }

    /// A socket whose reads wait for data as those on a readiness future do, as
    /// [`ForgetfulReadHalf`] says.
    #[derive(Debug)]
    struct ForgetfulSocket(Rc<RefCell<Wire>>);

    impl Socket for ForgetfulSocket {
        type ReadHalf = ForgetfulReadHalf;
        type WriteHalf = MockWriteHalf;

        fn split(self) -> (Self::ReadHalf, Self::WriteHalf) {
            (ForgetfulReadHalf(self.0), MockWriteHalf::new())
        }

        fn join(read: Self::ReadHalf, _write: Self::WriteHalf) -> crate::Result<Self> {
            Ok(Self(read.0))
        }
    }

    /// A read half whose reads wait for data as those on a readiness future do: a read dropped
    /// while pending gives up its wait, so the task that polled it isn't woken when the data
    /// comes in.
    #[derive(Debug)]
    struct ForgetfulReadHalf(Rc<RefCell<Wire>>);

    impl ReadHalf for ForgetfulReadHalf {
        fn read(&mut self, buf: &mut [u8]) -> impl Future<Output = crate::Result<ReadResult>> {
            ForgetfulRead {
                wire: self.0.clone(),
                buf,
            }
        }
    }

    /// A read of a [`ForgetfulReadHalf`].
    struct ForgetfulRead<'b> {
        wire: Rc<RefCell<Wire>>,
        buf: &'b mut [u8],
    }

    impl Future for ForgetfulRead<'_> {
        type Output = crate::Result<ReadResult>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            let this = &mut *self;
            let mut wire = this.wire.borrow_mut();
            if wire.data.is_empty() {
                wire.waiting = Some(cx.waker().clone());

                return Poll::Pending;
            }
            let len = wire.data.len().min(this.buf.len());
            this.buf[..len].copy_from_slice(&wire.data[..len]);
            wire.data.drain(..len);

            Poll::Ready(Ok(ReadResult::new(len)))
        }
    }

    impl Drop for ForgetfulRead<'_> {
        fn drop(&mut self) {
            self.wire.borrow_mut().waiting = None;
        }
    }

    /// The data that a [`ForgetfulReadHalf`] reads, and the waker of the read that waits for it.
    #[derive(Debug, Default)]
    struct Wire {
        data: Vec<u8>,
        waiting: Option<Waker>,
    }

    /// A task that only records whether it's woken.
    #[derive(Debug, Default)]
    struct Task {
        woken: AtomicBool,
    }

    impl Wake for Task {
        fn wake(self: Arc<Self>) {
            self.woken.store(true, Ordering::Relaxed);
        }
    }
}
