// `Deserialize` is implemented by hand: what `serde` derives for a type with a `flatten` field
// reads all the fields into a buffer first, and then the method type from there, which takes
// longer.
mod de;
#[cfg(feature = "service")]
pub(crate) use de::deserialize_name;
mod ser;

mod params;
#[doc(hidden)]
pub use params::OptionalParams;
#[cfg(feature = "proxy")]
mod proxy;
#[cfg(feature = "proxy")]
#[doc(hidden)]
pub use proxy::ProxyCall;
#[cfg(feature = "server")]
mod incoming;
#[cfg(feature = "server")]
pub(crate) use incoming::Incoming;

#[cfg(test)]
mod tests;

use serde::de::IgnoredAny;

/// A method call.
///
/// `M`, the type of the method, has to serialize as an object with the name of the `method` and its
/// `parameters`, if any, as an enum with `#[serde(tag = "method", content = "parameters")]` does.
/// Sending a call without a `method` fails with [`Error::Json`].
///
/// A call may set only one of `oneway`, `more` and `upgrade`, as the Varlink specification has it.
/// Sending a call that sets two of them, or all three, fails with [`Error::Json`].
///
/// [`Error::Json`]: crate::Error::Json
#[derive(Debug, Clone)]
pub struct Call<M> {
    pub(super) method: M,
    pub(super) oneway: bool,
    pub(super) more: bool,
    pub(super) upgrade: bool,
    #[cfg(feature = "std")]
    pub(super) return_fds: bool,
}

impl<M> Call<M> {
    /// Create a new method call.
    pub fn new(method: M) -> Self {
        Self {
            method,
            oneway: false,
            more: false,
            upgrade: false,
            #[cfg(feature = "std")]
            return_fds: false,
        }
    }

    /// Set the oneway flag.
    pub fn set_oneway(mut self, oneway: bool) -> Self {
        self.oneway = oneway;
        self
    }

    /// Set the more flag.
    pub fn set_more(mut self, more: bool) -> Self {
        self.more = more;
        self
    }

    /// Set the upgrade flag.
    pub fn set_upgrade(mut self, upgrade: bool) -> Self {
        self.upgrade = upgrade;
        self
    }

    /// Set whether the replies to the call can come with file descriptors, which the client then
    /// receives (see [`Call::return_fds`]).
    #[cfg(feature = "std")]
    pub fn set_return_fds(mut self, return_fds: bool) -> Self {
        self.return_fds = return_fds;
        self
    }

    /// The method call name and parameters.
    pub fn method(&self) -> &M {
        &self.method
    }

    /// If the method call doesn't want a reply.
    pub fn oneway(&self) -> bool {
        self.oneway
    }

    /// If the method call is requesting more replies.
    pub fn more(&self) -> bool {
        self.more
    }

    /// If the method call is requesting an upgrade to a different protocol.
    ///
    /// The service confirms the upgrade by replying with a single successful reply, after which
    /// neither side speaks Varlink on the connection anymore. An error reply refuses the upgrade.
    ///
    /// The file descriptors that the service sends after its reply are part of the new protocol, so
    /// [`Connection::call_method`] reads from the socket with room for them while it receives the
    /// reply to such a call, and leaves them for the read half of the socket to return, with the
    /// data that they came with (see [`ReadConnection::into_read_half`]).
    ///
    /// [`Connection::call_method`]: crate::Connection::call_method
    /// [`ReadConnection::into_read_half`]: crate::connection::ReadConnection::into_read_half
    pub fn upgrade(&self) -> bool {
        self.upgrade
    }

    /// If the replies to the method call can come with file descriptors, which the client then
    /// receives.
    ///
    /// The Varlink specification has clients receive file descriptors only for the methods that
    /// return them, so a connection receives none by default (see
    /// [`ReadConnection::set_receive_fds`]). [`Connection::call_method`] and the chains of calls
    /// (see [`Chain::send`]) hand out those of the replies to a call that sets this, and to any
    /// call if the connection receives them. The other receives, such as
    /// [`ReadConnection::receive_reply`], can't tell which call a reply is to, so they hand them
    /// out only if the connection receives them, and close them otherwise: set the connection to
    /// receive them, with `conn.read_mut().set_receive_fds(true)`, before you receive the replies
    /// to such a call yourself, as you do those after the first to a call with `more`, which
    /// `call_method` doesn't receive. If you send such a call before you've received the replies
    /// to the calls sent before it, set the connection to receive them before you receive the
    /// first of those replies: receiving a reply can read the replies after it from the socket
    /// too, whose file descriptors are closed then unless the connection receives them.
    ///
    /// This isn't part of the call that is sent, so it's always `false` for a call that was
    /// received.
    ///
    /// [`ReadConnection::set_receive_fds`]: crate::connection::ReadConnection::set_receive_fds
    /// [`ReadConnection::receive_reply`]: crate::connection::ReadConnection::receive_reply
    /// [`Connection::call_method`]: crate::Connection::call_method
    /// [`Chain::send`]: crate::connection::Chain::send
    #[cfg(feature = "std")]
    pub fn return_fds(&self) -> bool {
        self.return_fds
    }

    /// Whether the call sets more than one of the flags that exclude each other.
    fn has_conflicting_flags(&self) -> bool {
        [self.oneway, self.more, self.upgrade]
            .iter()
            .filter(|flag| **flag)
            .count()
            > 1
    }
}

impl<M> From<M> for Call<M> {
    fn from(method: M) -> Self {
        Self::new(method)
    }
}

/// Whether the call that `json` holds has a `method`, as a service would read it.
pub(crate) fn has_method(json: &[u8]) -> bool {
    serde_json::from_slice::<Call<IgnoredAny>>(json).is_ok()
}

/// The error of a call without a `method`, which isn't sent.
pub(crate) const NO_METHOD: &str = "the type of the method must serialize as an object with \
    `method` and `parameters`, as an enum with `#[serde(tag = \"method\", content = \
    \"parameters\")]` does";

/// The error of a call with conflicting flags, which is neither sent nor received.
const CONFLICTING_FLAGS: &str = "a call may set at most one of `oneway`, `more` and `upgrade`";
