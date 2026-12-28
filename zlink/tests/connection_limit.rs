//! Test that the servers close the connections of further clients once they serve as many as the
//! limit on open file descriptors allows for, until others leave.
//!
//! The test lowers that limit, so it has a binary of its own.

#![cfg(all(feature = "service", feature = "proxy"))]

mod fd_limit;
mod server_utils;

use std::{
    error::Error,
    future::pending,
    net::Shutdown,
    os::{fd::AsFd, unix::net::UnixStream},
    path::Path,
    pin::pin,
    time::Duration,
};

use fd_limit::{lowest_free_fd, set_fd_limit};
use futures_util::{Stream, StreamExt, stream};
use server_utils::{QUIET, with_server};
use tokio::time::{sleep, timeout};
use zlink::{
    MultiServer, Reply, Server,
    connection::socket::Socket,
    proxy,
    service::{TakeOver, Upgraded},
};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix;
#[cfg(feature = "tokio")]
use zlink::tokio::unix;
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix;

#[test_log::test(tokio::test)]
async fn clients_beyond_the_limit_are_refused_until_others_leave() -> Result<(), Box<dyn Error>> {
    // The process has both ends of each connection open. On Linux, it also has a pidfd that comes
    // with the credentials of the client. All of these take less than 7/8 of the limit. The rest is
    // for the file descriptors that the process has open already, and a few more.
    let limit = 8 * (lowest_free_fd() + 8);
    // The clients are of a single user, so the server keeps a quarter of its room for others.
    let room = limit * 3 / 4;
    let num_served = (room - room / 4) / 2;
    set_fd_limit(limit);
    let dir = tempfile::tempdir()?;

    let path = dir.path().join("server.sock");
    let server = Server::new(unix::bind(&path)?, ExampleService(Example));
    with_server(server.run(), run_clients(&path, num_served)).await?;

    let path = dir.path().join("multi-server.sock");
    let server = MultiServer::new(unix::bind(&path)?, |_| ExampleService(Example));
    with_server(server.run(), run_clients(&path, num_served)).await
}

/// Run clients of a server that serves `num_served` of them at most.
async fn run_clients(path: &Path, num_served: libc::rlim_t) -> Result<(), Box<dyn Error>> {
    // Each client counts, also one whose connection was upgraded to another protocol, one whose
    // replies still stream, and one that stopped writing meanwhile.
    let mut upgraded = unix::connect(path).await?;
    upgraded.upgrade().await?;
    let mut watching = unix::connect(path).await?;
    let mut not_writing = unix::connect(path).await?;
    let mut clients = Vec::new();
    for _ in 3..num_served {
        clients.push(connect_served(path).await?);
    }
    {
        let mut replies = pin!(stream::select(
            watching.watch().await?,
            watch_and_stop_writing(&mut not_writing).await?,
        ));
        for _ in 0..3 {
            assert!(unix::connect(path).await?.ping().await.is_err());
        }
        // The server goes on serving the others.
        for client in &mut clients {
            client.ping().await?;
        }
        assert!(timeout(QUIET, replies.next()).await.is_err());
    }

    // Each client that leaves makes room for the next one, which the server never refuses.
    let mut leaving = clients;
    leaving.push(watching);
    let mut clients = Vec::new();
    while leaving.pop().is_some() {
        clients.push(connect_served(path).await?);
    }
    assert!(unix::connect(path).await?.ping().await.is_err());

    // Nothing tells the server that a client left which had stopped writing before. But it looks
    // for such clients again before it refuses another one, even if all of them had.
    for client in &mut clients {
        let _replies = watch_and_stop_writing(client).await?;
    }
    clients.push(not_writing);
    assert!(unix::connect(path).await?.ping().await.is_err());
    clients.clear();
    sleep(LOOK_INTERVAL).await;
    // Only the upgraded connection is left.
    for _ in 1..num_served {
        clients.push(connect_served(path).await?);
    }

    Ok(())
}

/// Connect a client, which the server has room for.
async fn connect_served(path: &Path) -> zlink::Result<unix::Connection> {
    let mut client = unix::connect(path).await?;
    client.ping().await?;

    Ok(client)
}

/// Have the server stream replies to `client`, which then stops writing.
async fn watch_and_stop_writing(
    client: &mut unix::Connection,
) -> Result<impl Stream<Item = zlink::Result<Result<(), ()>>>, Box<dyn Error>> {
    let socket = client
        .write_mut()
        .write_half()
        .as_fd()
        .try_clone_to_owned()?;
    let replies = client.watch().await?;
    UnixStream::from(socket).shutdown(Shutdown::Write)?;

    Ok(replies)
}

/// How long a server waits before it looks for the same client again.
const LOOK_INTERVAL: Duration = Duration::from_secs(1);

#[derive(zlink::Service)]
struct ExampleService(Example);

struct Example;

#[zlink::interface("org.example.ping")]
impl Example {
    async fn ping(&self) {}

    /// Stream replies that never come.
    #[zlink(more)]
    async fn watch(&self, _more: bool) -> impl Stream<Item = Reply<()>> + Unpin + use<> {
        stream::pending()
    }

    /// Upgrade the connection to a protocol in which neither side says anything.
    #[zlink(upgrade)]
    async fn upgrade(&self) -> ((), Silence) {
        ((), Silence)
    }
}

struct Silence;

impl<Sock> TakeOver<Sock> for Silence
where
    Sock: Socket,
{
    async fn take_over(self, _socket: Upgraded<Sock>) {
        pending().await
    }
}

#[proxy("org.example.ping")]
trait PingProxy {
    async fn ping(&mut self) -> zlink::Result<()>;
    #[zlink(more)]
    async fn watch(&mut self) -> zlink::Result<impl Stream<Item = zlink::Result<Result<(), ()>>>>;
    #[zlink(upgrade)]
    async fn upgrade(&mut self) -> zlink::Result<()>;
}
