//! Contains connection related API.

#[cfg(feature = "std")]
use core::ops::RangeInclusive;
use core::{fmt::Debug, str::from_utf8};

#[cfg(feature = "server")]
use crate::call::Incoming;
#[cfg(all(feature = "std", target_os = "linux"))]
use crate::connection::PassedCredentials;
use crate::{Result, varlink_service};

use super::{
    BUFFER_SIZE, Call, MAX_BUFFER_SIZE,
    reply::{self, Received, Reply},
    rewind::Rewind,
    socket::ReadHalf,
    write_connection::QueuedCalls,
};
#[cfg(feature = "std")]
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use serde::{Deserialize, de::IgnoredAny};

#[cfg(feature = "std")]
use std::os::fd::OwnedFd;

// Type alias for receive methods - std returns FDs, no_std doesn't
#[cfg(feature = "std")]
type RecvResult<T> = (T, Vec<OwnedFd>);
#[cfg(not(feature = "std"))]
type RecvResult<T> = T;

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
    buffer: Vec<u8>,
    id: usize,
    // File descriptors received along with data in `buffer` that haven't been returned yet.
    #[cfg(feature = "std")]
    pending_fds: VecDeque<PendingFds>,
    // The credentials that came with the latest message received.
    #[cfg(all(feature = "std", target_os = "linux"))]
    received_credentials: Option<std::sync::Arc<PassedCredentials>>,
    // The credentials that came after these, each with the position in `buffer` where the data
    // that came with them starts.
    #[cfg(all(feature = "std", target_os = "linux"))]
    pending_credentials: VecDeque<(usize, std::sync::Arc<PassedCredentials>)>,
    // Whether the messages received come with the file descriptors that the peer sent with them.
    #[cfg(feature = "std")]
    receive_fds: bool,
    // Whether a message that broke the protocol was received, after which none is.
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
            #[cfg(all(feature = "std", target_os = "linux"))]
            pending_credentials: VecDeque::new(),
            #[cfg(feature = "std")]
            receive_fds: false,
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
    /// [`Call::return_fds`]), whatever this is set to. Set this for a connection that receives
    /// method calls that take file descriptors without a server, or whose receives can't tell which
    /// call a reply is to, such as [`ReadConnection::receive_reply`]. For the latter, set it before
    /// the call is sent, as its replies can be read at any time after that.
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
        #[derive(Debug, Deserialize)]
        #[serde(untagged)]
        enum KnownError<'m, ReplyError> {
            #[serde(borrow)]
            Varlink(varlink_service::Error<'m>),
            Error(ReplyError),
        }

        self.read_message(
            #[cfg(feature = "std")]
            fds,
            |reply: serde_json::Result<Received<ReplyParams>>, json, is_last_reply| {
                let error = match reply {
                    Ok(reply) => match reply.error {
                        Some(error) => error,
                        None => {
                            *is_last_reply = ends_call(reply.continues, more)?;
                            let reply = Reply::new(reply.parameters).set_continues(reply.continues);

                            return Ok(Ok(reply));
                        }
                    },
                    Err(e) => match serde_json::from_str::<Received<IgnoredAny>>(json) {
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

                match serde_json::from_str(json) {
                    // Varlink service interface error need to be returned as the top-level error.
                    Ok(KnownError::Varlink(e)) => {
                        Err(crate::Error::VarlinkService(e.into()).into())
                    }
                    Ok(KnownError::Error(e)) => Ok(Err(e)),
                    // So do the errors that the client doesn't know.
                    Err(_) => Err(crate::Error::UnknownErrorReply(error).into()),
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
                |reply: serde_json::Result<Received<IgnoredAny>>, _, is_last_reply| {
                    let reply = reply.map_err(|e| Fault::Protocol(e.into()))?;
                    *is_last_reply = reply.error.is_some() || ends_call(reply.continues, more)?;

                    Ok(())
                },
            )
            .await?;
        }

        Ok(())
    }

    // Makes sure a complete message is buffered, as `fill` does, for a receive that expects `fds`.
    async fn fill_for(&mut self, #[cfg(feature = "std")] fds: ExpectedFds) -> Result<()> {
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
        #[cfg(all(feature = "std", target_os = "linux"))]
        while let Some((start, _)) = self.pending_credentials.front()
            && *start <= null_index
        {
            let credentials = self.pending_credentials.pop_front();
            self.received_credentials = credentials.map(|(_, credentials)| credentials);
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
        self.buffer[pos..self.msgs_end]
            .iter()
            .position(|b| *b == b'\0')
            .map_or(self.msgs_end - 1, |i| pos + i)
    }

    // Reads from the socket until at least one more complete message is buffered, with room for
    // file descriptors if the connection receives them or `expected` has the receive expect them.
    //
    // Dropping the future loses nothing that was read.
    pub(super) async fn read_from_socket(
        &mut self,
        #[cfg(feature = "std")] expected: ExpectedFds,
    ) -> Result<()> {
        if self.msg_pos > 0 {
            // Move what wasn't received yet to the start of the buffer, making room for what comes
            // after it.
            self.buffer.copy_within(self.msg_pos..self.read_pos, 0);
            #[cfg(feature = "std")]
            self.move_pending_fds_to_start();
            #[cfg(all(feature = "std", target_os = "linux"))]
            for (start, _) in &mut self.pending_credentials {
                *start -= self.msg_pos;
            }
            self.read_pos -= self.msg_pos;
            self.msgs_end -= self.msg_pos;
            self.msg_pos = 0;
        }

        loop {
            if self.read_pos == self.buffer.len() {
                if self.read_pos >= MAX_BUFFER_SIZE {
                    return Err(crate::Error::BufferOverflow);
                }

                self.buffer.extend(core::iter::repeat_n(0, BUFFER_SIZE));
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
            if let Some(creds) = result.take_credentials()
                && self
                    .pending_credentials
                    .back()
                    .is_none_or(|(_, latest)| **latest != creds)
            {
                self.pending_credentials
                    .push_back((read_start, std::sync::Arc::new(creds)));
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
                // read, but for the complete messages, is the start of one, so unless that one ends
                // before `pos`, they came in the middle of it. On Linux, that goes unnoticed if
                // this read has the start of a message too, that one or the next, as they may have
                // come with that.
                if read_start > self.msgs_end && !self.buffer[read_start..pos].contains(&b'\0') {
                    debug!(
                        "connection {}: received file descriptors in the middle of a message",
                        self.id
                    );
                    self.broken = true;

                    return Err(crate::Error::ProtocolViolation);
                }
                self.pending_fds.push_back(PendingFds {
                    pos,
                    fds: result.into_fds(),
                });
            }

            // The last NUL byte read terminates the last message read completely, if any.
            if let Some(i) = self.buffer[read_start..self.read_pos]
                .iter()
                .rposition(|b| *b == b'\0')
            {
                self.msgs_end = read_start + i + 1;

                return Ok(());
            }
        }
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
    pub fn into_read_half(self) -> Rewind<Read> {
        #[cfg(feature = "std")]
        {
            let (socket, data, fds) = self.into_unreceived();

            Rewind::new(socket, data, fds)
        }
        #[cfg(not(feature = "std"))]
        {
            let (socket, data) = self.into_unreceived();

            Rewind::new(socket, data)
        }
    }

    /// The credentials passed over the socket with the latest message received (if any).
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
        mut data: Vec<u8>,
        fds: VecDeque<PendingFds>,
        credentials: Option<std::sync::Arc<PassedCredentials>>,
    ) -> Self {
        let read_pos = data.len();
        // The complete messages end with the last NUL byte.
        let msgs_end = data.iter().rposition(|b| *b == b'\0').map_or(0, |i| i + 1);
        data.resize(read_pos.max(BUFFER_SIZE), 0);
        let mut conn = Self::new(socket, id);
        conn.buffer = data;
        conn.read_pos = read_pos;
        conn.msgs_end = msgs_end;
        conn.pending_fds = fds;
        conn.pending_credentials
            .extend(credentials.map(|credentials| (0, credentials)));

        conn
    }

    /// Take the credentials that came with the latest read, which
    /// [`ReadConnection::with_unreceived`] gives to all of what was read but not received.
    #[cfg(all(feature = "handover", target_os = "linux"))]
    pub(super) fn take_received_credentials(
        &mut self,
    ) -> Option<std::sync::Arc<PassedCredentials>> {
        self.pending_credentials
            .pop_back()
            .map(|(_, credentials)| credentials)
            .or(self.received_credentials.take())
    }

    /// Consume the connection into the read half of the socket, what was read from it but not
    /// received, and the file descriptors that came with that (`std` only), positioned in it.
    #[cfg(feature = "std")]
    pub(super) fn into_unreceived(mut self) -> (Read, Vec<u8>, VecDeque<PendingFds>) {
        self.unreceived_to_start();

        (self.socket, self.buffer, self.pending_fds)
    }

    /// Consume the connection into the read half of the socket and what was read from it but not
    /// received.
    #[cfg(not(feature = "std"))]
    pub(super) fn into_unreceived(mut self) -> (Read, Vec<u8>) {
        self.unreceived_to_start();

        (self.socket, self.buffer)
    }

    // Moves what wasn't received to the start of the buffer, which holds nothing else then.
    fn unreceived_to_start(&mut self) {
        // Reuse the buffer for the data that wasn't received.
        self.buffer.truncate(self.read_pos);
        self.buffer.drain(..self.msg_pos);
        #[cfg(feature = "std")]
        self.move_pending_fds_to_start();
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
