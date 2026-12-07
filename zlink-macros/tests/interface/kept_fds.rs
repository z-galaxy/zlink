//! Tests for file descriptors that a service sends and keeps, borrowed from its interfaces or their
//! state, or shared with them, and for ones that a client sends and keeps, borrowed.

use futures_util::{Stream, StreamExt, stream};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    net::Shutdown,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    pin::pin,
    sync::Arc,
};
use zlink::{
    Fd, Reply, Server, introspect,
    tokio::unix::{bind, connect},
};

#[test_log::test(tokio::test(flavor = "multi_thread"))]
async fn kept_fds() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket_path = dir.path().join("test.sock");

    // The service keeps one end of each pair, and the client checks that the file descriptors it
    // receives are of those ends by writing through them to the other ends.
    let (own, own_peer) = UnixStream::pair()?;
    let (kept, kept_peer) = UnixStream::pair()?;
    let (shared, shared_peer) = UnixStream::pair()?;
    let service = KeeperService {
        sockets: Sockets { kept },
        keeper: Keeper {
            own,
            shared: Arc::new(shared),
        },
    };
    let peers = Peers {
        own: own_peer,
        kept: kept_peer,
        shared: shared_peer,
    };

    let server = Server::new(bind(&socket_path)?, service);
    tokio::select! {
        res = server.run() => res?,
        res = run_client(&socket_path, peers) => res?,
    }

    Ok(())
}

async fn run_client(
    socket_path: &Path,
    mut peers: Peers,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut conn = connect(socket_path).await?;

    // The service sends the socket of the interface again, as it keeps it.
    for _ in 0..2 {
        let (handle, fds) = conn.own().await?;
        assert_eq!(handle, Ok(Handle { fd_index: 0 }));
        let [own] = only(fds);
        check_socket(own, &mut peers.own)?;
    }

    // Borrowed and shared sockets go together.
    let (handles, fds) = conn.all(false).await?;
    assert_eq!(
        handles,
        Ok(Handles {
            own: 0,
            kept: 1,
            shared: 2,
        })
    );
    let [own, kept, shared] = only(fds);
    check_socket(own, &mut peers.own)?;
    check_socket(kept, &mut peers.kept)?;
    check_socket(shared, &mut peers.shared)?;

    // So does an error.
    let (handles, fds) = conn.all(true).await?;
    assert_eq!(handles, Err(KeeperError::Failed { fd_index: 0 }));
    let [kept] = only(fds);
    check_socket(kept, &mut peers.kept)?;

    // The replies that a stream yields share the socket with the service.
    {
        let mut replies = pin!(conn.shared().await?);
        let mut count = 0;
        while let Some(reply) = replies.next().await {
            let (handle, fds) = reply?;
            assert_eq!(handle, Ok(Handle { fd_index: 0 }));
            let [shared] = only(fds);
            check_socket(shared, &mut peers.shared)?;
            count += 1;
        }
        assert_eq!(count, 2);
    }

    // The client sends a socket it keeps, borrowed, and the service reads what its peer wrote.
    let (socket, mut peer) = UnixStream::pair()?;
    peer.write_all(b"borrowed")?;
    peer.shutdown(Shutdown::Write)?;
    let contents = conn.receive([socket.as_fd()]).await?;
    assert_eq!(
        contents,
        Ok(Contents {
            contents: "borrowed".into(),
        })
    );
    check_socket(socket.into(), &mut peer)?;

    Ok(())
}

/// The other ends of the sockets that the service keeps.
struct Peers {
    own: UnixStream,
    kept: UnixStream,
    shared: UnixStream,
}

/// The `N` file descriptors of a reply, which has to have no more and no fewer.
fn only<const N: usize>(fds: Vec<OwnedFd>) -> [OwnedFd; N] {
    <[OwnedFd; N]>::try_from(fds).unwrap()
}

/// Check that `fd` is of a socket connected to `peer` by writing through it.
fn check_socket(fd: OwnedFd, peer: &mut UnixStream) -> std::io::Result<()> {
    UnixStream::from(fd).write_all(b"ping")?;
    let mut buf = [0; 4];
    peer.read_exact(&mut buf)?;
    assert_eq!(&buf, b"ping");

    Ok(())
}

/// A service that sends sockets it keeps.
#[derive(zlink::Service)]
struct KeeperService {
    #[zlink(state)]
    sockets: Sockets,
    keeper: Keeper,
}

/// The state of the service, with a socket.
struct Sockets {
    kept: UnixStream,
}

/// The interface, with a socket of its own and one that it shares.
struct Keeper {
    own: UnixStream,
    shared: Arc<UnixStream>,
}

#[zlink::interface("org.example.keeper")]
impl Keeper {
    /// The socket of the interface, borrowed.
    #[zlink(return_fds)]
    async fn own(&self) -> (Handle, [BorrowedFd<'_>; 1]) {
        (Handle { fd_index: 0 }, [self.own.as_fd()])
    }

    /// The socket of the interface and the one of the state, borrowed, and the shared one. With
    /// `fail`, an error with the socket of the state.
    #[zlink(return_fds)]
    async fn all<'a>(
        &'a self,
        fail: bool,
        #[zlink(state)] sockets: &'a Sockets,
    ) -> (Result<Handles, KeeperError>, Vec<Fd<'a>>) {
        if fail {
            return (
                Err(KeeperError::Failed { fd_index: 0 }),
                vec![sockets.kept.as_fd().into()],
            );
        }

        let handles = Handles {
            own: 0,
            kept: 1,
            shared: 2,
        };
        let fds = vec![
            self.own.as_fd().into(),
            sockets.kept.as_fd().into(),
            Arc::clone(&self.shared).into(),
        ];

        (Ok(handles), fds)
    }

    /// The shared socket, in a reply or, with `more`, in each of two.
    #[zlink(more, return_fds)]
    async fn shared(
        &self,
        more: bool,
    ) -> impl Stream<Item = (Reply<Handle>, Vec<Arc<UnixStream>>)> + Unpin {
        // The stream can't borrow from the interface, but it can share the socket.
        let shared = Arc::clone(&self.shared);
        let count = if more { 2 } else { 1 };

        stream::iter((1..=count).map(move |i| {
            let reply = Reply::new(Some(Handle { fd_index: 0 })).set_continues(Some(i < count));

            (reply, vec![Arc::clone(&shared)])
        }))
    }

    /// What the peer of the socket that comes along wrote to it.
    async fn receive(&self, #[zlink(fds)] fds: Vec<OwnedFd>) -> Result<Contents, KeeperError> {
        let Some(fd) = fds.into_iter().next() else {
            return Err(KeeperError::NoSocket);
        };
        let mut contents = String::new();
        UnixStream::from(fd).read_to_string(&mut contents).unwrap();

        Ok(Contents { contents })
    }
}

#[zlink::proxy("org.example.keeper")]
trait KeeperProxy {
    #[zlink(return_fds)]
    async fn own(&mut self) -> zlink::Result<(Result<Handle, KeeperError>, Vec<OwnedFd>)>;

    #[zlink(return_fds)]
    async fn all(
        &mut self,
        fail: bool,
    ) -> zlink::Result<(Result<Handles, KeeperError>, Vec<OwnedFd>)>;

    #[zlink(more, return_fds)]
    async fn shared(
        &mut self,
    ) -> zlink::Result<impl Stream<Item = zlink::Result<(Result<Handle, KeeperError>, Vec<OwnedFd>)>>>;

    async fn receive(
        &mut self,
        #[zlink(fds)] fds: [BorrowedFd<'_>; 1],
    ) -> zlink::Result<Result<Contents, KeeperError>>;
}

/// A socket, as its index in the file descriptors of the reply.
#[derive(Debug, Serialize, Deserialize, PartialEq, introspect::Type)]
struct Handle {
    fd_index: u32,
}

/// The sockets, as their indexes in the file descriptors of the reply.
#[derive(Debug, Serialize, Deserialize, PartialEq, introspect::Type)]
struct Handles {
    own: u32,
    kept: u32,
    shared: u32,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, introspect::Type)]
struct Contents {
    contents: String,
}

#[derive(Debug, PartialEq, zlink::ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.example.keeper")]
enum KeeperError {
    /// Failed, with the socket of the state at `fd_index`.
    Failed { fd_index: u32 },
    /// No socket came along with the call.
    NoSocket,
}
