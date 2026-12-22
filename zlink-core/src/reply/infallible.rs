//! The error type of methods that cannot fail.

use core::fmt::Debug;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// The error type of methods that cannot fail.
///
/// A wrapper around [`core::convert::Infallible`] that implements [`Serialize`] and
/// [`Deserialize`], so that it can be the error type where zlink requires either.
#[cfg_attr(
    feature = "server",
    doc = "",
    doc = "On the service side, it's the recommended choice for [`Service::ReplyError`] and \
           [`Service::ReplyStreamError`] when the corresponding methods cannot fail."
)]
#[cfg_attr(
    feature = "service",
    doc = "The [`interface`] macro also picks it for [`Service::ReplyStreamError`] when no \
           streaming method declares an error type. A method of an interface can have it as its \
           error type too: it implements [`introspect::ReplyError`], with no errors to list in the \
           description of the interface."
)]
///
/// On the client side, it can be the reply error type of calls that cannot fail, such as the one
/// that [`Chain::send`] takes for a chain of them. As deserializing it always fails, an error reply
/// to such a call is returned as an [`Error::VarlinkService`] or an [`Error::UnknownErrorReply`].
#[cfg_attr(
    feature = "proxy",
    doc = "It's the reply error type of the [`proxy`] methods that cannot fail, which return \
           `zlink::Result<ReplyType>`."
)]
///
/// It exists because of [serde-rs/serde#2740]: `core::convert::Infallible` implements neither of
/// the two traits in `serde`. This wrapper carries the missing impls. The inner
/// [`core::convert::Infallible`] cannot be constructed, so neither can this: its `Serialize` impl
/// is statically unreachable, and its `Deserialize` impl always fails.
///
/// Its inner value is public, so that the compiler knows that no `Infallible` can exist, in other
/// crates too, as it knows of `core::convert::Infallible`: a `Result` with it as the error type can
/// only be `Ok`, so `let Ok(reply) = result;` takes the reply out of one.
///
/// Once serde lands built-in impls for `Infallible`, this wrapper will be deprecated in favor of
/// `core::convert::Infallible`.
///
/// [`Chain::send`]: crate::connection::chain::Chain::send
/// [`Error::VarlinkService`]: crate::Error::VarlinkService
/// [`Error::UnknownErrorReply`]: crate::Error::UnknownErrorReply
/// [serde-rs/serde#2740]: https://github.com/serde-rs/serde/issues/2740
#[cfg_attr(
    feature = "server",
    doc = "[`Service::ReplyError`]: crate::service::Service::ReplyError",
    doc = "[`Service::ReplyStreamError`]: crate::service::Service::ReplyStreamError"
)]
#[cfg_attr(
    feature = "service",
    doc = "[`interface`]: macro@crate::interface",
    doc = "[`introspect::ReplyError`]: trait@crate::introspect::ReplyError"
)]
#[cfg_attr(feature = "proxy", doc = "[`proxy`]: macro@crate::proxy")]
#[derive(Debug)]
pub struct Infallible(pub core::convert::Infallible);

impl Serialize for Infallible {
    fn serialize<S>(&self, _serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        unreachable!("`Infallible` is uninhabited, so this method can never run")
    }
}

impl<'de> Deserialize<'de> for Infallible {
    fn deserialize<D>(_deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Err(de::Error::custom("cannot deserialize `Infallible`"))
    }
}

#[cfg(feature = "introspection")]
impl crate::introspect::ReplyError for Infallible {
    const VARIANTS: &'static [&'static crate::idl::Error<'static>] = &[];
}
