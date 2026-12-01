//! What a service knows of the peer whose method call it handles.

use core::fmt::{self, Debug};
#[cfg(not(feature = "std"))]
use core::marker::PhantomData;

#[cfg(feature = "std")]
use std::sync::Arc;

#[cfg(feature = "std")]
use super::Credentials;
#[cfg(all(feature = "std", target_os = "linux"))]
use super::PassedCredentials;
#[cfg(feature = "std")]
use super::socket::FetchPeerCredentials;
use super::{Socket, WriteConnection, read_connection::Sender};
use crate::{Call, Result};

/// What a service knows of the peer whose method call it handles.
///
/// A server gives it to the service along with each method call (see
/// [`Service::handle`](crate::Service::handle)), and an interface method gets it through a
/// `#[zlink(peer)]` parameter. It tells which connection the call came over and who is at its
/// other end, but it doesn't give the connection itself: a service neither reads nor writes
/// messages while it handles a call, as the server writes its reply and reads the next call once
/// it's done.
pub struct PeerInfo<'c, S>
where
    S: Socket,
{
    id: usize,
    #[cfg(feature = "std")]
    socket: &'c S::ReadHalf,
    /// The credentials of the peer, once they're known.
    #[cfg(feature = "std")]
    credentials: Option<&'c Arc<Credentials>>,
    /// Where the connection keeps the credentials of the peer, while they aren't known.
    #[cfg(feature = "std")]
    cache: Option<&'c mut Option<Arc<Credentials>>>,
    #[cfg(all(feature = "std", target_os = "linux"))]
    passed_credentials: Option<&'c Arc<PassedCredentials>>,
    #[cfg(not(feature = "std"))]
    socket: PhantomData<&'c S>,
}

impl<'c, S> PeerInfo<'c, S>
where
    S: Socket,
{
    /// The ID of the connection that the call came over, as [`Connection::id`] gives it.
    ///
    /// [`Connection::id`]: super::Connection::id
    pub fn connection_id(&self) -> usize {
        self.id
    }

    /// The credentials of the peer.
    ///
    /// They're fetched from the socket on the first call, and kept for the connection, as
    /// [`Connection::peer_credentials`] does, with which they're shared. They're borrowed from the
    /// connection rather than from `self`, so the peer can be used while they're held.
    ///
    /// [`Connection::peer_credentials`]: super::Connection::peer_credentials
    #[cfg(feature = "std")]
    pub async fn credentials(&mut self) -> std::io::Result<&'c Arc<Credentials>>
    where
        S::ReadHalf: FetchPeerCredentials,
    {
        if let Some(credentials) = self.credentials {
            return Ok(credentials);
        }
        let fetched = self.socket.fetch_peer_credentials().await?;
        // The cache is kept for as long as the credentials aren't known, which they are from here.
        let cache = self.cache.take().expect("the cache of unknown credentials");
        let credentials = &*cache.insert(Arc::new(fetched));
        self.credentials = Some(credentials);

        Ok(credentials)
    }

    /// The credentials that the peer passed over the socket with the latest message, the call
    /// among them (if any).
    ///
    /// See [`Connection::received_credentials`](super::Connection::received_credentials).
    #[cfg(all(feature = "std", target_os = "linux"))]
    pub fn passed_credentials(&self) -> Option<&'c Arc<PassedCredentials>>
    where
        S::ReadHalf: super::socket::UnixSocket,
    {
        self.passed_credentials
    }
}

impl<S> Debug for PeerInfo<'_, S>
where
    S: Socket,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeerInfo")
            .field("connection_id", &self.id)
            .finish_non_exhaustive()
    }
}

impl<'c, S> super::Connection<S>
where
    S: Socket,
{
    /// What is known of the peer at the other end of the connection.
    ///
    /// The server gives a service this, of the connection that a call came over, along with the
    /// call (see [`Service::handle`](crate::Service::handle)). This lets code that hands calls to
    /// a service itself, such as a test, do the same.
    pub fn peer_info(&'c mut self) -> PeerInfo<'c, S> {
        let Self {
            read,
            #[cfg(feature = "std")]
            credentials,
            ..
        } = self;
        let sender = read.sender();

        PeerInfo::new(
            sender,
            #[cfg(feature = "std")]
            credentials,
        )
    }

    /// Receive a method call to handle, along with the peer to hand the service, which only knows
    /// of it, and the write half to enqueue the reply on.
    ///
    /// The call borrows the read buffer, which nothing reads into until the call is dropped.
    pub(crate) async fn receive_call_to_handle<Method>(
        &'c mut self,
    ) -> Result<Received<'c, S, Method>>
    where
        Method: serde::Deserialize<'c> + Debug,
    {
        self.read.fill().await?;
        // Nothing is read until the call is handled, so the file descriptors held for writes can be
        // let go of now, as `Connection::enqueue` does.
        #[cfg(all(feature = "std", target_os = "macos"))]
        self.drain_held_fds();
        let Self {
            read,
            write,
            #[cfg(feature = "std")]
            credentials,
        } = self;
        let (call, sender) = read.take_call::<Method>()?;
        #[cfg(feature = "std")]
        let (call, fds) = call;
        let peer = PeerInfo::new(
            sender,
            #[cfg(feature = "std")]
            credentials,
        );

        Ok(Received {
            call,
            #[cfg(feature = "std")]
            fds,
            peer,
            write,
        })
    }
}

/// A method call that a server received to handle, with what the server handles it with: the
/// peer for the service, and the write half of the connection for the reply.
pub(crate) struct Received<'c, S, Method>
where
    S: Socket,
{
    pub(crate) call: Call<Method>,
    #[cfg(feature = "std")]
    pub(crate) fds: alloc::vec::Vec<std::os::fd::OwnedFd>,
    pub(crate) peer: PeerInfo<'c, S>,
    pub(crate) write: &'c mut WriteConnection<S::WriteHalf>,
}

impl<'c, S> PeerInfo<'c, S>
where
    S: Socket,
{
    /// The peer that sent the latest message read off a connection, along with `cache`, where the
    /// connection keeps the credentials of the peer.
    fn new(
        sender: Sender<'c, S::ReadHalf>,
        #[cfg(feature = "std")] cache: &'c mut Option<Arc<Credentials>>,
    ) -> Self {
        #[cfg(feature = "std")]
        let (credentials, cache) = match cache {
            None => (None, Some(cache)),
            Some(_) => {
                let cache: &'c Option<_> = cache;

                (cache.as_ref(), None)
            }
        };
        #[cfg(not(feature = "std"))]
        let _ = sender.socket;

        Self {
            id: sender.id,
            #[cfg(feature = "std")]
            socket: sender.socket,
            #[cfg(feature = "std")]
            credentials,
            #[cfg(feature = "std")]
            cache,
            #[cfg(all(feature = "std", target_os = "linux"))]
            passed_credentials: sender.credentials,
            #[cfg(not(feature = "std"))]
            socket: PhantomData,
        }
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use std::sync::Arc;

    use crate::{Connection, test_utils::mock_socket::MockSocket};

    #[tokio::test]
    async fn credentials_are_fetched_once_and_kept_for_the_connection() {
        let mut conn = Connection::new(MockSocket::with_responses(&[]));
        let fetched = {
            let mut peer = conn.peer_info();
            let credentials = peer.credentials().await.unwrap();
            // The credentials borrow the connection rather than the peer, which is still usable.
            let again = peer.credentials().await.unwrap();
            assert!(Arc::ptr_eq(credentials, again));

            credentials.clone()
        };

        // The connection keeps them, and so does a peer made of it afterwards, whose credentials
        // outlive it.
        assert!(Arc::ptr_eq(
            &fetched,
            conn.peer_credentials().await.unwrap()
        ));
        let kept = conn.peer_info().credentials().await.unwrap();
        assert!(Arc::ptr_eq(&fetched, kept));
    }
}
