//! Contains connection related API.
//!
//! The [`Connection`] type provides a low-level API for sending and receiving Varlink messages.
//! For most use cases, you'll want to use the higher-level [`proxy`] and [`interface`] attribute
//! macros instead, which generate type-safe client and server code respectively.
//!
//! # Client Usage with `proxy` Macro
//!
//! The [`proxy`] macro generates methods on `Connection<S>` for calling remote service methods:
//!
//! ```
//! #[zlink_core::proxy(
//!     interface = "org.example.Calculator",
//!     // Not needed in the real code because you'll use `proxy` through `zlink` crate.
//!     crate = "zlink_core",
//! )]
//! trait CalculatorProxy {
//!     async fn add(&mut self, a: f64, b: f64) -> zlink_core::Result<Result<f64, CalcError>>;
//! }
//!
//! #[derive(Debug, zlink_core::ReplyError)]
//! #[zlink(interface = "org.example.Calculator")]
//! # #[zlink(crate = "zlink_core")]
//! enum CalcError {}
//! ```
//!
//! # Server Usage with `interface` Macro
//!
//! The [`interface`] macro implements the [`Interface`] trait for the type of an `impl` block, and
//! the [`Service`] derive macro implements the [`Service`] trait for a struct that holds such
//! types. See the documentation of the two macros for details and examples.
//!
//! # Low-Level API
//!
//! For advanced use cases that require more control, the [`Connection`] type provides direct access
//! to message sending and receiving via methods like [`Connection::send_call`],
//! [`Connection::receive_reply`], and [`Connection::chain_call`] for pipelining.
//!
//! # File descriptor passing
//!
//! Over Unix domain sockets, messages can carry file descriptors (with the `std` feature), which
//! travel out of band, as `SCM_RIGHTS` ancillary data alongside the bytes of the message. Sockets
//! declare whether they support this through [`Socket::CAN_TRANSFER_FDS`]. The methods sending
//! messages take the file descriptors to pass along, and the ones receiving messages return the
//! file descriptors that came with them. The file descriptors to send can be owned, shared or
//! borrowed (see [`Fd`]).
//!
//! Varlink recommends sending data in-band when feasible, since file descriptors don't cross the
//! other transports that Varlink can be carried over. Interfaces may pass file descriptors when
//! sending the data in-band would be impossible, unreasonably inefficient or insecure, such as to
//! transfer large amounts of data through a pipe or a memory file. The Varlink specification sets
//! the rules for passing them, those that systemd's `sd-varlink` established. zlink follows them,
//! and so interoperates with `sd-varlink`. They're the model D-Bus has used to pass file
//! descriptors for more than a decade:
//!
//! * The file descriptors of a message are sent along with its first byte, and the file descriptors
//!   received belong to the message whose first byte came with them.
//! * The peers don't negotiate the capability. Whether a method call or reply comes with file
//!   descriptors, and what they are, is part of the interface. Since the Varlink IDL has no type
//!   for file descriptors, parameters refer to them by their index in the list of file descriptors
//!   of the message.
//! * Receiving file descriptors is opt-in, so that a peer can't make another take in file
//!   descriptors that it never asked for. A connection receives none unless it's set to (see
//!   `ReadConnection::set_receive_fds`) or the call whose reply it receives returns some (see
//!   `Call::return_fds`): it reads from the socket without room for them, so that they're closed
//!   before they reach the process, as far as the socket can tell, and closes those that reach it
//!   all the same. A server has the connections of its service receive them only if the service
//!   takes some (see `Service::RECEIVES_FDS`), and has its listener and their sockets refuse them
//!   otherwise, where the kernel can: since Linux 6.16, a socket can turn its `SO_PASSRIGHTS`
//!   option off, which makes sending file descriptors to it fail with `EPERM` (see
//!   `ReadHalf::set_pass_fds`). The socket of a connection upgraded to another protocol stays as
//!   the server set it (see `TakeOver`). Clients leave their sockets as they are, as whether a
//!   client expects file descriptors changes from call to call.
//! * A server closes the connection of a client that sends more file descriptors than the server
//!   has room for. The file descriptors of replies count too while they wait to be sent. Clients
//!   could use up all those of the process otherwise (see `Server::run`).
//! * On Linux, a server waits until a client has read the file descriptors of a reply before it
//!   sends that client another one. The server also handles no further call of that client until
//!   then. Linux limits how many file descriptors can be unread (see `Server::run`).
//! * A method that takes file descriptors has to cope with a call that comes with the wrong number
//!   of them, and should answer it with the `org.varlink.service.InvalidParameter` error (see
//!   [`interface`]).
//! * A message gets all of its file descriptors or none. Linux drops them from the first that the
//!   receiving process can't take, such as when it has as many open as its limit (`RLIMIT_NOFILE`)
//!   allows or when a security module refuses it one, and hands out the message all the same. zlink
//!   then closes those before it, as `sd-varlink` does, and logs a warning: the message comes
//!   without any, and the messages after it come with their own. FreeBSD and Apple's platforms fail
//!   the read instead, and with it the receiving of the message.
//! * Linux limits the number of file descriptors sent at once, and hence per message, to 253.
//!
//! [`proxy`]: macro@crate::proxy
//! [`interface`]: macro@crate::interface
//! [`Interface`]: crate::service::Interface
//! [`Service`]: crate::service::Service
//! [`Fd`]: crate::Fd
//! [`Socket::CAN_TRANSFER_FDS`]: socket::Socket::CAN_TRANSFER_FDS

#[cfg(feature = "std")]
pub mod byte_stream;
#[cfg(feature = "std")]
mod credentials;
#[cfg(all(feature = "handover", target_os = "linux"))]
mod handover;
#[cfg(all(feature = "handover", target_os = "linux"))]
pub use handover::Handover;
#[cfg(all(feature = "std", feature = "server"))]
mod limits;
#[cfg(all(feature = "std", feature = "server"))]
pub(crate) use limits::{Limits, Usage};
#[cfg(all(not(feature = "std"), feature = "server"))]
mod no_limits;
#[cfg(all(not(feature = "std"), feature = "server"))]
pub(crate) use no_limits::{Limits, Usage};
#[cfg(feature = "server")]
mod peer_info;
#[cfg(feature = "server")]
pub use peer_info::PeerInfo;
mod read_connection;
#[cfg(feature = "std")]
pub use credentials::Credentials;
#[cfg(feature = "std")]
pub use credentials::PassedCredentials;
#[cfg(feature = "std")]
use read_connection::ExpectedFds;
pub use read_connection::ReadConnection;
mod rewind;
pub use rewind::Rewind;
#[cfg(feature = "std")]
pub use zocket::{Gid, Pid, Uid};
pub mod chain;
pub mod socket;
#[cfg(test)]
mod tests;
mod write_connection;
#[cfg(feature = "std")]
use crate::Fd;
#[cfg(feature = "server")]
use crate::call::Incoming;
use crate::{
    Call, Result,
    reply::{self, Reply},
};
#[cfg(feature = "std")]
use alloc::vec;
pub use chain::Chain;
use core::{fmt::Debug, pin::pin, sync::atomic::AtomicUsize};
use futures_util::future::{Either, select, try_join};
#[cfg(feature = "std")]
use socket::FetchPeerCredentials;
#[cfg(all(feature = "std", feature = "server", target_os = "macos"))]
use write_connection::HeldSockets;
use write_connection::QueuedCalls;
pub use write_connection::WriteConnection;

use serde::{Deserialize, Serialize};
pub use socket::Socket;

// Type alias for receive methods - std returns FDs, no_std doesn't
#[cfg(feature = "std")]
type RecvResult<T> = (T, Vec<std::os::fd::OwnedFd>);
#[cfg(not(feature = "std"))]
type RecvResult<T> = T;

/// A connection.
///
/// The low-level API to send and receive messages.
///
/// Each connection gets a unique identifier when created that can be queried using
/// [`Connection::id`]. This ID is shared between the read and write halves of the connection. It
/// can be used to associate the read and write halves of the same connection.
///
/// If you make calls over the connection, the service at the other end can stop reading them until
/// you receive its replies. So once neither the calls nor the replies fit the buffers of the
/// socket, you and the service would wait for each other. If you send many calls, or large ones,
/// receive the replies to some of them before you send more, or use a [`Chain`], which receives the
/// replies while it sends the calls. Only a chain with a call that gets a reply does so, though:
/// before you send `oneway` calls alone, receive the replies to the calls before them, e.g. by
/// polling the stream of an earlier chain to its end.
///
/// # Cancel safety
///
/// All async methods of this type are cancel safe unless explicitly stated otherwise in its
/// documentation.
#[derive(Debug)]
pub struct Connection<S: Socket> {
    read: ReadConnection<S::ReadHalf>,
    write: WriteConnection<S::WriteHalf>,
    #[cfg(feature = "std")]
    credentials: Option<std::sync::Arc<Credentials>>,
}

impl<S> Connection<S>
where
    S: Socket,
{
    /// Create a new connection.
    pub fn new(socket: S) -> Self {
        let (read, write) = socket.split();
        let id = NEXT_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        Self {
            read: ReadConnection::new(read, id),
            write: WriteConnection::new(write, id),
            #[cfg(feature = "std")]
            credentials: None,
        }
    }

    /// The reference to the read half of the connection.
    pub fn read(&self) -> &ReadConnection<S::ReadHalf> {
        &self.read
    }

    /// The mutable reference to the read half of the connection.
    pub fn read_mut(&mut self) -> &mut ReadConnection<S::ReadHalf> {
        &mut self.read
    }

    /// The reference to the write half of the connection.
    pub fn write(&self) -> &WriteConnection<S::WriteHalf> {
        &self.write
    }

    /// The mutable reference to the write half of the connection.
    pub fn write_mut(&mut self) -> &mut WriteConnection<S::WriteHalf> {
        &mut self.write
    }

    /// Split the connection into read and write halves.
    ///
    /// [`ReadConnection::into_read_half`] and [`WriteConnection::into_write_half`] take the socket
    /// halves out of these, e.g. to switch to another protocol after an upgrade (see
    /// [`Call::upgrade`]).
    ///
    /// Note: This consumes any cached credentials. If you need the credentials after splitting,
    /// call [`Connection::peer_credentials`] before splitting.
    pub fn split(self) -> (ReadConnection<S::ReadHalf>, WriteConnection<S::WriteHalf>) {
        (self.read, self.write)
    }

    /// Join the read and write halves into a connection (the opposite of [`Connection::split`]).
    pub fn join(read: ReadConnection<S::ReadHalf>, write: WriteConnection<S::WriteHalf>) -> Self {
        Self {
            read,
            write,
            #[cfg(feature = "std")]
            credentials: None,
        }
    }

    /// The unique identifier of the connection.
    pub fn id(&self) -> usize {
        assert_eq!(self.read.id(), self.write.id());
        self.read.id()
    }

    /// Sends a method call.
    ///
    /// Convenience wrapper around [`WriteConnection::send_call`], except that it sends nothing
    /// once the connection has received a message that broke the protocol (see
    /// [`ReadConnection`]): it fails with [`Error::ProtocolViolation`] instead.
    ///
    /// [`Error::ProtocolViolation`]: crate::Error::ProtocolViolation
    pub async fn send_call<Method>(
        &mut self,
        call: &Call<Method>,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'_>>,
    ) -> Result<()>
    where
        Method: Serialize + Debug,
    {
        self.read.fail_if_broken()?;
        self.write
            .send_call(
                call,
                #[cfg(feature = "std")]
                fds,
            )
            .await
    }

    /// Receives a method call reply.
    ///
    /// Convenience wrapper around [`ReadConnection::receive_reply`].
    pub async fn receive_reply<'r, ReplyParams, ReplyError>(
        &'r mut self,
    ) -> Result<RecvResult<reply::Result<ReplyParams, ReplyError>>>
    where
        ReplyParams: Deserialize<'r> + Debug,
        ReplyError: Deserialize<'r> + Debug,
    {
        self.read.receive_reply().await
    }

    /// Call a method and receive a reply.
    ///
    /// This is a convenience method that combines [`Connection::send_call`] and
    /// [`Connection::receive_reply`]. Unlike the latter, it knows whether the reply may continue,
    /// which only one to a call that set `more` may (see [`Call::more`]). Any other reply that
    /// continues breaks the Varlink protocol: the call fails with [`Error::ProtocolViolation`]
    /// then, and the connection receives nothing after it (see [`ReadConnection`]).
    ///
    /// The reply is to this call, rather than to an earlier one. The service at the other end
    /// answers the calls on a connection in order, so the replies to earlier calls that weren't
    /// received come first, such as the one to a call whose future was dropped before it completed,
    /// e.g. by a timeout, or the rest of those to a call that set `more`. This waits for them, and
    /// discards them, before it sends the call. If you don't want to wait for them, drop the
    /// connection, and call the method on a new one. The earlier calls can still take effect then.
    ///
    /// A `oneway` call gets no reply (see [`Call::oneway`]), so this waits for none, and returns an
    /// empty one once the call is sent.
    ///
    /// # Cancel safety
    ///
    /// If the future is dropped while it waits for the replies to earlier calls, the call isn't
    /// made. If it's dropped later, the service can still handle the call, as Varlink has no way to
    /// cancel one, and the reply is discarded before the one to a later call. The connection can be
    /// used either way, except after two kinds of calls, where it has to be dropped as well. If the
    /// call set `more`, and its replies have no end, a later call would wait for good. If it asked
    /// for an upgrade (see [`Call::upgrade`]), and the service accepted that, the service takes the
    /// next call for data of the other protocol.
    ///
    /// [`Error::ProtocolViolation`]: crate::Error::ProtocolViolation
    pub async fn call_method<'r, Method, ReplyParams, ReplyError>(
        &'r mut self,
        call: &Call<Method>,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'_>>,
    ) -> Result<RecvResult<reply::Result<ReplyParams, ReplyError>>>
    where
        Method: Serialize + Debug,
        ReplyParams: Deserialize<'r> + Debug,
        ReplyError: Deserialize<'r> + Debug,
    {
        // The peer only gets to this call after the earlier ones, so we can as well wait for their
        // replies before we send it. That way, a call that is made again after each timeout doesn't
        // pile up in a busy peer, and a large call doesn't get stuck behind a large reply: a peer
        // such as `Server` reads none of our calls until it has written the reply, and we have to
        // read the reply for that.
        if !call.oneway() {
            self.discard_replies().await?;
        }

        self.send_call(
            call,
            #[cfg(feature = "std")]
            fds,
        )
        .await?;

        if call.oneway() {
            let reply = Ok(Reply::new(None));
            #[cfg(feature = "std")]
            return Ok((reply, vec![]));
            #[cfg(not(feature = "std"))]
            return Ok(reply);
        }

        let reply = self
            .read
            .receive_reply_to(
                call.more(),
                #[cfg(feature = "std")]
                ExpectedFds::of(call),
            )
            .await;
        // Any reply to this call, even an error or one that can't be deserialized, tells that the
        // peer has received the call, and so all of the sockets that we sent.
        #[cfg(all(feature = "std", target_os = "macos"))]
        if matches!(
            reply,
            Ok(_)
                | Err(crate::Error::VarlinkService(_)
                    | crate::Error::UnknownErrorReply(_)
                    | crate::Error::Json(_))
        ) {
            self.write.held_sockets.clear();
        }

        reply
    }

    /// Receive a method call over the socket.
    ///
    /// Convenience wrapper around [`ReadConnection::receive_call`].
    pub async fn receive_call<'m, Method>(&'m mut self) -> Result<RecvResult<Call<Method>>>
    where
        Method: Deserialize<'m> + Debug,
    {
        self.read.receive_call().await
    }

    /// Receives a method call, as a server does (see [`ReadConnection::receive_incoming`]).
    #[cfg(feature = "server")]
    pub(crate) async fn receive_incoming<'m, Method>(
        &'m mut self,
    ) -> Result<RecvResult<Incoming<Method>>>
    where
        Method: Deserialize<'m> + Debug,
    {
        self.read.receive_incoming().await
    }

    /// Send a reply over the socket.
    ///
    /// Convenience wrapper around [`WriteConnection::send_reply`], except that it sends nothing
    /// once the connection has received a message that broke the protocol (see
    /// [`ReadConnection`]), not even what was enqueued before it: it fails with
    /// [`Error::ProtocolViolation`] instead.
    ///
    /// [`Error::ProtocolViolation`]: crate::Error::ProtocolViolation
    pub async fn send_reply<ReplyParams>(
        &mut self,
        reply: &Reply<ReplyParams>,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'_>>,
    ) -> Result<()>
    where
        ReplyParams: Serialize + Debug,
    {
        self.read.fail_if_broken()?;
        self.write
            .send_reply(
                reply,
                #[cfg(feature = "std")]
                fds,
            )
            .await
    }

    /// Send an error reply over the socket.
    ///
    /// Convenience wrapper around [`WriteConnection::send_error`], except that it sends nothing
    /// once the connection has received a message that broke the protocol (see
    /// [`ReadConnection`]), not even what was enqueued before it: it fails with
    /// [`Error::ProtocolViolation`] instead.
    ///
    /// [`Error::ProtocolViolation`]: crate::Error::ProtocolViolation
    pub async fn send_error<ReplyError>(
        &mut self,
        error: &ReplyError,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'_>>,
    ) -> Result<()>
    where
        ReplyError: Serialize + Debug,
    {
        self.read.fail_if_broken()?;
        self.write
            .send_error(
                error,
                #[cfg(feature = "std")]
                fds,
            )
            .await
    }

    /// Enqueue a call to the server.
    ///
    /// Convenience wrapper around [`WriteConnection::enqueue_call`], except that it enqueues
    /// nothing once the connection has received a message that broke the protocol (see
    /// [`ReadConnection`]): it fails with [`Error::ProtocolViolation`] instead.
    ///
    /// [`Error::ProtocolViolation`]: crate::Error::ProtocolViolation
    pub fn enqueue_call<Method>(&mut self, method: &Call<Method>) -> Result<()>
    where
        Method: Serialize + Debug,
    {
        self.read.fail_if_broken()?;
        self.write.enqueue_call(
            method,
            #[cfg(feature = "std")]
            vec![],
        )
    }

    /// Flush the connection.
    ///
    /// Convenience wrapper around [`WriteConnection::flush`], except that it writes nothing once
    /// the connection has received a message that broke the protocol (see [`ReadConnection`]), not
    /// even the calls and replies enqueued before it: it fails with [`Error::ProtocolViolation`]
    /// instead.
    ///
    /// [`Error::ProtocolViolation`]: crate::Error::ProtocolViolation
    pub async fn flush(&mut self) -> Result<()> {
        self.read.fail_if_broken()?;
        self.write.flush().await
    }

    /// Start a chain of method calls.
    ///
    /// This allows batching multiple calls together and sending them at once, often in a single
    /// write operation.
    ///
    /// # Examples
    ///
    /// ## Basic Usage with Sequential Access
    ///
    /// ```no_run
    /// use zlink_core::{Connection, Call, reply};
    /// use serde::{Serialize, Deserialize};
    /// use serde_prefix_all::prefix_all;
    /// use futures_util::{pin_mut, stream::StreamExt};
    ///
    /// # async fn example() -> zlink_core::Result<()> {
    /// # let mut conn: Connection<zlink_core::connection::socket::impl_for_doc::Socket> = todo!();
    ///
    /// #[prefix_all("org.example.")]
    /// #[derive(Debug, Serialize, Deserialize)]
    /// #[serde(tag = "method", content = "parameters")]
    /// enum Methods {
    ///     GetUser { id: u32 },
    ///     GetProject { id: u32 },
    /// }
    ///
    /// #[derive(Debug, Deserialize)]
    /// struct User { name: String }
    ///
    /// #[derive(Debug, Deserialize)]
    /// struct Project { title: String }
    ///
    /// #[derive(Debug, zlink_core::ReplyError)]
    /// #[zlink(interface = "org.example")]
    /// # #[zlink(crate = "zlink_core")]
    /// enum ApiError {
    ///     UserNotFound { code: i32 },
    ///     ProjectNotFound { code: i32 },
    /// }
    ///
    /// let get_user = Call::new(Methods::GetUser { id: 1 });
    /// let get_project = Call::new(Methods::GetProject { id: 2 });
    ///
    /// // Chain calls and send them in a batch
    /// # #[cfg(feature = "std")]
    /// let replies = conn
    ///     .chain_call::<Methods>(&get_user, [])?
    ///     .append(&get_project, [])?
    ///     .send::<User, ApiError>().await?;
    /// # #[cfg(not(feature = "std"))]
    /// # let replies = conn
    /// #     .chain_call::<Methods>(&get_user)?
    /// #     .append(&get_project)?
    /// #     .send::<User, ApiError>().await?;
    /// pin_mut!(replies);
    ///
    /// // Access replies sequentially.
    /// # #[cfg(feature = "std")]
    /// # {
    /// let (user_reply, _fds) = replies.next().await.unwrap()?;
    /// let (project_reply, _fds) = replies.next().await.unwrap()?;
    ///
    /// match user_reply {
    ///     Ok(user) => println!("User: {}", user.parameters().unwrap().name),
    ///     Err(error) => println!("User error: {:?}", error),
    /// }
    /// # }
    /// # #[cfg(not(feature = "std"))]
    /// # {
    /// # let user_reply = replies.next().await.unwrap()?;
    /// # let _project_reply = replies.next().await.unwrap()?;
    /// #
    /// # match user_reply {
    /// #     Ok(user) => println!("User: {}", user.parameters().unwrap().name),
    /// #     Err(error) => println!("User error: {:?}", error),
    /// # }
    /// # }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// ## Arbitrary Number of Calls
    ///
    /// ```no_run
    /// # use zlink_core::{Connection, Call, reply};
    /// # use serde::{Serialize, Deserialize};
    /// # use futures_util::{pin_mut, stream::StreamExt};
    /// # use serde_prefix_all::prefix_all;
    /// # async fn example() -> zlink_core::Result<()> {
    /// # let mut conn: Connection<zlink_core::connection::socket::impl_for_doc::Socket> = todo!();
    /// # #[prefix_all("org.example.")]
    /// # #[derive(Debug, Serialize, Deserialize)]
    /// # #[serde(tag = "method", content = "parameters")]
    /// # enum Methods {
    /// #     GetUser { id: u32 },
    /// # }
    /// # #[derive(Debug, Deserialize)]
    /// # struct User { name: String }
    /// # #[derive(Debug, zlink_core::ReplyError)]
    /// # #[zlink(interface = "org.example")]
    /// # #[zlink(crate = "zlink_core")]
    /// # enum ApiError {
    /// #     UserNotFound { code: i32 },
    /// #     ProjectNotFound { code: i32 },
    /// # }
    /// # let get_user = Call::new(Methods::GetUser { id: 1 });
    ///
    /// // Chain many calls.
    /// # #[cfg(feature = "std")]
    /// let mut chain = conn.chain_call::<Methods>(&get_user, [])?;
    /// # #[cfg(not(feature = "std"))]
    /// # let mut chain = conn.chain_call::<Methods>(&get_user)?;
    /// # #[cfg(feature = "std")]
    /// for i in 2..100 {
    ///     chain = chain.append(&Call::new(Methods::GetUser { id: i }), [])?;
    /// }
    /// # #[cfg(not(feature = "std"))]
    /// # for i in 2..100 {
    /// #     chain = chain.append(&Call::new(Methods::GetUser { id: i }))?;
    /// # }
    ///
    /// let replies = chain.send::<User, ApiError>().await?;
    /// pin_mut!(replies);
    ///
    /// // Process all replies sequentially.
    /// # #[cfg(feature = "std")]
    /// while let Some(result) = replies.next().await {
    ///     let (user_reply, _fds) = result?;
    ///     // Handle each reply...
    ///     match user_reply {
    ///         Ok(user) => println!("User: {}", user.parameters().unwrap().name),
    ///         Err(error) => println!("Error: {:?}", error),
    ///     }
    /// }
    /// # #[cfg(not(feature = "std"))]
    /// # while let Some(result) = replies.next().await {
    /// #     let user_reply = result?;
    /// #     // Handle each reply...
    /// #     match user_reply {
    /// #         Ok(user) => println!("User: {}", user.parameters().unwrap().name),
    /// #         Err(error) => println!("Error: {:?}", error),
    /// #     }
    /// # }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Performance Benefits
    ///
    /// Instead of a write operation for each call, the chain often sends all calls in a single
    /// one, reducing context switching and therefore minimizing latency.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::ProtocolViolation`] once the connection has received a message that
    /// broke the protocol (see [`ReadConnection`]).
    ///
    /// [`Error::ProtocolViolation`]: crate::Error::ProtocolViolation
    pub fn chain_call<'c, #[cfg(feature = "std")] 'f, Method>(
        &'c mut self,
        call: &Call<Method>,
        #[cfg(feature = "std")] fds: impl IntoIterator<Item = Fd<'f>>,
    ) -> Result<Chain<'c, S>>
    where
        Method: Serialize + Debug,
    {
        Chain::new(
            self,
            call,
            #[cfg(feature = "std")]
            fds,
        )
    }

    /// Create a chain from an iterator of method calls.
    ///
    /// This allows creating a chain from any iterator yielding method types or calls. Each item
    /// is automatically converted to a [`Call`] via [`Into<Call<Method>>`]. Unlike
    /// [`Connection::chain_call`], this method allows building chains from dynamically-sized
    /// collections.
    ///
    /// # Errors
    ///
    /// Returns [`Error::EmptyChain`] if the iterator is empty, fails with
    /// [`Error::ProtocolViolation`] once the connection has received a message that broke the
    /// protocol (see [`ReadConnection`]), and fails like [`Chain::append`] if a call can't be
    /// queued, which leaves the calls before it queued.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use zlink_core::Connection;
    /// use serde::{Serialize, Deserialize};
    /// use serde_prefix_all::prefix_all;
    /// use futures_util::{pin_mut, stream::StreamExt};
    ///
    /// # async fn example() -> zlink_core::Result<()> {
    /// # let mut conn: Connection<zlink_core::connection::socket::impl_for_doc::Socket> = todo!();
    ///
    /// #[prefix_all("org.example.")]
    /// #[derive(Debug, Serialize, Deserialize)]
    /// #[serde(tag = "method", content = "parameters")]
    /// enum Methods {
    ///     GetUser { id: u32 },
    /// }
    ///
    /// #[derive(Debug, Deserialize)]
    /// struct User { name: String }
    ///
    /// #[derive(Debug, zlink_core::ReplyError)]
    /// #[zlink(interface = "org.example")]
    /// # #[zlink(crate = "zlink_core")]
    /// enum ApiError {
    ///     UserNotFound { code: i32 },
    /// }
    ///
    /// let user_ids = [1, 2, 3, 4, 5];
    /// let replies = conn
    ///     .chain_from_iter::<Methods, _, _>(
    ///         user_ids.iter().map(|&id| Methods::GetUser { id })
    ///     )?
    ///     .send::<User, ApiError>()
    ///     .await?;
    /// pin_mut!(replies);
    ///
    /// # #[cfg(feature = "std")]
    /// while let Some(result) = replies.next().await {
    ///     let (user_reply, _fds) = result?;
    ///     // Handle each reply...
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// [`Error::EmptyChain`]: crate::Error::EmptyChain
    /// [`Error::ProtocolViolation`]: crate::Error::ProtocolViolation
    pub fn chain_from_iter<'c, Method, MethodCall, MethodCalls>(
        &'c mut self,
        calls: MethodCalls,
    ) -> Result<Chain<'c, S>>
    where
        Method: Serialize + Debug,
        MethodCall: Into<Call<Method>>,
        MethodCalls: IntoIterator<Item = MethodCall>,
    {
        let mut iter = calls.into_iter().map(Into::into);
        let first = iter.next().ok_or(crate::Error::EmptyChain)?;
        let chain = Chain::new(
            self,
            &first,
            #[cfg(feature = "std")]
            [],
        )?;

        iter.try_fold(chain, |chain, call| {
            chain.append(
                &call,
                #[cfg(feature = "std")]
                [],
            )
        })
    }

    /// Create a chain from an iterator of method calls with file descriptors.
    ///
    /// Similar to [`Connection::chain_from_iter`], but allows passing file descriptors with each
    /// call. Each item in the iterator is a tuple of a method type (or [`Call`]) and its
    /// associated file descriptors (see [`Fd`]).
    ///
    /// # Errors
    ///
    /// Returns [`Error::EmptyChain`] if the iterator is empty, fails with
    /// [`Error::ProtocolViolation`] once the connection has received a message that broke the
    /// protocol (see [`ReadConnection`]), and fails like [`Chain::append`] if a call can't be
    /// queued, which leaves the calls before it queued.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use zlink_core::Connection;
    /// use serde::{Serialize, Deserialize};
    /// use serde_prefix_all::prefix_all;
    /// use zlink_core::Fd;
    ///
    /// # async fn example() -> zlink_core::Result<()> {
    /// # let mut conn: Connection<zlink_core::connection::socket::impl_for_doc::Socket> = todo!();
    ///
    /// #[prefix_all("org.example.")]
    /// #[derive(Debug, Serialize, Deserialize)]
    /// #[serde(tag = "method", content = "parameters")]
    /// enum Methods {
    ///     SendFile { name: String },
    /// }
    ///
    /// #[derive(Debug, Deserialize)]
    /// struct FileResult { success: bool }
    ///
    /// #[derive(Debug, zlink_core::ReplyError)]
    /// #[zlink(interface = "org.example")]
    /// # #[zlink(crate = "zlink_core")]
    /// enum ApiError {
    ///     SendFailed { reason: String },
    /// }
    ///
    /// let calls_with_fds: Vec<(Methods, Vec<Fd<'_>>)> = vec![
    ///     (Methods::SendFile { name: "file1.txt".into() }, vec![/* fd1 */]),
    ///     (Methods::SendFile { name: "file2.txt".into() }, vec![/* fd2 */]),
    /// ];
    ///
    /// let replies = conn
    ///     .chain_from_iter_with_fds::<Methods, _, _, _>(calls_with_fds)?
    ///     .send::<FileResult, ApiError>()
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// [`Error::EmptyChain`]: crate::Error::EmptyChain
    /// [`Error::ProtocolViolation`]: crate::Error::ProtocolViolation
    #[cfg(feature = "std")]
    pub fn chain_from_iter_with_fds<'c, 'f, Method, MethodCall, MethodCalls, Fds>(
        &'c mut self,
        calls: MethodCalls,
    ) -> Result<Chain<'c, S>>
    where
        Method: Serialize + Debug,
        MethodCall: Into<Call<Method>>,
        MethodCalls: IntoIterator<Item = (MethodCall, Fds)>,
        Fds: IntoIterator<Item = Fd<'f>>,
    {
        let mut iter = calls.into_iter().map(|(call, fds)| (call.into(), fds));
        let (first, first_fds) = iter.next().ok_or(crate::Error::EmptyChain)?;
        let chain = Chain::new(self, &first, first_fds)?;

        iter.try_fold(chain, |chain, (call, fds)| chain.append(&call, fds))
    }

    /// The credentials of the peer.
    ///
    /// The connection fetches them from its socket once and keeps them. This method only fetches
    /// them if the connection doesn't have them yet. The Unix domain socket listeners of the
    /// runtime crates fetch them when they accept a connection.
    #[cfg(feature = "std")]
    pub async fn peer_credentials(&mut self) -> std::io::Result<&std::sync::Arc<Credentials>>
    where
        S::ReadHalf: socket::FetchPeerCredentials,
    {
        if self.credentials.is_none() {
            let creds = self.read.read_half().fetch_peer_credentials().await?;
            self.credentials = Some(std::sync::Arc::new(creds));
        }

        // Safety: `unwrap` won't panic because we ensure above that it's set correctly if the
        // method doesn't error out.
        Ok(self.credentials.as_ref().unwrap())
    }

    /// The credentials passed through over the socket with the latest message (if any).
    #[cfg(all(feature = "std", target_os = "linux"))]
    pub fn received_credentials(&self) -> Option<&std::sync::Arc<PassedCredentials>>
    where
        S::ReadHalf: socket::UnixSocket,
    {
        self.read.received_credentials()
    }

    /// Set the credentials to send with all subsequent writes.
    ///
    /// This is only available for `std` feature and `linux` target.
    #[cfg(all(feature = "std", target_os = "linux"))]
    pub fn set_credentials(&mut self, credentials: Option<PassedCredentials>) {
        self.write.set_credentials(credentials);
    }

    /// The ID of the user that the client at the other end runs as. It's `None` if the connection
    /// doesn't have the credentials of the client.
    ///
    /// A server limits what the clients of one user can take up (see [`Usage`]).
    #[cfg(feature = "server")]
    pub(crate) fn peer_user(&self) -> Option<u32> {
        #[cfg(feature = "std")]
        return self
            .credentials
            .as_ref()
            .map(|credentials| credentials.unix_user_id().as_raw());
        // Only the connections of `std` have credentials.
        #[cfg(not(feature = "std"))]
        return None;
    }

    /// What is known of the peer at the other end of the connection.
    ///
    /// The server gives a service this, of the connection that a call came over, along with the
    /// call (see [`Service::handle`](crate::Service::handle)). This lets code that hands calls to
    /// a service itself, such as a test, do the same.
    #[cfg(feature = "server")]
    pub fn peer_info(&mut self) -> PeerInfo<'_, S> {
        let Self {
            read,
            #[cfg(feature = "std")]
            credentials,
            ..
        } = self;

        PeerInfo::new(
            read,
            #[cfg(feature = "std")]
            credentials,
        )
    }

    /// Enqueue `value`, such as a reply, along with `fds`, for the next flush to send.
    #[cfg(feature = "server")]
    pub(crate) fn enqueue<T>(
        &mut self,
        value: &T,
        #[cfg(feature = "std")] fds: alloc::vec::Vec<Fd<'_>>,
    ) -> Result<()>
    where
        T: Serialize + ?Sized + Debug,
    {
        trace!(
            "connection {}: enqueuing: {:?}",
            self.id(),
            crate::log::debug2format(value)
        );
        self.write.enqueue(
            value,
            #[cfg(feature = "std")]
            fds,
        )
    }

    /// Flush the connection for the server that serves it (see
    /// [`WriteConnection::flush_to_client`]).
    #[cfg(feature = "server")]
    pub(crate) async fn flush_to_client(&mut self) -> Result<()> {
        self.read.fail_if_broken()?;
        self.write.flush_to_client().await
    }

    /// Count what the connection takes up with `usage` from now on.
    ///
    /// What it takes up already counts too, even if that goes over the limits. The connection
    /// receives nothing after a message whose file descriptors go over the limit.
    #[cfg(feature = "server")]
    pub(crate) fn set_usage(&mut self, usage: Usage) {
        #[cfg(feature = "std")]
        self.write.set_usage(usage.another());
        self.read.set_usage(usage);
    }

    /// Further counters for the connection, if it has limits. They start at zero.
    #[cfg(feature = "server")]
    pub(crate) fn another_usage(&self) -> Option<Usage> {
        self.read.another_usage()
    }

    /// Take the counters of the connection. The connection has no limits then.
    ///
    /// What the replies take up stops counting at once. The rest counts until the counters are
    /// dropped.
    #[cfg(feature = "server")]
    pub(crate) fn take_usage(&mut self) -> Option<Usage> {
        #[cfg(feature = "std")]
        let _ = self.write.take_usage();
        self.read.take_usage()
    }

    /// Take what a server has to keep until the connection ends.
    ///
    /// If the server upgrades the connection to another protocol, that's when this protocol ends.
    #[cfg(feature = "server")]
    pub(crate) fn take_held(&mut self) -> Held {
        Held {
            _read_usage: self.read.take_usage(),
            #[cfg(all(feature = "std", target_os = "macos"))]
            _sent_sockets: self.write.take_held_sockets(),
        }
    }

    /// Wait until the peer leaves, while we have nothing to send to it, and return whether it did.
    ///
    /// That's `false` once we can't tell any more when the peer leaves, because it sent its next
    /// call or shut down its writing half, or if the socket can't tell at all. An error means that
    /// we can't receive the next call any more.
    #[cfg(feature = "server")]
    pub(crate) async fn peer_left(&mut self) -> Result<bool> {
        match self.read.fill().await {
            Ok(()) | Err(crate::Error::UnexpectedEof) => (),
            Err(e) => return Err(e),
        }

        Ok(!self.write.is_peer_receiving().await)
    }

    // Writes what's queued, but stops once the next reply after those to `calls` is buffered, as
    // the peer can stop reading our calls until we read its replies. It discards the replies to
    // `calls`, and `fds` is what the one after them expects. Returns whether it stopped before it
    // was done.
    async fn flush_until_reply(
        &mut self,
        calls: QueuedCalls,
        #[cfg(feature = "std")] fds: ExpectedFds,
    ) -> Result<bool> {
        let replied = async {
            self.read
                .discard_replies(
                    calls,
                    #[cfg(feature = "std")]
                    fds,
                )
                .await?;

            self.read
                .fill_for(
                    #[cfg(feature = "std")]
                    fds,
                )
                .await
        };

        // The flush is polled first, so that it writes all that the socket has room for, even if
        // the reply is there already. If a write fails, we don't wait for the reply, as it may
        // never come: we can't tell which of the calls left the socket.
        match select(pin!(self.write.flush()), pin!(replied)).await {
            Either::Left((flushed, _)) => flushed.map(|()| false),
            Either::Right((replied, _)) => replied.map(|()| true),
        }
    }

    // Receives the replies to the calls made so far that weren't received yet, and discards them.
    async fn discard_replies(&mut self) -> Result<()> {
        let calls = self.write.calls;
        if calls.more(self.read.num_answered_calls).is_none() {
            return Ok(());
        }

        self.read.fail_if_broken()?;
        // Some of the calls can still be queued. We read the replies while we write these calls, as
        // the peer can stop reading them until we read its replies.
        let discarded = self.read.discard_replies(
            calls,
            #[cfg(feature = "std")]
            ExpectedFds::NONE,
        );
        try_join(self.write.flush(), discarded).await?;

        Ok(())
    }
}

/// What a server has to keep until a connection ends (see [`Connection::take_held`]).
#[cfg(feature = "server")]
#[derive(Debug)]
pub(crate) struct Held {
    /// The counters for the connection and for what came over it.
    _read_usage: Option<Usage>,
    /// The sockets that went over the connection, and their counters.
    #[cfg(all(feature = "std", target_os = "macos"))]
    _sent_sockets: (HeldSockets, Option<Usage>),
}

impl<S> From<S> for Connection<S>
where
    S: Socket,
{
    fn from(socket: S) -> Self {
        Self::new(socket)
    }
}

pub(crate) const BUFFER_SIZE: usize = 256;
const MAX_BUFFER_SIZE: usize = 100 * 1024 * 1024; // Don't allow buffers over 100MB.
/// The size of the largest method call that a server receives. `sd-varlink` has the same limit.
#[cfg(feature = "server")]
const MAX_CALL_SIZE: usize = 16 * 1024 * 1024;
/// The size of the largest buffer that a connection of a server keeps between two messages. Buffers
/// of up to this size don't count towards the limit on memory.
#[cfg(feature = "server")]
pub(crate) const SMALL_BUFFER_SIZE: usize = 64 * 1024;

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
