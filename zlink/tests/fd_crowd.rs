//! Test that clients that take their time to read their replies get all of them, even if there's no
//! room for the file descriptors of all these replies at once. The server handles the next call
//! only once other clients have read theirs.
//!
//! The test lowers the limit on the file descriptors that the process can open, so it has a binary
//! of its own.

#![cfg(feature = "service")]

mod fd_limit;
mod server_utils;

use std::{error::Error, fs::File, os::fd::OwnedFd, path::Path};

use fd_limit::{lowest_free_fd, set_fd_limit};
use futures_util::future::try_join_all;
use serde::Serialize;
use server_utils::{QUIET, with_server};
use tokio::time::sleep;
use zlink::{Call, MultiServer, Server};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix;
#[cfg(feature = "tokio")]
use zlink::tokio::unix;
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix;

#[test_log::test(tokio::test)]
async fn clients_that_read_late_get_all_their_replies() -> Result<(), Box<dyn Error>> {
    // The clients are of a single user, so they can leave 144 file descriptors unread. Two replies
    // take up more than a third of that. The server then waits before it handles the next call.
    set_fd_limit(lowest_free_fd().max(256));
    let dir = tempfile::tempdir()?;

    let path = dir.path().join("server.sock");
    let server = Server::new(unix::bind(&path)?, FilesService(Files));
    with_server(server.run(), run_clients(&path)).await?;

    let path = dir.path().join("multi-server.sock");
    let server = MultiServer::new(unix::bind(&path)?, |_| FilesService(Files));
    with_server(server.run(), run_clients(&path)).await
}

/// Run clients that make their calls at the same time, and wait a moment before they read a reply.
async fn run_clients(path: &Path) -> Result<(), Box<dyn Error>> {
    let mut clients = Vec::new();
    for _ in 0..NUM_CLIENTS {
        let mut client = unix::connect(path).await?;
        client.read_mut().set_receive_fds(true);
        clients.push(client);
    }
    let open = Call::new(Methods::Open);
    try_join_all(clients.iter_mut().map(async |client| {
        for _ in 0..NUM_CALLS {
            client.send_call(&open, vec![]).await?;
            sleep(QUIET).await;
            let (_, fds) = client.receive_reply::<(), ()>().await?;
            assert_eq!(fds.len(), NUM_FDS);
        }

        Ok::<_, zlink::Error>(())
    }))
    .await?;

    Ok(())
}

const NUM_CLIENTS: usize = 10;
/// The number of calls that each client makes.
const NUM_CALLS: usize = 2;
/// The number of file descriptors of each reply.
const NUM_FDS: usize = 40;

#[derive(zlink::Service)]
struct FilesService(Files);

struct Files;

#[zlink::interface("org.example.files")]
impl Files {
    #[zlink(return_fds)]
    async fn open(&self) -> ((), Vec<OwnedFd>) {
        let files = (0..NUM_FDS).map(|_| File::open("/dev/null").unwrap().into());

        ((), files.collect())
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "method")]
enum Methods {
    #[serde(rename = "org.example.files.Open")]
    Open,
}
