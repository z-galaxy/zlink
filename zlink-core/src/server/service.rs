//! Service-related API.

use core::{fmt::Debug, future::Future};

use futures_util::Stream;
use serde::{Deserialize, Serialize};

#[cfg(feature = "service")]
#[doc(hidden)]
pub use super::dispatch;
#[cfg(feature = "idl")]
pub use super::interface::Interface;
pub use super::{
    infallible::Infallible,
    upgrade::{TakeOver, Upgraded},
};
use crate::{
    Call, Reply,
    connection::{PeerInfo, Socket},
};

/// The item type that a [`Service::ReplyStream`] yields.
///
/// Each item is either an [`Ok`] success [`Reply`] or an [`Err`] error reply. Services whose
/// streaming and deferred methods never fail should set [`Service::ReplyStreamError`] to
/// [`Infallible`], in which case the `Err` arm is statically unreachable.
///
/// On `std`, the alias additionally pairs the result with the file descriptors to send. On
/// `no_std`, it is just the result.
#[cfg(feature = "std")]
pub type ReplyStreamItem<Params, Error> = (
    core::result::Result<Reply<Params>, Error>,
    Vec<std::os::fd::OwnedFd>,
);
/// The item type that a [`Service::ReplyStream`] yields.
///
/// Each item is either an [`Ok`] success [`Reply`] or an [`Err`] error reply. Services whose
/// streaming and deferred methods never fail should set [`Service::ReplyStreamError`] to
/// [`Infallible`], in which case the `Err` arm is statically unreachable.
///
/// On `std`, the alias additionally pairs the result with the file descriptors to send. On
/// `no_std`, it is just the result.
#[cfg(not(feature = "std"))]
pub type ReplyStreamItem<Params, Error> = core::result::Result<Reply<Params>, Error>;

/// Service trait for handling method calls.
///
/// Instead of implementing this trait manually, prefer writing each interface of the service as a
/// type with an `impl` block that has the [`interface`] attribute macro, and deriving the trait
/// with the [`Service`] derive macro for a struct that holds those types. The macros handle the
/// boilerplate of method dispatching, error handling, and streaming replies.
///
/// See the documentation of the two macros for details and examples.
///
/// [`interface`]: macro@crate::interface
/// [`Service`]: derive@crate::Service
pub trait Service<Sock>
where
    Sock: Socket,
{
    /// The type of method call that this service handles.
    ///
    /// This should be a type that can deserialize itself from a complete method call message: i-e
    /// an object containing `method` and `parameter` fields. This can be easily achieved using the
    /// `serde::Deserialize` derive (See the code snippet in
    /// [`crate::connection::WriteConnection::send_call`] documentation for an example).
    type MethodCall<'de>: Deserialize<'de> + Debug;
    /// The type of the successful reply.
    ///
    /// This should be a type that can serialize itself as the `parameters` field of the reply.
    type ReplyParams<'ser>: Serialize + Debug
    where
        Self: 'ser;
    /// The type of the item that [`Service::ReplyStream`] will be expected to yield.
    ///
    /// This should be a type that can serialize itself as the `parameters` field of the reply.
    type ReplyStreamParams: Serialize + Debug;
    /// The type of an error reply produced by a streaming or deferred method.
    ///
    /// Unlike [`Self::ReplyError`], this type cannot borrow from `&self` (the stream outlives the
    /// `handle` call). Services whose streaming and deferred methods never fail should set this to
    /// [`Infallible`] — the `Err` arm of [`ReplyStreamItem`] then becomes statically unreachable.
    type ReplyStreamError: Serialize + Debug;
    /// The type of the stream of the replies of a call that streams them
    /// ([`MethodReply::Multi`]), or of the reply of a call that defers it
    /// ([`MethodReply::Deferred`]).
    ///
    /// Each stream item is either a success [`Reply`] or an error of type
    /// [`Self::ReplyStreamError`].
    type ReplyStream: Stream<Item = ReplyStreamItem<Self::ReplyStreamParams, Self::ReplyStreamError>>
        + Unpin;
    /// The type of the error reply.
    ///
    /// This should be a type that can serialize itself to the whole reply object, containing
    /// `error` and `parameter` fields. This can be easily achieved using the `serde::Serialize`
    /// derive (See the code snippet in [`crate::connection::ReadConnection::receive_reply`]
    /// documentation for an example).
    ///
    /// Services whose methods never fail can use [`Infallible`] for this type as well.
    type ReplyError<'ser>: Serialize + Debug
    where
        Self: 'ser;
    /// The state that takes over the connections upgraded to another protocol.
    ///
    /// The state comes with the reply confirming the upgrade (see [`MethodReply::Upgrade`]), and
    /// carries what the new protocol needs from the method call. Services that don't support
    /// upgrades can set this to `()`.
    type Upgrade: TakeOver<Sock>;

    /// Handle a method call.
    ///
    /// `peer_info` is what is known of the peer that made the call, such as its credentials. The
    /// server writes the reply once this returns, and only then reads the next call on the
    /// connection.
    fn handle<'ser>(
        &'ser mut self,
        method: &'ser Call<Self::MethodCall<'_>>,
        peer_info: PeerInfo<'_, Sock>,
        #[cfg(feature = "std")] fds: Vec<std::os::fd::OwnedFd>,
    ) -> impl Future<
        Output = HandleResult<
            Self::ReplyParams<'ser>,
            Self::ReplyStream,
            Self::ReplyError<'ser>,
            Self::Upgrade,
        >,
    >;
}

/// The result of a [`Service::handle`] call.
///
/// On `std`, this is a tuple of the method reply and the file descriptors to send with it. On
/// `no_std`, this is just the method reply.
#[cfg(feature = "std")]
pub type HandleResult<Params, ReplyStream, ReplyError, Upgrade = ()> = (
    MethodReply<Params, ReplyStream, ReplyError, Upgrade>,
    Vec<std::os::fd::OwnedFd>,
);
/// The result of a [`Service::handle`] call.
///
/// On `std`, this is a tuple of the method reply and the file descriptors to send with it. On
/// `no_std`, this is just the method reply.
#[cfg(not(feature = "std"))]
pub type HandleResult<Params, ReplyStream, ReplyError, Upgrade = ()> =
    MethodReply<Params, ReplyStream, ReplyError, Upgrade>;

/// A service method call reply.
#[derive(Debug)]
#[non_exhaustive]
pub enum MethodReply<Params, ReplyStream, ReplyError, Upgrade = ()> {
    /// A single reply.
    ///
    /// If the call asked for an upgrade, this reply confirms it but the server then closes the
    /// connection, since there's nothing to take it over with: confirm it with
    /// [`MethodReply::Upgrade`] instead.
    Single(Option<Params>),
    /// An error reply.
    Error(ReplyError),
    /// A multi-reply stream.
    Multi(ReplyStream),
    /// A single reply, or error reply, that comes later: the first item of the stream.
    ///
    /// The server serves the other connections while the reply comes, which lets a method of a
    /// [`Server`]'s service, which handles one method call at a time, wait, such as for a timer or
    /// for I/O, without holding up the method calls on them, as long as what it waits for doesn't
    /// borrow the service. The stream is polled while the server handles those calls too, so that
    /// a call may wait for the reply in turn. A [`MultiServer`] serves the other connections while
    /// a method waits anyway, and serves a deferred reply all the same, so that a service can be
    /// served by either server. Once the reply comes, the server drops the stream, writes the reply
    /// as it does a [`MethodReply::Single`] or [`MethodReply::Error`] one, and goes on to the next
    /// method call on the connection. The file descriptors to send with the reply come with
    /// the item of the stream: those that come with the `MethodReply` are dropped, as they are for
    /// [`MethodReply::Multi`]. A one-way call is waited for all the same, but gets no reply. If the
    /// stream ends without yielding anything, the server goes on with the connection of a one-way
    /// call, and closes that of any other call, whose client would otherwise wait for the reply
    /// forever.
    ///
    /// The call is in progress until the reply comes, so a server that stops (see
    /// [`Server::run_until`] and [`MultiServer::run_until`]) waits for it, however long that takes,
    /// and then writes as much of it as it can without waiting for the client, as it does for the
    /// other calls in progress. It handles no other call meanwhile, so a reply that waits for a
    /// call on another connection never comes, and the stop never completes: the future of such a
    /// reply must also complete once the service is told to stop. If the call asked for an
    /// upgrade, the reply confirms it as a [`MethodReply::Single`] one does.
    ///
    /// [`Server`]: crate::Server
    /// [`Server::run_until`]: crate::Server::run_until
    /// [`MultiServer`]: crate::MultiServer
    /// [`MultiServer::run_until`]: crate::MultiServer::run_until
    Deferred(ReplyStream),
    /// A single reply confirming the upgrade that the call asked for (see [`Call::upgrade`]).
    ///
    /// After sending the reply, the server hands the socket of the connection over to the state
    /// (see [`TakeOver`]). If the call didn't ask for an upgrade, the reply is sent like
    /// [`MethodReply::Single`]'s and the state is dropped.
    Upgrade(Option<Params>, Upgrade),
}
