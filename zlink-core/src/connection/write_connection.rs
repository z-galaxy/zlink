//! Contains connection related API.

use core::fmt::Debug;
#[cfg(all(feature = "std", feature = "server"))]
use core::future::poll_fn;
#[cfg(all(feature = "std", target_os = "macos"))]
use std::os::fd::RawFd;
#[cfg(all(feature = "std", any(feature = "server", target_os = "macos")))]
use std::os::fd::{AsFd, AsRawFd};

#[cfg(all(feature = "std", target_os = "macos"))]
use alloc::collections::BTreeMap;
#[cfg(all(feature = "std", feature = "server"))]
use alloc::collections::BTreeSet;
#[cfg(feature = "std")]
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use serde::Serialize;

use super::{BUFFER_SIZE, Call, MAX_BUFFER_SIZE, Reply, socket::WriteHalf};
#[cfg(all(feature = "std", feature = "server"))]
use super::{SMALL_BUFFER_SIZE, Usage};
use crate::{
    call::{NO_METHOD, has_method},
    json_ser,
    log::debug2format,
};

#[cfg(feature = "std")]
use crate::Fd;

/// A connection.
///
/// The low-level API to send messages.
///
/// A message with a float that is NaN or infinite fails to be sent, with [`Error::Json`], and
/// nothing of it is queued: JSON can't represent such floats, and the Varlink specification
/// forbids sending them. An interface that needs them can map them to `null` in a field that can
/// be `null`, or send them as strings, as the specification suggests.
///
/// # Cancel safety
///
/// All async methods of this type are cancel safe unless explicitly stated otherwise in its
/// documentation. If the future of a method that writes is dropped before it completes, the
/// unwritten data stays queued, and the next flush or send writes it first.
///
/// [`Error::Json`]: crate::Error::Json
#[derive(Debug)]
pub struct WriteConnection<Write: WriteHalf> {
    pub(super) socket: Write,
    /// The queued messages.
    pub(super) buffer: Vec<u8>,
    /// How much of `buffer` was written.
    written: usize,
    id: usize,
    #[cfg(feature = "std")]
    pending_fds: VecDeque<MessageFds>,
    // Counts `buffer`, and the first of `pending_fds`: those that wait for the peer to make room.
    // It leaves out the messages that were queued since. On macOS, it also counts `held_sockets`,
    // and the sockets that a flush is about to add to these. Only the connections of a server have
    // one.
    #[cfg(all(feature = "std", feature = "server"))]
    usage: Option<Usage>,
    /// How many file descriptors were sent that the peer may not have read yet. Only a server
    /// finds out when the peer has read them (see [`WriteConnection::flush_to_client`]).
    #[cfg(all(feature = "std", feature = "server"))]
    pub(super) num_unread_fds: usize,
    #[cfg(all(feature = "std", target_os = "linux"))]
    credentials: Option<crate::connection::PassedCredentials>,
    // The sockets sent that the peer may not have received yet. The kernel of macOS takes a socket
    // that is on its way to a process, and open in none, for one that nothing can reach anymore.
    // Whenever a Unix socket is closed, by any process, it looks for such sockets and shuts them
    // down, which loses what there was to read from them. It leaves files of other kinds alone.
    // `Connection::call_method` closes them when a reply to its call tells that the peer has
    // received them. The keys are the numbers of their file descriptors. A socket that several
    // messages share is thus here only once.
    #[cfg(all(feature = "std", target_os = "macos"))]
    pub(super) held_sockets: HeldSockets,
    // The calls queued that get replies (see `ReadConnection::num_answered_calls`).
    pub(super) calls: QueuedCalls,
}

impl<Write: WriteHalf> WriteConnection<Write> {
    /// Create a new connection.
    pub(super) fn new(socket: Write, id: usize) -> Self {
        Self {
            socket,
            id,
            buffer: Vec::with_capacity(BUFFER_SIZE),
            written: 0,
            #[cfg(feature = "std")]
            pending_fds: VecDeque::new(),
            #[cfg(all(feature = "std", feature = "server"))]
            usage: None,
            #[cfg(all(feature = "std", feature = "server"))]
            num_unread_fds: 0,
            #[cfg(all(feature = "std", target_os = "linux"))]
            credentials: None,
            #[cfg(all(feature = "std", target_os = "macos"))]
            held_sockets: HeldSockets::new(),
            calls: QueuedCalls::default(),
        }
    }

    /// The unique identifier of the connection.
    #[inline]
    pub fn id(&self) -> usize {
        self.id
    }

    /// Sends a method call.
    ///
    /// The generic `Method` is the type of the method name and its input parameters. This should be
    /// a type that can serialize itself to a complete method call message, i-e an object containing
    /// `method` and `parameter` fields. This can be easily achieved using the `serde::Serialize`
    /// derive:
    ///
    /// ```rust
    /// use serde::{Serialize, Deserialize};
    /// use serde_prefix_all::prefix_all;
    ///
    /// #[prefix_all("org.example.ftl.")]
    /// #[derive(Debug, Serialize, Deserialize)]
    /// #[serde(tag = "method", content = "parameters")]
    /// enum MyMethods<'m> {
    ///    // The name needs to be the fully-qualified name of the error.
    ///    Alpha { param1: u32, param2: &'m str},
    ///    Bravo,
    ///    Charlie { param1: &'m str },
    /// }
    /// ```
    ///
    /// The `fds` parameter contains file descriptors to send along with the call.
    pub async fn send_call<Method>(
        &mut self,
        call: &Call<Method>,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'_>>,
    ) -> crate::Result<()>
    where
        Method: Serialize + Debug,
    {
        self.enqueue_call(
            call,
            #[cfg(feature = "std")]
            fds,
        )?;

        self.flush().await
    }

    /// Send a reply over the socket.
    ///
    /// The generic parameter `Params` is the type of the successful reply. This should be a type
    /// that can serialize itself as the `parameters` field of the reply.
    ///
    /// The `fds` parameter contains file descriptors to send along with the reply.
    pub async fn send_reply<Params>(
        &mut self,
        reply: &Reply<Params>,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'_>>,
    ) -> crate::Result<()>
    where
        Params: Serialize + Debug,
    {
        trace!(
            "connection {}: sending reply: {:?}",
            self.id,
            debug2format(reply)
        );
        self.write(
            reply,
            #[cfg(feature = "std")]
            fds,
        )
        .await
    }

    /// Send an error reply over the socket.
    ///
    /// The generic parameter `ReplyError` is the type of the error reply. This should be a type
    /// that can serialize itself to the whole reply object, containing `error` and `parameter`
    /// fields. This can be easily achieved using the `serde::Serialize` derive (See the code
    /// snippet in [`super::ReadConnection::receive_reply`] documentation for an example).
    ///
    /// The `fds` parameter contains file descriptors to send along with the error.
    pub async fn send_error<ReplyError>(
        &mut self,
        error: &ReplyError,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'_>>,
    ) -> crate::Result<()>
    where
        ReplyError: Serialize + Debug,
    {
        trace!(
            "connection {}: sending error: {:?}",
            self.id,
            debug2format(error)
        );
        self.write(
            error,
            #[cfg(feature = "std")]
            fds,
        )
        .await
    }

    /// Enqueue a call to be sent over the socket.
    ///
    /// Similar to [`WriteConnection::send_call`], except that the call is not sent immediately but
    /// enqueued for later sending. This is useful when you want to send multiple calls in a
    /// batch.
    ///
    /// The `fds` parameter contains file descriptors to send along with the call.
    pub fn enqueue_call<#[cfg(feature = "std")] 'f, Method>(
        &mut self,
        call: &Call<Method>,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'f>>,
    ) -> crate::Result<()>
    where
        Method: Serialize + Debug,
    {
        trace!(
            "connection {}: enqueuing call: {:?}",
            self.id,
            debug2format(call)
        );
        let start = self.buffer.len();
        self.enqueue(
            call,
            #[cfg(feature = "std")]
            fds,
        )?;
        // Most calls start with the method. The others are read to find it, without the NUL byte
        // that ends them.
        let message = &self.buffer[start..];
        if !message.starts_with(br#"{"method":""#) && !has_method(&message[..message.len() - 1]) {
            self.buffer.truncate(start);
            #[cfg(feature = "std")]
            self.pending_fds.retain(|fds| fds.offset < start);

            return Err(crate::Error::Json(serde::ser::Error::custom(NO_METHOD)));
        }
        if !call.oneway() {
            self.calls.add(call.more());
        }

        Ok(())
    }

    /// Send out the enqueued calls.
    ///
    /// If the returned future is dropped before it completes, the unwritten data stays queued, and
    /// the next flush or send writes it first. The same goes for the bytes the socket has buffered
    /// (see [`WriteHalf::flush`]): the next flush or send sends them out.
    pub async fn flush(&mut self) -> crate::Result<()> {
        while self.written < self.buffer.len() {
            self.write_next(true).await?;
        }
        self.buffer.clear();
        self.written = 0;
        #[cfg(all(feature = "std", feature = "server"))]
        self.shrink_buffer();

        // Even with nothing queued: an earlier flush may have been dropped right here.
        self.socket.flush().await
    }

    /// Whether the peer can still receive messages, as far as the socket can tell without sending
    /// any.
    #[cfg(feature = "server")]
    pub(super) async fn is_peer_receiving(&mut self) -> bool {
        #[cfg(feature = "std")]
        let fds: &[Fd<'_>] = &[];

        // An empty write sends nothing, but fails on a Unix domain socket that the peer closed.
        self.socket
            .write(
                &[],
                #[cfg(feature = "std")]
                fds,
                #[cfg(all(feature = "std", target_os = "linux"))]
                None,
            )
            .await
            .is_ok()
    }

    /// The underlying write half of the socket.
    pub fn write_half(&self) -> &Write {
        &self.socket
    }

    /// Consume the connection into the underlying write half of the socket.
    ///
    /// Messages that were enqueued but not flushed yet are dropped, so [flush](Self::flush) them
    /// first if needed. This is useful to switch the socket over to another protocol, e.g. after a
    /// method call that asked for an upgrade (see [`Call::upgrade`]).
    pub fn into_write_half(self) -> Write {
        self.socket
    }

    /// Set the credentials to send with all subsequent writes.
    ///
    /// This is only available for `std` feature and `linux` target.
    #[cfg(all(feature = "std", target_os = "linux"))]
    pub fn set_credentials(&mut self, credentials: Option<crate::connection::PassedCredentials>) {
        self.credentials = credentials;
    }

    /// Flush the connection for the server that serves it, and wait until the client has read the
    /// file descriptors of the messages.
    ///
    /// The messages count towards the limits of the server until they're written: their memory, and
    /// the file descriptors of those that wait to be sent. All of their file descriptors count
    /// towards a limit of their own until the client has read them. The flush first waits for the
    /// other clients of the user to make room for these. It fails if the messages go over a limit.
    /// If the returned future is dropped, they count until a later flush is done.
    #[cfg(feature = "server")]
    pub(super) async fn flush_to_client(&mut self) -> crate::Result<()> {
        #[cfg(feature = "std")]
        {
            self.count_buffer()?;
            self.count_unread_fds().await?;
            // We keep the sockets open once they're sent, so they have to count before that.
            #[cfg(target_os = "macos")]
            self.count_fds(self.num_fds(Fd::is_socket))?;
            let written = self.write_to_client().await;
            // Even if the write failed, those that were sent have to count until the client has
            // read them.
            self.wait_until_fds_are_read().await?;

            written
        }
        #[cfg(not(feature = "std"))]
        self.flush().await
    }

    /// Count what the messages take up with `usage` from now on (see
    /// [`WriteConnection::flush_to_client`]).
    ///
    /// What the connection has already counts at once, even if it goes over the limits.
    #[cfg(all(feature = "std", feature = "server"))]
    pub(super) fn set_usage(&mut self, mut usage: Usage) {
        usage.fds.set(self.num_fds(|_| true));
        usage.unread_fds.set(self.num_fds_to_be_read());
        usage.set_buffer(self.buffer.capacity());
        self.usage = Some(usage);
    }

    /// Take the counters of the messages. They have no limits then.
    #[cfg(all(feature = "std", feature = "server"))]
    pub(super) fn take_usage(&mut self) -> Option<Usage> {
        self.usage.take()
    }

    /// Take the sockets that the connection keeps open, and their counters.
    #[cfg(all(feature = "std", feature = "server", target_os = "macos"))]
    pub(super) fn take_held_sockets(&mut self) -> (HeldSockets, Option<Usage>) {
        (core::mem::take(&mut self.held_sockets), self.usage.take())
    }

    /// A connection that writes `data` first, along with `fds`, the file descriptors of its
    /// messages, and then what is sent through it, over `socket`.
    ///
    /// `data` is what was enqueued for another connection over the socket but not written, as
    /// [`WriteConnection::into_unwritten`] gives it.
    #[cfg(all(feature = "handover", target_os = "linux"))]
    pub(super) fn with_unwritten(
        socket: Write,
        id: usize,
        data: Vec<u8>,
        fds: VecDeque<MessageFds>,
    ) -> Self {
        let mut conn = Self::new(socket, id);
        conn.buffer = data;
        conn.pending_fds = fds;

        conn
    }

    /// Consume the connection into the write half of the socket, what was enqueued but not
    /// written, and the file descriptors of its messages, positioned in it.
    ///
    /// If a flush was cancelled after a partial write, only the unwritten part is included.
    #[cfg(all(feature = "handover", target_os = "linux"))]
    pub(super) fn into_unwritten(mut self) -> (Write, Vec<u8>, VecDeque<MessageFds>) {
        self.buffer.drain(..self.written);
        // The FDs of a partly written message went with its first bytes, and its entry with them,
        // so the remaining entries all start at or after `written`.
        for msg in &mut self.pending_fds {
            msg.offset -= self.written;
        }

        (self.socket, self.buffer, self.pending_fds)
    }

    pub(super) async fn write<T>(
        &mut self,
        value: &T,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'_>>,
    ) -> crate::Result<()>
    where
        T: Serialize + ?Sized + Debug,
    {
        self.enqueue(
            value,
            #[cfg(feature = "std")]
            fds,
        )?;

        self.flush().await
    }

    pub(super) fn enqueue<#[cfg(feature = "std")] 'f, T>(
        &mut self,
        value: &T,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'f>>,
    ) -> crate::Result<()>
    where
        T: Serialize + ?Sized + Debug,
    {
        // The queue owns the file descriptors of its messages, as it can write them after the
        // borrows of the caller end, such as when a send is cancelled. The borrowed ones are
        // duplicated before anything of the message is queued, so that a failure queues nothing.
        #[cfg(feature = "std")]
        let fds = fds
            .into_iter()
            .map(Fd::into_static)
            .collect::<std::io::Result<Vec<_>>>()?;

        #[cfg(feature = "std")]
        let start_pos = self.buffer.len();
        json_ser::append_message(value, &mut self.buffer, MAX_BUFFER_SIZE)?;

        // Store FDs with message offset and length.
        #[cfg(feature = "std")]
        if !fds.is_empty() {
            self.pending_fds.push_back(MessageFds {
                offset: start_pos,
                len: self.buffer.len() - start_pos,
                fds,
            });
        }

        Ok(())
    }

    /// Write part of the unwritten data: up to the next message with file descriptors, or that
    /// message, with its file descriptors, if it's next.
    ///
    /// If the socket has no room, this waits for it only if `wait` is set. The output tells whether
    /// it wrote anything.
    async fn write_next(&mut self, wait: bool) -> crate::Result<bool> {
        let start = self.written;
        #[cfg(feature = "std")]
        let (end, fds, of_msg) = match self.pending_fds.front() {
            // The file descriptors go with the first byte of their message.
            Some(msg) if msg.offset == start => (start + msg.len, &msg.fds[..], true),
            Some(msg) => (msg.offset, &[][..], false),
            None => (self.buffer.len(), &[][..], false),
        };
        #[cfg(feature = "std")]
        trace!(
            "connection {}: flushing {} bytes with {} FDs",
            self.id,
            end - start,
            fds.len()
        );
        #[cfg(not(feature = "std"))]
        let end = self.buffer.len();
        #[cfg(not(feature = "std"))]
        trace!("connection {}: flushing {} bytes", self.id, end - start);

        let buf = &self.buffer[start..end];
        #[cfg(all(feature = "std", target_os = "linux"))]
        let credentials = self.credentials.as_ref();
        let written = if wait {
            let writing = self.socket.write(
                buf,
                #[cfg(feature = "std")]
                fds,
                #[cfg(all(feature = "std", target_os = "linux"))]
                credentials,
            );

            Some(writing.await?)
        } else {
            self.socket.try_write(
                buf,
                #[cfg(feature = "std")]
                fds,
                #[cfg(all(feature = "std", target_os = "linux"))]
                credentials,
            )?
        };
        let Some(written) = written else {
            return Ok(false);
        };
        // A socket that accepts nothing would have us loop forever.
        if written == 0 {
            return Err(crate::Error::SocketWrite);
        }
        self.written += written;

        // The message's FDs went with its first bytes, so drop its entry, even an empty one, which
        // a hand-over can bring (see `WriteConnection::with_unwritten`).
        #[cfg(feature = "std")]
        if of_msg {
            #[cfg(feature = "server")]
            {
                self.num_unread_fds += self.pending_fds.front().map_or(0, |msg| msg.fds.len());
            }
            #[cfg(target_os = "macos")]
            self.held_sockets.extend(
                self.pending_fds
                    .pop_front()
                    .into_iter()
                    .flat_map(|msg| msg.fds)
                    .filter(Fd::is_socket)
                    .map(|fd| (fd.as_fd().as_raw_fd(), fd)),
            );
            #[cfg(not(target_os = "macos"))]
            self.pending_fds.pop_front();
            #[cfg(feature = "server")]
            self.uncount_sent_fds();
        }

        Ok(true)
    }

    // Writes the messages. The file descriptors that the client has no room for count towards the
    // limit of the server until they're written. This fails if they go over it.
    #[cfg(all(feature = "std", feature = "server"))]
    async fn write_to_client(&mut self) -> crate::Result<()> {
        // Those that go at once don't count.
        while !self.pending_fds.is_empty() && self.write_next(false).await? {}
        self.count_fds(self.num_fds(|_| true))?;

        self.flush().await
    }

    // Waits until the client has read the file descriptors that were sent. They don't count towards
    // the limit on unread ones any more then.
    #[cfg(all(feature = "std", feature = "server"))]
    async fn wait_until_fds_are_read(&mut self) -> crate::Result<()> {
        if self.num_unread_fds > 0 {
            self.socket.wait_until_read().await?;
            self.num_unread_fds = 0;
        }
        let num_fds = self.num_fds_to_be_read();
        if let Some(usage) = &mut self.usage {
            usage.unread_fds.set(num_fds);
        }

        Ok(())
    }

    // Makes sure that this many file descriptors of the messages count towards the limit of the
    // server. This fails if they go over it.
    #[cfg(all(feature = "std", feature = "server"))]
    fn count_fds(&mut self, num_fds: usize) -> crate::Result<()> {
        if let Some(usage) = &mut self.usage
            && !usage.fds.raise_to(num_fds)
        {
            debug!(
                "connection {}: there's no room for the {} file descriptors of its replies",
                self.id, num_fds
            );

            return Err(std::io::Error::from_raw_os_error(libc::EMFILE).into());
        }

        Ok(())
    }

    // Makes sure that the file descriptors of the messages count towards the limit on unread ones
    // of the server. If there's no room for them, this waits for the other clients of the user to
    // read theirs. It fails if there's still no room once they have read all.
    #[cfg(all(feature = "std", feature = "server"))]
    async fn count_unread_fds(&mut self) -> crate::Result<()> {
        let num_fds = self.num_fds_to_be_read();
        if let Some(usage) = &self.usage
            && !usage.unread_fds.has_room(num_fds)
        {
            // They stay open while we wait.
            self.count_fds(self.num_fds(|_| true))?;
        }
        let Some(usage) = &mut self.usage else {
            return Ok(());
        };
        poll_fn(|cx| usage.unread_fds.poll_room(num_fds, cx)).await;
        if !usage.unread_fds.raise_to(num_fds) {
            debug!(
                "connection {}: there's no room for the client to leave {} file descriptors unread",
                self.id, num_fds
            );

            return Err(std::io::Error::from_raw_os_error(libc::EMFILE).into());
        }

        Ok(())
    }

    // How many file descriptors the client has yet to read. This includes those of the messages
    // that are left to write. One that several messages share counts for each of them.
    #[cfg(all(feature = "std", feature = "server"))]
    fn num_fds_to_be_read(&self) -> usize {
        let pending = self.pending_fds.iter().map(|msg| msg.fds.len());

        self.num_unread_fds + pending.sum::<usize>()
    }

    // Makes sure that the messages count towards the limit on memory of the server. This fails if
    // they go over it.
    #[cfg(all(feature = "std", feature = "server"))]
    fn count_buffer(&mut self) -> crate::Result<()> {
        let Some(usage) = &mut self.usage else {
            return Ok(());
        };
        // The buffer can be twice as large as the messages.
        self.buffer.shrink_to(SMALL_BUFFER_SIZE);
        let size = self.buffer.capacity();
        if !usage.add_buffer(size) {
            debug!(
                "connection {}: there's no room for the {} bytes of its replies",
                self.id, size
            );

            return Err(crate::Error::BufferOverflow);
        }

        Ok(())
    }

    // Frees the memory that the messages took up, but for a small buffer. Only the connections of a
    // server do that. Those of a client keep the buffer for their next calls.
    #[cfg(all(feature = "std", feature = "server"))]
    fn shrink_buffer(&mut self) {
        if let Some(usage) = &mut self.usage {
            self.buffer.shrink_to(SMALL_BUFFER_SIZE);
            usage.set_buffer(self.buffer.capacity());
        }
    }

    // Stops counting the file descriptors that were just written. On macOS, the sockets among them
    // go on counting.
    #[cfg(all(feature = "std", feature = "server"))]
    fn uncount_sent_fds(&mut self) {
        // Most file descriptors go at once and never count.
        let Some(mut usage) = self.usage.take_if(|usage| usage.fds.amount() > 0) else {
            return;
        };
        let num_fds = usage.fds.amount().min(self.num_fds(|_| true));
        usage.fds.set(num_fds);
        self.usage = Some(usage);
    }

    // The number of file descriptors that the messages take up. Of those that are left to write, it
    // includes the ones that `counts` picks. On macOS, it also includes the sockets that we sent.
    // One that several messages share counts once.
    #[cfg(all(feature = "std", feature = "server"))]
    fn num_fds(&self, counts: impl Fn(&Fd<'static>) -> bool) -> usize {
        let pending = self.pending_fds.iter().flat_map(|msg| &msg.fds);
        #[cfg(target_os = "macos")]
        let pending = pending.filter(|fd| !self.held_sockets.contains_key(&fd.as_fd().as_raw_fd()));
        let pending: BTreeSet<_> = pending
            .filter(|fd| counts(fd))
            .map(|fd| fd.as_fd().as_raw_fd())
            .collect();
        let num_fds = pending.len();
        #[cfg(target_os = "macos")]
        let num_fds = num_fds + self.held_sockets.len();

        num_fds
    }
}

/// The sockets that a connection keeps open (see `WriteConnection::held_sockets`). The keys are the
/// numbers of their file descriptors.
#[cfg(all(feature = "std", target_os = "macos"))]
pub(super) type HeldSockets = BTreeMap<RawFd, Fd<'static>>;

/// Information about file descriptors pending to be sent with a message.
#[cfg(feature = "std")]
#[derive(Debug)]
pub(super) struct MessageFds {
    /// File descriptors to send with this message.
    pub(super) fds: Vec<Fd<'static>>,
    /// Buffer offset where the message starts.
    pub(super) offset: usize,
    /// Length of the message including the null terminator.
    pub(super) len: usize,
}

/// The calls queued on a connection that get replies, each with its index among them.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct QueuedCalls {
    /// The number of calls.
    num: u64,
    /// Which of the last 64 calls set `more`, the last one in the lowest bit.
    more: u64,
    /// The last one of the calls before those 64 that set `more`.
    older_more: Option<u64>,
}

impl QueuedCalls {
    /// Adds a call, which sets `more` or not.
    pub(super) fn add(&mut self, more: bool) {
        if self.more >> 63 == 1 {
            // The first of the last 64 calls, which this one takes the place of.
            self.older_more = Some(self.num - 64);
        }
        self.num += 1;
        self.more = (self.more << 1) | u64::from(more);
    }

    /// Whether the call at `index` set `more`, if there is such a call.
    ///
    /// Any call before `older_more` is taken for one that did, as it isn't known of these. A list
    /// of the calls still to be answered would tell, but it would only ever grow while the
    /// connection is split, as its write half doesn't learn of the replies then.
    pub(super) fn more(self, index: u64) -> Option<bool> {
        let num_later = self.num.checked_sub(index + 1)?;
        if num_later < 64 {
            return Some((self.more >> num_later) & 1 == 1);
        }

        Some(Some(index) <= self.older_more)
    }
}
