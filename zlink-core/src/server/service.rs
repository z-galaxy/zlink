//! Service-related API.

use core::{fmt::Debug, future::Future};

use futures_util::Stream;
use serde::{Deserialize, Serialize};

#[cfg(feature = "service")]
#[doc(hidden)]
pub use super::dispatch;
#[cfg(all(feature = "handover", target_os = "linux"))]
pub use super::handover::Resume;
#[cfg(feature = "idl")]
pub use super::interface::Interface;
pub use super::upgrade::{TakeOver, Upgraded};
pub use crate::reply::Infallible;
use crate::{
    Call, Reply,
    connection::{PeerInfo, Socket},
};

/// The item type that a [`Service::ReplyStream`] yields.
///
/// Each item is either an [`Ok`] success [`Reply`] or an [`Err`] error reply. Services whose
/// streaming methods never fail should set [`Service::ReplyStreamError`] to [`Infallible`], in
/// which case the `Err` arm is statically unreachable.
///
/// On `std`, the alias additionally pairs the result with the file descriptors to send. Since the
/// stream outlives the [`Service::handle`] call that returned it, they can't be borrowed from the
/// service, but they can be shared with it (see [`Fd`]). On `no_std`, it is just the result.
///
/// [`Fd`]: crate::Fd
#[cfg(feature = "std")]
pub type ReplyStreamItem<Params, Error> = (
    core::result::Result<Reply<Params>, Error>,
    Vec<crate::Fd<'static>>,
);
/// The item type that a [`Service::ReplyStream`] yields.
///
/// Each item is either an [`Ok`] success [`Reply`] or an [`Err`] error reply. Services whose
/// streaming methods never fail should set [`Service::ReplyStreamError`] to [`Infallible`], in
/// which case the `Err` arm is statically unreachable.
///
/// On `std`, the alias additionally pairs the result with the file descriptors to send. Since the
/// stream outlives the [`Service::handle`] call that returned it, they can't be borrowed from the
/// service, but they can be shared with it. On `no_std`, it is just the result.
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
// FIXME: Remove this once Rust 1.102 is out. The lint of Rust 1.101 wrongly flags a documented
// method as undocumented if it has no body and one of its parameters has an attribute.
#[allow(missing_docs)]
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
    ///
    /// It also gets the vendor extensions of a call, the members whose names have a `.`, and should
    /// ignore those that it doesn't know, as the specification recommends.
    ///
    /// A server closes the connection on a call that this type fails to be deserialized from,
    /// unless the type fails on one of the parameters of the call and tells which. The server then
    /// answers the call with an `org.varlink.service.InvalidParameter` error that names the
    /// parameter, unless the call is oneway, and goes on serving the connection. A type that the
    /// `Deserialize` derive implements tells which parameter it fails on, one that it doesn't have
    /// (with `deny_unknown_fields`), that it needs and the call lacks, that the call passes twice
    /// or whose value doesn't fit, unless it buffers the call before it reads the parameters, as an
    /// untagged or an internally tagged enum does, or one with a `#[serde(flatten)]` field that
    /// takes `parameters`.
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
    /// The type of an error reply produced by a streaming method.
    ///
    /// Unlike [`Self::ReplyError`], this type cannot borrow from `&self` (the stream outlives the
    /// `handle` call). Services whose streaming methods never fail should set this to
    /// [`Infallible`] — the `Err` arm of [`ReplyStreamItem`] then becomes statically unreachable.
    type ReplyStreamError: Serialize + Debug;
    /// The type of the multi-reply stream.
    ///
    /// The replies of a method that can send more than one (see [`MethodReply::Multi`]). Each
    /// stream item is either a success [`Reply`] or an error of type [`Self::ReplyStreamError`].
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

    /// Whether the service receives file descriptors, which its method calls can come with (`std`
    /// only).
    ///
    /// The Varlink specification has a service receive file descriptors only if it implements an
    /// interface that makes use of them, so it receives none by default, and has the listening
    /// socket refuse them. A server sets its listener (see [`Listener::set_pass_fds`]) and each
    /// connection that it serves (see [`ReadConnection::set_receive_fds`] and
    /// [`ReadHalf::set_pass_fds`]) to what this says: a service whose methods take none can't be
    /// made to take in file descriptors that it never asked for. The same goes for the protocol
    /// that a connection is upgraded to (see [`TakeOver`]).
    ///
    /// The `Service` derive macro sets this if any of its interfaces receives them (see
    /// `Interface::RECEIVES_FDS`), and the `interface` attribute macro if any of its methods takes
    /// them. A service that wraps another has to set it as the service that it wraps does.
    ///
    /// [`Listener::set_pass_fds`]: crate::Listener::set_pass_fds
    /// [`ReadConnection::set_receive_fds`]: crate::connection::ReadConnection::set_receive_fds
    /// [`ReadHalf::set_pass_fds`]: crate::connection::socket::ReadHalf::set_pass_fds
    #[cfg(feature = "std")]
    const RECEIVES_FDS: bool = false;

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
            'ser,
            Self::ReplyParams<'ser>,
            Self::ReplyStream,
            Self::ReplyError<'ser>,
            Self::Upgrade,
        >,
    >;
}

/// The result of a [`Service::handle`] call.
///
/// On `std`, this is a tuple of the method reply and the file descriptors to send with it, which
/// can borrow from the service for `'f` (see [`Fd`]). On `no_std`, this is just the method reply.
///
/// [`Fd`]: crate::Fd
#[cfg(feature = "std")]
pub type HandleResult<'f, Params, ReplyStream, ReplyError, Upgrade = ()> = (
    MethodReply<Params, ReplyStream, ReplyError, Upgrade>,
    Vec<crate::Fd<'f>>,
);
/// The result of a [`Service::handle`] call.
///
/// On `std`, this is a tuple of the method reply and the file descriptors to send with it, which
/// can borrow from the service for `'f`. On `no_std`, this is just the method reply.
#[cfg(not(feature = "std"))]
pub type HandleResult<'f, Params, ReplyStream, ReplyError, Upgrade = ()> =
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
    ///
    /// A call that set `more` gets the replies of the stream up to the final one: the first that
    /// doesn't set `continues`, or an error reply. Any other call gets the first reply alone,
    /// without `continues`, and a `oneway` call gets none. The server drops the stream once it gave
    /// the final reply, and closes the connection if the stream ends before then, as the client
    /// would wait for the final reply forever.
    ///
    /// The server also drops the stream if the client leaves before the final reply. Over a Unix
    /// domain socket, it finds that out at once, unless the client sent its next call or shut down
    /// its writing half before. In these cases, it finds that out when it sends the next reply, or
    /// when something else wakes it, such as another client: it then looks for the client again,
    /// but at most once a second. Over other transports, it may find that out only when it sends
    /// the next reply.
    ///
    /// If the call asked for an upgrade, the server closes the connection without a reply, as the
    /// first one would confirm the upgrade: confirm it with [`MethodReply::Upgrade`] instead.
    Multi(ReplyStream),
    /// A single reply confirming the upgrade that the call asked for (see [`Call::upgrade`]).
    ///
    /// After sending the reply, the server hands the socket of the connection over to the state
    /// (see [`TakeOver`]). If the call didn't ask for an upgrade, the reply is sent like
    /// [`MethodReply::Single`]'s and the state is dropped.
    Upgrade(Option<Params>, Upgrade),
}
