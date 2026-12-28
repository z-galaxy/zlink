//! Contains connection related API.

#[cfg(feature = "server")]
use core::future::poll_fn;
#[cfg(feature = "std")]
use core::ops::RangeInclusive;
use core::{ffi::CStr, fmt::Debug, str::from_utf8};

#[cfg(feature = "server")]
use crate::call::Incoming;
#[cfg(all(feature = "std", target_os = "linux"))]
use crate::connection::PassedCredentials;
use crate::{Result, varlink_service, yield_now::yield_now};

use super::{
    BUFFER_SIZE, Call, MAX_BUFFER_SIZE, RecvResult,
    reply::{self, Received, Reply},
    rewind::Rewind,
    socket::ReadHalf,
    write_connection::QueuedCalls,
};
#[cfg(feature = "server")]
use super::{MAX_CALL_SIZE, SMALL_BUFFER_SIZE, Usage};
#[cfg(feature = "std")]
use alloc::collections::VecDeque;
use alloc::{collections::BTreeMap, string::String, vec::Vec};
use serde::{
    Deserialize,
    de::{IgnoredAny, value::MapDeserializer},
};
use serde_json::value::RawValue;

#[cfg(all(feature = "std", feature = "server"))]
use std::io;
#[cfg(feature = "std")]
use std::os::fd::OwnedFd;

/// A connection that can only be used for reading.
///
/// A connection receives nothing after a message that breaks the Varlink protocol, such as one
/// that isn't valid UTF-8, or a call or a reply that isn't well-formed (see
/// [`ReadConnection::receive_call`] and [`ReadConnection::receive_reply`]): each receive after it
/// fails with [`Error::ProtocolViolation`], and the connection has to be dropped.
///
/// A connection receives no file descriptors unless it's set to (see
/// `ReadConnection::set_receive_fds`), or the call whose reply it receives expects them (see
/// `Call::return_fds`), `std` only. The peer has to send those of a message along with its first
/// byte: file descriptors that come in the middle of a message break the protocol too. On Linux,
/// these go unnoticed if the connection reads the start of a message along with them, that one or
/// the next, as a single read can return the data of several writes.
///
/// # Cancel safety
///
/// All async methods of this type are cancel safe unless explicitly stated otherwise in its
/// documentation.
///
/// [`Error::ProtocolViolation`]: crate::Error::ProtocolViolation
#[derive(Debug)]
pub struct ReadConnection<Read: ReadHalf> {
    socket: Read,
    // The data read from the socket but not received yet is `buffer[msg_pos..read_pos]`:
    // `buffer[msg_pos..msgs_end]` holds complete messages, each terminated by a NUL byte, and
    // `buffer[msgs_end..read_pos]` the start of a message that wasn't completely read yet.
    read_pos: usize,
    msg_pos: usize,
    msgs_end: usize,
    pub(super) buffer: Vec<u8>,
    id: usize,
    // File descriptors received along with data in `buffer` that haven't been returned yet.
    #[cfg(feature = "std")]
    pending_fds: VecDeque<PendingFds>,
    #[cfg(all(feature = "std", target_os = "linux"))]
    received_credentials: Option<std::sync::Arc<PassedCredentials>>,
    // Whether the messages received come with the file descriptors that the peer sent with them.
    #[cfg(feature = "std")]
    receive_fds: bool,
    // Counts what the connection takes up. Only the connections of a server have one.
    #[cfg(feature = "server")]
    usage: Option<Usage>,
    // Whether the connection received a message that broke the protocol, or one with more file
    // descriptors than the server has room for. It receives nothing after such a message.
    broken: bool,
    // The number of calls whose last reply was received. The replies come in the order of the
    // calls, so this is also the index of the next one's call among the `WriteConnection::calls`.
    pub(super) num_answered_calls: u64,
}

impl<Read: ReadHalf> ReadConnection<Read> {
    /// Create a new connection.
    pub(super) fn new(socket: Read, id: usize) -> Self {
        Self {
            socket,
            read_pos: 0,
            msg_pos: 0,
            msgs_end: 0,
            id,
            buffer: alloc::vec![0; BUFFER_SIZE],
            #[cfg(feature = "std")]
            pending_fds: VecDeque::new(),
            #[cfg(all(feature = "std", target_os = "linux"))]
            received_credentials: None,
            #[cfg(feature = "std")]
            receive_fds: false,
            #[cfg(feature = "server")]
            usage: None,
            broken: false,
            num_answered_calls: 0,
        }
    }

    /// The unique identifier of the connection.
    #[inline]
    pub fn id(&self) -> usize {
        self.id
    }

    /// Set whether the messages received come with the file descriptors that the peer sent with
    /// them, which they don't by default.
    ///
    /// The Varlink specification has services receive file descriptors only if they implement an
    /// interface that makes use of them, and clients only for the methods that return them. A
    /// connection that doesn't receive them reads from the socket without room for them, so that
    /// they're closed before they reach the process, as far as the socket can tell (see
    /// [`ReadHalf::read_without_fds`]), and closes any that come all the same. A server sets its
    /// connections to receive them if its service does (see `Service::RECEIVES_FDS`), and a
    /// client receives those of the replies to a call that returns them (see
    /// [`Call::return_fds`]), whatever this is set to. Set this for a connection whose receives
    /// can't tell which call a reply is to, such as [`ReadConnection::receive_reply`], or that
    /// receives method calls that take file descriptors without a server.
    ///
    /// This doesn't change whether the peer can send file descriptors over the socket (see
    /// [`ReadHalf::set_pass_fds`]).
    ///
    /// [`ReadHalf::set_pass_fds`]: super::socket::ReadHalf::set_pass_fds
    #[cfg(feature = "std")]
    pub fn set_receive_fds(&mut self, receive: bool) {
        self.receive_fds = receive;
    }

    /// Whether the messages received come with the file descriptors that the peer sent with them
    /// (see [`ReadConnection::set_receive_fds`]).
    #[cfg(feature = "std")]
    pub fn receives_fds(&self) -> bool {
        self.receive_fds
    }

    /// Receives a method call reply.
    ///
    /// The generic parameters needs some explanation:
    ///
    /// * `ReplyParams` is the type of the successful reply. This should be a type that can
    ///   deserialize itself from the `parameters` field of the reply.
    /// * `ReplyError` is the type of the error reply. This should be a type that can deserialize
    ///   itself from the whole reply object itself and must fail when there is no `error` field in
    ///   the object. This can be easily achieved using the `zlink::ReplyError` derive:
    ///
    /// ```rust
    /// use zlink_core::ReplyError;
    ///
    /// #[derive(Debug, ReplyError)]
    /// #[zlink(interface = "org.example.ftl")]
    /// # #[zlink(crate = "zlink_core")]
    /// enum MyError {
    ///     Alpha { param1: u32, param2: String },
    ///     Bravo,
    ///     Charlie { param1: String },
    /// }
    /// ```
    ///
    /// Errors of the `org.varlink.service` interface are returned as [`Error::VarlinkService`], and
    /// other errors that `ReplyError` can't be deserialized from, e.g. ones that the client doesn't
    /// know, as [`Error::UnknownErrorReply`].
    ///
    /// A reply that isn't well-formed breaks the Varlink protocol, and the connection receives
    /// nothing after it (see [`ReadConnection`]), e.g. one that isn't valid JSON, or that has a
    /// member that the specification doesn't define. Vendor extensions, the members whose names
    /// have a `.`, are ignored.
    ///
    /// The reply is the next one to come, whichever call it's to: unlike
    /// [`Connection::call_method`] and [`Chain::send`], this method can't tell. Nor can it tell
    /// whether the reply may continue, as only those to a call that set `more` may (see
    /// [`Call::more`]).
    ///
    /// Returns the reply and the file descriptors that came with it (std only), if the connection
    /// receives them (see `ReadConnection::set_receive_fds`).
    ///
    /// [`Error::VarlinkService`]: crate::Error::VarlinkService
    /// [`Error::UnknownErrorReply`]: crate::Error::UnknownErrorReply
    /// [`Connection::call_method`]: super::Connection::call_method
    /// [`Chain::send`]: super::Chain::send
    pub async fn receive_reply<'r, ReplyParams, ReplyError>(
        &'r mut self,
    ) -> Result<RecvResult<reply::Result<ReplyParams, ReplyError>>>
    where
        ReplyParams: Deserialize<'r> + Debug,
        ReplyError: Deserialize<'r> + Debug,
    {
        self.receive_reply_to(
            true,
            #[cfg(feature = "std")]
            ExpectedFds::NONE,
        )
        .await
    }

    /// Receives the reply to a call, which set `more` or not, and which expects `fds`.
    ///
    /// A reply that continues breaks the protocol where the call didn't set `more`, as the replies
    /// after it would be taken for those to the next calls.
    pub(super) async fn receive_reply_to<'r, ReplyParams, ReplyError>(
        &'r mut self,
        more: bool,
        #[cfg(feature = "std")] fds: ExpectedFds,
    ) -> Result<RecvResult<reply::Result<ReplyParams, ReplyError>>>
    where
        ReplyParams: Deserialize<'r> + Debug,
        ReplyError: Deserialize<'r> + Debug,
    {
        // A successful reply is deserialized right away, along with the `error` field that only
        // error replies have. Error replies, and replies that fail to deserialize, are then
        // deserialized again as the kind they are, so serde can tell what doesn't match in them.
        self.read_message(
            #[cfg(feature = "std")]
            fds,
            |reply: serde_json::Result<Received<'_, ReplyParams>>, json, is_last_reply| {
                let error = match reply {
                    Ok(reply) => match reply.error {
                        Some(error) => error,
                        None => {
                            *is_last_reply = ends_call(reply.continues, more)?;
                            let reply = Reply::new(reply.parameters).set_continues(reply.continues);

                            return Ok(Ok(reply));
                        }
                    },
                    Err(e) => match serde_json::from_str::<Received<'_, IgnoredAny>>(json) {
                        Ok(Received {
                            error: Some(error), ..
                        }) => error,
                        // The parameters aren't of the type they're received as.
                        Ok(Received { continues, .. }) => {
                            *is_last_reply = ends_call(continues, more)?;

                            return Err(Fault::Message(e.into()));
                        }
                        // A malformed reply, so `e` tells what's wrong with it.
                        Err(_) => return Err(Fault::Protocol(e.into())),
                    },
                };
                *is_last_reply = true;

                // Varlink service interface error need to be returned as the top-level error.
                if error.starts_with(varlink_service::INTERFACE_NAME.as_str())
                    && let Ok(e) = serde_json::from_str::<varlink_service::Error<'_>>(json)
                {
                    return Err(crate::Error::VarlinkService(e.into()).into());
                }

                match serde_json::from_str(json).or_else(|_| deserialize_error_first(json)) {
                    Ok(e) => Ok(Err(e)),
                    // So do the errors that the client doesn't know.
                    Err(_) => Err(crate::Error::UnknownErrorReply(error.into()).into()),
                }
            },
        )
        .await
    }

    /// Receive a method call over the socket.
    ///
    /// The generic `Method` is the type of the method name and its input parameters. This should be
    /// a type that can deserialize itself from a complete method call message, i-e an object
    /// containing `method` and `parameter` fields. This can be easily achieved using the
    /// `serde::Deserialize` derive (See the code snippet in [`super::WriteConnection::send_call`]
    /// documentation for an example).
    ///
    /// A call that isn't well-formed breaks the Varlink protocol, whatever `Method` is, and the
    /// connection receives nothing after it (see [`ReadConnection`]), e.g. one that isn't valid
    /// JSON, that has no `method` or one that isn't a string, that has a member that the
    /// specification doesn't define, or that sets more than one of `oneway`, `more` and `upgrade`.
    /// `Method` gets the vendor extensions, the members whose names have a `.`, along with `method`
    /// and `parameters`, and should ignore those that it doesn't know, as the specification
    /// recommends. A call that doesn't fit `Method`, e.g. one of a method that it doesn't have,
    /// breaks no protocol, so the calls after it are still received.
    ///
    /// Returns the call and the file descriptors that came with it (std only), if the connection
    /// receives them (see `ReadConnection::set_receive_fds`).
    pub async fn receive_call<'m, Method>(&'m mut self) -> Result<RecvResult<Call<Method>>>
    where
        Method: Deserialize<'m> + Debug,
    {
        self.read_message(
            #[cfg(feature = "std")]
            ExpectedFds::NONE,
            |call, json, _| match call {
                Ok(call) => Ok(call),
                // A malformed call, as it isn't even one of any method and parameters, so `e` tells
                // what's wrong with it.
                Err(e) if serde_json::from_str::<Call<IgnoredAny>>(json).is_err() => {
                    Err(Fault::Protocol(e.into()))
                }
                Err(e) => Err(Fault::Message(e.into())),
            },
        )
        .await
    }

    /// Receives a method call, as a server does, which answers a well-formed call whose parameters
    /// don't fit its method with an error, rather than drop the connection (see [`Incoming`]).
    #[cfg(feature = "server")]
    pub(crate) async fn receive_incoming<'m, Method>(
        &'m mut self,
    ) -> Result<RecvResult<Incoming<Method>>>
    where
        Method: Deserialize<'m> + Debug,
    {
        self.read_message(
            #[cfg(feature = "std")]
            ExpectedFds::NONE,
            |call, json, _| Ok(Incoming::new(call, json)?),
        )
        .await
    }

    /// Make sure a complete message is buffered, reading from the socket until one is.
    ///
    /// Dropping the future loses nothing that was read, which stays buffered for the next receive.
    #[cfg(feature = "server")]
    pub(crate) async fn fill(&mut self) -> Result<()> {
        self.fill_for(
            #[cfg(feature = "std")]
            ExpectedFds::NONE,
        )
        .await
    }

    /// Wait for the next method call, and then until there's room for the file descriptors of the
    /// reply (see [`Usage::poll_room_for_reply`]).
    ///
    /// Dropping the future loses nothing that was read.
    #[cfg(feature = "server")]
    pub(crate) async fn wait_for_call(&mut self) -> Result<()> {
        self.fill().await?;
        if let Some(usage) = &self.usage {
            poll_fn(|cx| usage.poll_room_for_reply(cx)).await;
        }

        Ok(())
    }

    /// Count the file descriptors that the connection takes up now, if a server serves it.
    ///
    /// These are its own, and those of the calls that the service has yet to get. The server calls
    /// this once the service is done with a call. The file descriptors of that call stop counting
    /// then.
    #[cfg(feature = "server")]
    pub(crate) fn count_fds(&mut self) {
        #[cfg(feature = "std")]
        if let Some(usage) = &mut self.usage {
            let pending = self.pending_fds.iter().map(|pending| pending.fds.len());
            usage
                .fds
                .set(Usage::FDS_PER_CONNECTION + pending.sum::<usize>());
        }
    }

    /// Free the memory that the last call took up, but for a small buffer.
    ///
    /// The server calls this once nothing borrows that call any more.
    #[cfg(feature = "server")]
    pub(crate) fn shrink_buffer(&mut self) {
        let unreceived = self.read_pos - self.msg_pos;
        let size = unreceived.next_power_of_two().max(SMALL_BUFFER_SIZE);
        // This moves what wasn't received yet. Many calls can follow a large one, so don't do that
        // for each of them, but only if it makes the buffer half as large at least.
        if size > self.buffer.len() / 2 {
            return;
        }
        self.move_unreceived_to_start();
        self.buffer.truncate(size);
        self.buffer.shrink_to_fit();
        if let Some(usage) = &mut self.usage {
            usage.set_buffer(size);
        }
    }

    /// Count what the connection takes up with `usage` from now on.
    ///
    /// What it takes up already counts too, even if that goes over the limits. The connection
    /// receives nothing after a message whose file descriptors go over the limit.
    #[cfg(feature = "server")]
    pub(super) fn set_usage(&mut self, mut usage: Usage) {
        usage.set_buffer(self.buffer.len());
        self.usage = Some(usage);
        self.count_fds();
    }

    /// Further counters for the connection, if it has limits. They start at zero.
    #[cfg(feature = "server")]
    pub(super) fn another_usage(&self) -> Option<Usage> {
        self.usage.as_ref().map(Usage::another)
    }

    /// Take the counters of the connection. The connection has no limits then.
    #[cfg(feature = "server")]
    pub(super) fn take_usage(&mut self) -> Option<Usage> {
        self.usage.take()
    }

    /// Receives the replies to `calls` that weren't received yet, and discards them, along with
    /// their file descriptors.
    ///
    /// `fds` is what the reply to receive after them expects, as the same read can return both.
    pub(super) async fn discard_replies(
        &mut self,
        calls: QueuedCalls,
        #[cfg(feature = "std")] fds: ExpectedFds,
    ) -> Result<()> {
        while let Some(more) = calls.more(self.num_answered_calls) {
            debug!(
                "connection {}: discarding the next reply, which is to an earlier call",
                self.id
            );
            self.read_message(
                #[cfg(feature = "std")]
                fds,
                |reply: serde_json::Result<Received<'_, IgnoredAny>>, _, is_last_reply| {
                    let reply = reply.map_err(|e| Fault::Protocol(e.into()))?;
                    *is_last_reply = reply.error.is_some() || ends_call(reply.continues, more)?;

                    Ok(())
                },
            )
            .await?;
        }

        Ok(())
    }

    /// Makes sure a complete message is buffered, as `fill` does, for a receive that expects `fds`.
    pub(super) async fn fill_for(
        &mut self,
        #[cfg(feature = "std")] fds: ExpectedFds,
    ) -> Result<()> {
        if self.msg_pos == self.msgs_end {
            self.read_from_socket(
                #[cfg(feature = "std")]
                fds,
            )
            .await?;
        }

        Ok(())
    }

    // Receives the next message, reading from the socket first if no complete one is buffered.
    //
    // `f` is passed the result of deserializing the message as `M`, along with the message to
    // deserialize it again as needed, e.g. as another type when it isn't an `M`, and a flag to set
    // if it's the last reply to a call, for `num_answered_calls`. The connection receives nothing
    // after a message that isn't valid UTF-8, or that `f` finds to break the protocol. The message
    // comes with its file descriptors if the connection receives them or `expected` has it expect
    // them, and without them otherwise, which are closed then.
    async fn read_message<'m, M, T>(
        &'m mut self,
        #[cfg(feature = "std")] expected: ExpectedFds,
        f: impl FnOnce(serde_json::Result<M>, &'m str, &mut bool) -> core::result::Result<T, Fault>,
    ) -> Result<RecvResult<T>>
    where
        M: Deserialize<'m> + Debug,
    {
        self.fail_if_broken()?;
        self.fill_for(
            #[cfg(feature = "std")]
            expected,
        )
        .await?;

        let start = self.msg_pos;
        let null_index = self.null_index_from(start);
        // The connection can have read a larger message before the server got the connection, such
        // as in an earlier instance of the service.
        self.check_message_size(null_index + 1 - start)?;
        #[cfg(feature = "std")]
        let mut fds = take_fds(&mut self.pending_fds, start..=null_index);
        #[cfg(feature = "std")]
        if !fds.is_empty() && !self.receive_fds && !expected.message {
            // A read made room for them, for another message.
            debug!(
                "connection {}: closing the {} file descriptors of a message that expects none",
                self.id,
                fds.len()
            );
            fds.clear();
        }
        self.msg_pos = null_index + 1;
        if self.msg_pos == self.read_pos {
            // Everything read was received, so the buffer can be reused from its start.
            self.read_pos = 0;
            self.msg_pos = 0;
            self.msgs_end = 0;
            // Nothing is left for the remaining file descriptors, if any, to belong to.
            #[cfg(feature = "std")]
            self.pending_fds.clear();
        }

        // The whole message has to be valid UTF-8, and not only the values that `M` reads, which
        // are the only ones that the deserializer would check.
        let json = match from_utf8(&self.buffer[start..null_index]) {
            Ok(json) => json,
            Err(e) => {
                self.broken = true;

                return Err(crate::Error::InvalidUtf8(e));
            }
        };
        trace!("connection {}: received a message: {}", self.id, json);

        let mut is_last_reply = false;
        let msg = f(serde_json::from_str(json), json, &mut is_last_reply);
        if is_last_reply {
            self.num_answered_calls += 1;
        }
        let msg = match msg {
            Ok(msg) => msg,
            Err(Fault::Message(e)) => return Err(e),
            Err(Fault::Protocol(e)) => {
                self.broken = true;

                return Err(e);
            }
        };

        #[cfg(feature = "std")]
        {
            Ok((msg, fds))
        }
        #[cfg(not(feature = "std"))]
        Ok(msg)
    }

    // Fails once a message that broke the protocol was received.
    pub(super) fn fail_if_broken(&self) -> Result<()> {
        if self.broken {
            return Err(crate::Error::ProtocolViolation);
        }

        Ok(())
    }

    // The index of the NUL byte terminating the message that `pos` is in.
    fn null_index_from(&self, pos: usize) -> usize {
        // The complete messages end with a NUL byte.
        CStr::from_bytes_until_nul(&self.buffer[pos..self.msgs_end])
            .map_or(self.msgs_end - 1, |msg| pos + msg.count_bytes())
    }

    // Reads from the socket until at least one complete message is buffered, with room for file
    // descriptors if the connection receives them or `expected` has the receive expect them.
    async fn read_from_socket(
        &mut self,
        #[cfg(feature = "std")] expected: ExpectedFds,
    ) -> Result<()> {
        // This makes room for the rest of the next message.
        self.move_unreceived_to_start();

        loop {
            // What we've read so far belongs to a single message. It has at least one more byte.
            self.check_message_size(self.read_pos + 1)?;
            if self.read_pos == self.buffer.len() {
                self.grow_buffer()?;
            }

            let read_start = self.read_pos;
            let buf = &mut self.buffer[read_start..];
            #[cfg(feature = "std")]
            let result = if self.receive_fds || expected.message || expected.later {
                self.socket.read(buf).await?
            } else {
                self.socket.read_without_fds(buf).await?
            };
            #[cfg(not(feature = "std"))]
            let result = self.socket.read(buf).await?;
            #[cfg(all(feature = "std", target_os = "linux"))]
            let mut result = result;

            if result.bytes_read() == 0 {
                return Err(crate::Error::UnexpectedEof);
            }
            self.read_pos += result.bytes_read();
            #[cfg(all(feature = "std", target_os = "linux"))]
            if let Some(creds) = result.take_credentials() {
                self.received_credentials = Some(std::sync::Arc::new(creds));
            }
            #[cfg(feature = "std")]
            if !result.fds().is_empty() {
                // Peers send the file descriptors of a message along with its first byte, in a
                // write that carries no other message, but the reads don't necessarily match the
                // writes. On Linux, the read that receives the file descriptors can also return
                // the data of earlier writes but it ends with the data of the write that carried
                // them. BSD-derived kernels instead begin the read with that write and can append
                // the data of later writes to it. Hence, the last byte read came with the file
                // descriptors on Linux, and the first one elsewhere.
                #[cfg(any(target_os = "linux", target_os = "android"))]
                let pos = self.read_pos - 1;
                #[cfg(not(any(target_os = "linux", target_os = "android")))]
                let pos = read_start;

                // They have to come with the first byte of a message. What was read before this
                // read is the start of one, so unless that one ends before `pos`, they came in the
                // middle of it. On Linux, that goes unnoticed if this read has the start of a
                // message too, that one or the next, as they may have come with that.
                if read_start > 0 && !self.buffer[read_start..pos].contains(&b'\0') {
                    debug!(
                        "connection {}: received file descriptors in the middle of a message",
                        self.id
                    );
                    self.broken = true;

                    return Err(crate::Error::ProtocolViolation);
                }
                #[cfg(feature = "server")]
                if let Some(usage) = &mut self.usage
                    && !usage.fds.add(result.fds().len())
                {
                    debug!(
                        "connection {}: there's no room for the {} file descriptors that it received",
                        self.id,
                        result.fds().len()
                    );
                    self.broken = true;

                    return Err(io::Error::from_raw_os_error(libc::EMFILE).into());
                }
                self.pending_fds.push_back(PendingFds {
                    pos,
                    fds: result.into_fds(),
                });
            }

            // The last NUL byte read terminates the last message read completely, if any.
            if let Some(i) = last_null_index(&self.buffer[read_start..self.read_pos]) {
                self.msgs_end = read_start + i + 1;

                return Ok(());
            }

            // A peer that writes its message in small pieces can always have the next one ready.
            // Let others run between these reads. Only a few reads fill the buffer, because it
            // grows after each of them.
            if self.read_pos < self.buffer.len() {
                yield_now().await;
            }
        }
    }

    // Makes the buffer larger. This fails if the clients of the server take up all the memory that
    // they can.
    fn grow_buffer(&mut self) -> Result<()> {
        // Doubled, so that a large message takes few reads.
        let size = (self.buffer.len() * 2).min(self.max_message_size());
        #[cfg(feature = "server")]
        if let Some(usage) = &mut self.usage
            && !usage.add_buffer(size)
        {
            debug!(
                "connection {}: there's no room for a message of more than {} bytes",
                self.id,
                self.buffer.len()
            );

            return Err(crate::Error::BufferOverflow);
        }
        self.buffer.resize(size, 0);

        Ok(())
    }

    // Fails if a message of `size` bytes is larger than those that the connection receives.
    fn check_message_size(&self, size: usize) -> Result<()> {
        let max_size = self.max_message_size();
        if size > max_size {
            debug!(
                "connection {}: received a message of more than {} bytes",
                self.id, max_size
            );

            return Err(crate::Error::BufferOverflow);
        }

        Ok(())
    }

    // The size of the largest message that the connection receives.
    fn max_message_size(&self) -> usize {
        // Only the connections of a server count what they take up.
        #[cfg(feature = "server")]
        if self.usage.is_some() {
            return MAX_CALL_SIZE;
        }

        MAX_BUFFER_SIZE
    }

    // Moves the data that wasn't received yet to the start of the buffer.
    fn move_unreceived_to_start(&mut self) {
        if self.msg_pos == 0 {
            return;
        }
        self.buffer.copy_within(self.msg_pos..self.read_pos, 0);
        #[cfg(feature = "std")]
        self.move_pending_fds_to_start();
        self.read_pos -= self.msg_pos;
        self.msgs_end -= self.msg_pos;
        self.msg_pos = 0;
    }

    // Moves the pending file descriptors along with the data they came with, as the data that was
    // received is dropped from the start of the buffer.
    #[cfg(feature = "std")]
    fn move_pending_fds_to_start(&mut self) {
        let msg_pos = self.msg_pos;
        self.pending_fds.retain_mut(|pending| {
            let Some(pos) = pending.pos.checked_sub(msg_pos) else {
                // Left over from a message that was received already.
                return false;
            };
            pending.pos = pos;

            true
        });
    }

    /// The underlying read half of the socket.
    pub fn read_half(&self) -> &Read {
        &self.socket
    }

    /// Consume the connection into the underlying read half of the socket.
    ///
    /// The connection reads from the socket in chunks, so it may have read data that the peer
    /// sent after the last message received through it. The returned read half returns that data
    /// first, exactly as it was read, along with the file descriptors that came with it (`std`
    /// only). It's where the data of another protocol starts when switching the socket over to
    /// one, e.g. after a method call that asked for an upgrade (see [`Call::upgrade`]).
    pub fn into_read_half(mut self) -> Rewind<Read> {
        // Reuse the buffer for the data that wasn't received.
        self.move_unreceived_to_start();
        self.buffer.truncate(self.read_pos);

        Rewind::new(
            self.socket,
            self.buffer,
            #[cfg(feature = "std")]
            self.pending_fds,
        )
    }

    /// The credentials passed through over the socket with the latest message (if any).
    #[cfg(all(feature = "std", target_os = "linux"))]
    pub fn received_credentials(&self) -> Option<&std::sync::Arc<PassedCredentials>>
    where
        Read: super::socket::UnixSocket,
    {
        self.received_credentials.as_ref()
    }
}

impl<Read: ReadHalf> ReadConnection<Read> {
    /// A connection that receives `data` first, along with `fds`, the file descriptors that came
    /// with it, and `credentials`, those that came with the latest read, and then reads from
    /// `socket`.
    ///
    /// `data` is what another connection read from the socket but didn't receive, as
    /// [`ReadConnection::into_unreceived`] gives it, and `credentials` are those that
    /// [`ReadConnection::take_received_credentials`] took from it.
    #[cfg(all(feature = "handover", target_os = "linux"))]
    pub(super) fn with_unreceived(
        socket: Read,
        id: usize,
        data: Vec<u8>,
        fds: VecDeque<PendingFds>,
        credentials: Option<std::sync::Arc<PassedCredentials>>,
    ) -> Self {
        let read_pos = data.len();
        // The complete messages end with the last NUL byte.
        let msgs_end = last_null_index(&data).map_or(0, |i| i + 1);
        // The buffer would have this size if this connection had read the data itself. A server
        // relies on that when it counts the memory of the buffer, and when it frees it.
        let size = read_pos
            .next_power_of_two()
            .clamp(BUFFER_SIZE, MAX_BUFFER_SIZE);
        let mut buffer = vec![0; size.max(read_pos)];
        buffer[..read_pos].copy_from_slice(&data);
        let mut conn = Self::new(socket, id);
        conn.buffer = buffer;
        conn.read_pos = read_pos;
        conn.msgs_end = msgs_end;
        conn.pending_fds = fds;
        conn.received_credentials = credentials;

        conn
    }

    /// Take the credentials that came with the latest read, which
    /// [`ReadConnection::received_credentials`] gives for each message received until the next
    /// read, those of what was read but not received included.
    #[cfg(all(feature = "handover", target_os = "linux"))]
    pub(super) fn take_received_credentials(
        &mut self,
    ) -> Option<std::sync::Arc<PassedCredentials>> {
        self.received_credentials.take()
    }

    /// Consume the connection into the read half of the socket, what was read from it but not
    /// received, and the file descriptors that came with that, positioned in it.
    #[cfg(all(feature = "handover", target_os = "linux"))]
    pub(super) fn into_unreceived(mut self) -> (Read, Vec<u8>, VecDeque<PendingFds>) {
        self.move_unreceived_to_start();
        self.buffer.truncate(self.read_pos);

        (self.socket, self.buffer, self.pending_fds)
    }
}

/// Why a message wasn't received.
enum Fault {
    /// The message is wrong, but the connection receives the messages after it, e.g. a reply whose
    /// parameters aren't of the type it's received as.
    Message(crate::Error),
    /// The message breaks the protocol, and the connection receives nothing after it.
    Protocol(crate::Error),
}

impl From<crate::Error> for Fault {
    fn from(e: crate::Error) -> Self {
        Fault::Message(e)
    }
}

impl From<serde_json::Error> for Fault {
    fn from(e: serde_json::Error) -> Self {
        Fault::Message(e.into())
    }
}

/// Whether a reply that `continues` or not is the last one to its call, which set `more` or not.
///
/// One that continues breaks the protocol where the call didn't set `more`. An error reply isn't
/// checked, as it ends its call whether it says that it continues or not.
fn ends_call(continues: Option<bool>, more: bool) -> core::result::Result<bool, Fault> {
    match continues {
        Some(true) if !more => Err(Fault::Protocol(crate::Error::ProtocolViolation)),
        _ => Ok(continues != Some(true)),
    }
}

/// Deserializes an error reply as `T`, which gets the `error` before the `parameters`, whichever
/// comes first in `json`.
///
/// Only the error tells the type of its parameters, so an enum that derives `Deserialize` buffers
/// the ones that come first. That makes it fail for some types that can be deserialized from JSON,
/// such as `u128` and maps whose keys are numbers.
fn deserialize_error_first<'de, T>(json: &'de str) -> serde_json::Result<T>
where
    T: Deserialize<'de>,
{
    // The map gives its members in the order of the alphabet.
    let members: BTreeMap<String, &RawValue> = serde_json::from_str(json)?;

    T::deserialize(MapDeserializer::new(members.into_iter()))
}

/// The index of the last NUL byte of `data`, if there is one.
fn last_null_index(data: &[u8]) -> Option<usize> {
    // Most reads end with one. Most of those of a large message have none, which `contains` finds
    // out several times faster than `rposition`.
    if !data.ends_with(b"\0") && !data.contains(&b'\0') {
        return None;
    }

    data.iter().rposition(|b| *b == b'\0')
}

/// The file descriptors that a receive expects, beyond those of a connection that receives them
/// all (see [`ReadConnection::set_receive_fds`]).
#[cfg(feature = "std")]
#[derive(Debug, Clone, Copy)]
pub(super) struct ExpectedFds {
    /// The message received can come with file descriptors, which it then comes with.
    pub(super) message: bool,
    /// What the peer sends after the message can come with file descriptors, which the connection
    /// then keeps for it, such as the data of the protocol that a call's reply upgrades the
    /// connection to, or the replies to the next calls of a chain.
    pub(super) later: bool,
}

#[cfg(feature = "std")]
impl ExpectedFds {
    /// Expecting no file descriptors.
    pub(super) const NONE: Self = Self {
        message: false,
        later: false,
    };

    /// What the receive of the reply to `call` expects: the file descriptors of the reply if the
    /// method returns some, and those of the protocol that follows if the call asks for an upgrade,
    /// as the reply and the data of that protocol may come in the same read.
    pub(super) fn of<Method>(call: &Call<Method>) -> Self {
        Self {
            message: call.return_fds(),
            later: call.upgrade(),
        }
    }
}

/// File descriptors received along with data in the buffer.
#[cfg(feature = "std")]
#[derive(Debug)]
pub(super) struct PendingFds {
    /// Buffer position of a byte that came with the file descriptors.
    ///
    /// The file descriptors belong to the message this byte is part of. That's only known once the
    /// message is read, as what follows a message isn't necessarily another message, e.g. after a
    /// protocol upgrade.
    pub(super) pos: usize,
    /// The file descriptors.
    pub(super) fds: Vec<OwnedFd>,
}

/// Take the file descriptors received for the message spanning `msg` in the buffer, terminator
/// included.
#[cfg(feature = "std")]
fn take_fds(pending_fds: &mut VecDeque<PendingFds>, msg: RangeInclusive<usize>) -> Vec<OwnedFd> {
    let mut fds = Vec::new();
    while let Some(pending) = pending_fds.front_mut() {
        match pending.pos {
            pos if pos > *msg.end() => break,
            // Came with data before the message, which was received already.
            pos if pos < *msg.start() => (),
            _ if fds.is_empty() => fds = core::mem::take(&mut pending.fds),
            _ => fds.append(&mut pending.fds),
        }
        pending_fds.pop_front();
    }

    fds
}
