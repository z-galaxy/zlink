//! Test that clients can't use up the file descriptors of a service by sending it too many. On
//! macOS, they also can't do it by getting too many sockets from it. The server closes the
//! connections that go over the limit, and goes on to serve the others.
//!
//! The test lowers the limit on the file descriptors that the process can open, so it has a binary
//! of its own.

#![cfg(all(feature = "service", feature = "proxy"))]

mod fd_limit;
mod server_utils;

use std::{
    error::Error,
    fs::File,
    future::pending,
    io::{ErrorKind, Read},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    sync::Arc,
};

use fd_limit::{lowest_free_fd, set_fd_limit};
use futures_util::{Stream, stream};
use serde::{Deserialize, Serialize};
use server_utils::{QUIET, with_server};
use tokio::{task::yield_now, time::sleep};
use zlink::{
    MultiServer, Reply, Server,
    connection::socket::{ReadHalf, Socket},
    introspect, proxy,
    service::{TakeOver, Upgraded},
    unix_utils,
};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix;
#[cfg(feature = "tokio")]
use zlink::tokio::unix;
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix;

#[test_log::test(tokio::test)]
async fn clients_cant_use_up_the_fds_of_a_service() -> Result<(), Box<dyn Error>> {
    // The clients can take up less than three quarters of the limit. The rest is for the file
    // descriptors that the process has open already, the ends of the connections that the clients
    // have, and a few more.
    let limit = 4 * (lowest_free_fd() + 48);
    // The clients are of a single user, so the server keeps a quarter of its room for others.
    let room = (limit * 3 / 4) as usize;
    let room = room - room / 4;
    set_fd_limit(limit);
    let dir = tempfile::tempdir()?;

    let path = dir.path().join("server.sock");
    let server = Server::new(unix::bind(&path)?, FilesService(Files));
    with_server(server.run(), run_clients(&path, room)).await?;

    let path = dir.path().join("multi-server.sock");
    let server = MultiServer::new(unix::bind(&path)?, |_| FilesService(Files));
    let clients = async {
        run_clients(&path, room).await?;

        // This server runs the methods of several clients at the same time. Each of them keeps its
        // file descriptors open.
        let call = "{\"method\":\"org.example.files.KeepWaiting\"}\0";
        flood(&path, call, room).await
    };
    with_server(server.run(), clients).await
}

/// Run clients of a server that has `room` for that many file descriptors.
async fn run_clients(path: &Path, room: usize) -> Result<(), Box<dyn Error>> {
    // The file descriptors come with the start of a call. These clients never send the rest of it.
    flood(path, "{\"method\":", room).await?;
    // The stream of replies keeps them open.
    let call = "{\"method\":\"org.example.files.Watch\",\"more\":true}\0";
    flood(path, call, room).await?;
    // What serves the upgraded connection keeps them open.
    let call = "{\"method\":\"org.example.files.Upgrade\",\"upgrade\":true}\0";
    flood(path, call, room).await?;

    // A method that is done with its file descriptors makes room for those of the next call.
    let mut client = connect_alone(path, room).await?;
    for num_fds in [room - FDS_PER_CONNECTION, room - FDS_PER_CONNECTION, 1] {
        assert_eq!(count(&mut client, num_fds).await?, num_fds);
    }
    assert!(
        count(&mut client, room - FDS_PER_CONNECTION + 1)
            .await
            .is_err()
    );

    // The file descriptors of a call make room for that of its reply, too. On macOS, the server
    // keeps the sockets that it sends open until the connection ends.
    {
        let mut client = connect_alone(path, room).await?;
        let socket = Arc::new(UnixStream::pair()?.0);
        client
            .last(vec![socket.clone(); room - FDS_PER_CONNECTION])
            .await?;
        let mut num_sent = 1;
        while num_sent < 2 * room && client.last(vec![socket.clone()]).await.is_ok() {
            num_sent += 1;
        }
        let expected = if cfg!(target_os = "macos") {
            room - FDS_PER_CONNECTION
        } else {
            2 * room
        };
        assert_eq!(num_sent, expected);
    }
    connect_alone(path, room).await?;

    Ok(())
}

/// Have many clients send `call` along with file descriptors. The server has `room` for some of
/// them. Check that it serves those, and closes the connections of the others.
async fn flood(path: &Path, call: &str, room: usize) -> Result<(), Box<dyn Error>> {
    let mut served = connect_alone(path, room).await?;
    let file = File::open("/dev/null")?;
    let mut clients = Vec::new();
    for _ in 0..NUM_CLIENTS {
        let client = UnixStream::connect(path)?;
        unix_utils::sendmsg(
            &client,
            call.as_bytes(),
            &[file.as_fd(); NUM_FDS],
            #[cfg(target_os = "linux")]
            None,
        )?;
        clients.push(client);
        yield_now().await;
    }

    let num_served = (room - FDS_PER_CONNECTION) / (FDS_PER_CONNECTION + NUM_FDS);
    let num_open = || clients.iter().filter(|client| is_open(client)).count();
    while num_open() > num_served {
        sleep(QUIET).await;
    }
    assert_eq!(count(&mut served, 0).await?, 0);
    assert_eq!(num_open(), num_served);

    Ok(())
}

/// Connect a client that can send as many file descriptors as the server has `room` for.
async fn connect_alone(path: &Path, room: usize) -> zlink::Result<unix::Connection> {
    let num_fds = room - FDS_PER_CONNECTION;
    loop {
        let mut client = unix::connect(path).await?;
        if count(&mut client, num_fds)
            .await
            .is_ok_and(|count| count == num_fds)
        {
            return Ok(client);
        }
        // The server has yet to find out that the clients before left.
        sleep(QUIET).await;
    }
}

/// Send file descriptors over `client`. The output is the number of them that the service got.
async fn count(client: &mut unix::Connection, num_fds: usize) -> zlink::Result<usize> {
    let file = Arc::new(File::open("/dev/null")?);

    Ok(client.count(vec![file; num_fds]).await?.count)
}

/// Whether the server still serves `client`, rather than having closed its connection.
fn is_open(mut client: &UnixStream) -> bool {
    client.set_nonblocking(true).unwrap();
    loop {
        match client.read(&mut [0; 256]) {
            Ok(0) => return false,
            // A reply, such as the one that confirms an upgrade.
            Ok(_) => (),
            Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
            // The server closed the connection before it read all that the client sent.
            Err(e) if e.kind() == ErrorKind::ConnectionReset => return false,
            Err(e) => panic!("failed to read from the server: {e}"),
        }
    }
}

/// The number of clients that flood a server at once. The server has room for only some of them.
const NUM_CLIENTS: usize = 20;
/// The number of file descriptors that each of them sends.
const NUM_FDS: usize = 10;
/// The number of file descriptors that a connection itself counts as.
const FDS_PER_CONNECTION: usize = 2;

#[derive(zlink::Service)]
struct FilesService(Files);

struct Files;

#[zlink::interface("org.example.files")]
impl Files {
    /// Count the files, and close them right away.
    async fn count(&self, #[zlink(fds)] files: Vec<OwnedFd>) -> Counted {
        Counted { count: files.len() }
    }

    /// The last one of the files. This closes the others.
    #[zlink(return_fds)]
    async fn last(&self, #[zlink(fds)] files: Vec<OwnedFd>) -> ((), Option<OwnedFd>) {
        ((), files.into_iter().next_back())
    }

    /// Keep the files open while the method never returns.
    async fn keep_waiting(&self, #[zlink(fds)] _files: Vec<OwnedFd>) {
        pending().await
    }

    /// Stream replies that never come, and keep the files open meanwhile.
    #[zlink(more)]
    async fn watch(
        &self,
        _more: bool,
        #[zlink(fds)] files: Vec<OwnedFd>,
    ) -> impl Stream<Item = Reply<()>> + Unpin + use<> {
        Box::pin(stream::once(async move {
            let _files = files;

            pending().await
        }))
    }

    /// Upgrade the connection to a protocol that keeps the files open until the client leaves.
    #[zlink(upgrade)]
    async fn upgrade(&self, #[zlink(fds)] files: Vec<OwnedFd>) -> ((), Kept) {
        ((), Kept(files))
    }
}

struct Kept(Vec<OwnedFd>);

impl<Sock> TakeOver<Sock> for Kept
where
    Sock: Socket,
{
    async fn take_over(self, socket: Upgraded<Sock>) {
        let Self(_files) = self;
        let (mut read, _write) = socket.split();
        // The client sends nothing more, so this waits for it to leave.
        let _ = read.read(&mut [0]).await;
    }
}

#[proxy("org.example.files")]
trait FilesProxy {
    async fn count(&mut self, #[zlink(fds)] files: Vec<Arc<File>>) -> zlink::Result<Counted>;

    #[zlink(return_fds)]
    async fn last(
        &mut self,
        #[zlink(fds)] files: Vec<Arc<UnixStream>>,
    ) -> zlink::Result<((), Vec<OwnedFd>)>;
}

#[derive(Debug, Serialize, Deserialize, introspect::Type)]
struct Counted {
    count: usize,
}
