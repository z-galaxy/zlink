//! Test that a server sends a client no further reply until the client has read the file
//! descriptors of the last one, and that it serves the other clients meanwhile. Linux limits how
//! many file descriptors can be unread. A client that leaves some unread doesn't keep the server
//! from ending.

#![cfg(all(target_os = "linux", feature = "service"))]

mod server_utils;

use std::{
    cell::Cell,
    error::Error,
    fs::File,
    io::{self, Read, Write},
    net::Shutdown,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    rc::Rc,
    sync::mpsc,
    thread,
    time::Duration,
};

use futures_util::stream;
use serde::{Deserialize, Serialize};
use server_utils::{QUIET, with_server};
use tokio::{
    net,
    time::{sleep, timeout},
};
use zlink::{Call, MultiServer, ReadyListener, Reply, Server, introspect};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::{
    block_on,
    unix::{Connection, Stream, bind, connect},
};
#[cfg(feature = "tokio")]
use zlink::tokio::{
    block_on,
    unix::{Connection, Stream, bind, connect},
};
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::{
    block_on,
    unix::{Connection, bind, connect},
};
// The shared flavour of zruntime's, as a std socket becomes a stream of either.
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
type Stream = zlink::zruntime::unix::Stream;

#[test_log::test(tokio::test)]
async fn next_reply_waits_until_the_fds_are_read() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;

    let path = dir.path().join("server.sock");
    let server = Server::new(bind(&path)?, FilesService(Files::default()));
    with_server(server.run(), run_clients(&path)).await?;

    let path = dir.path().join("multi-server.sock");
    let files = Files::default();
    let server = MultiServer::new(bind(&path)?, move |_| FilesService(files.clone()));
    with_server(server.run(), run_clients(&path)).await
}

/// A server ends once its only client has left. That goes for a client that shuts the connection
/// down before it reads its reply, too.
#[test_log::test(tokio::test)]
async fn server_ends_after_its_client_left() {
    for reads in [false, true] {
        ends_after_its_client_left(
            |listener| Server::new(listener, FilesService(Files::default())).run(),
            reads,
        )
        .await;
        ends_after_its_client_left(
            |listener| MultiServer::new(listener, |_| FilesService(Files::default())).run(),
            reads,
        )
        .await;
    }
}

/// Check that a server ends after its client shut the connection down, and then closed it. In
/// between, the client reads its reply if `reads` is set.
///
/// `run` runs the server with a listener that has only that client.
async fn ends_after_its_client_left<Running>(run: fn(ReadyListener<Stream>) -> Running, reads: bool)
where
    Running: Future<Output = zlink::Result<()>> + 'static,
{
    let (ours, client) = UnixStream::pair().unwrap();
    // The server has a thread of its own. If it keeps that busy for ever, we can still give up.
    let (ended, has_ended) = mpsc::channel();
    thread::spawn(move || {
        let result = block_on(async { run(ReadyListener::new(Stream::try_from(ours)?)).await });
        ended.send(result).unwrap();
    });
    shut_down_after_a_call(client, reads).await.unwrap();

    let result = has_ended.recv_timeout(Duration::from_secs(10));
    result.expect("the server goes on").unwrap();
}

/// Make a call, and shut the connection down once the reply is there. The connection is closed at
/// the end.
async fn shut_down_after_a_call(mut client: UnixStream, reads: bool) -> io::Result<()> {
    client.write_all(b"{\"method\":\"org.example.files.Open\"}\0")?;
    // Wait for the reply, but leave it unread. The server then waits for us to read it.
    client.set_nonblocking(true)?;
    let client = net::UnixStream::from_std(client)?;
    timeout(Duration::from_secs(10), client.readable()).await??;
    let mut client = client.into_std()?;
    sleep(QUIET).await;
    client.shutdown(Shutdown::Both)?;
    sleep(QUIET).await;
    if reads {
        assert!(client.read(&mut [0; 256])? > 0);
        sleep(QUIET).await;
    }

    Ok(())
}

async fn run_clients(path: &Path) -> Result<(), Box<dyn Error>> {
    let open = Call::new(Methods::Open);
    let watch = Call::new(Methods::Watch).set_more(true);
    let mut other = connect(path).await?;
    other.read_mut().set_receive_fds(true);
    // The slow client gets two replies either way.
    for calls in [&[&open, &open][..], &[&watch]] {
        let num_before = count(&mut other).await?;
        let mut slow = connect(path).await?;
        slow.read_mut().set_receive_fds(true);
        for call in calls {
            slow.send_call(call, vec![]).await?;
        }
        while count(&mut other).await? == num_before {
            sleep(QUIET).await;
        }

        // The service has made the first reply. The slow client doesn't read it for now, and the
        // other client gets the next ones.
        for index in 2..=4 {
            other.send_call(&open, vec![]).await?;
            assert_eq!(receive(&mut other).await?, num_before + index);
        }
        assert_eq!(receive(&mut slow).await?, num_before + 1);
        assert_eq!(receive(&mut slow).await?, num_before + 5);
    }

    Ok(())
}

/// The number of files that the service has opened.
async fn count(client: &mut Connection) -> zlink::Result<u32> {
    client.send_call(&Call::new(Methods::Count), vec![]).await?;
    let (reply, _) = client.receive_reply::<Num, ()>().await?;

    Ok(reply.unwrap().into_parameters().unwrap().num)
}

/// Receive a reply with a file. The output is the number of files that the service had opened by
/// then.
async fn receive(client: &mut Connection) -> zlink::Result<u32> {
    let (reply, fds) = client.receive_reply::<Num, ()>().await?;
    assert_eq!(fds.len(), 1);

    Ok(reply.unwrap().into_parameters().unwrap().num)
}

#[derive(zlink::Service)]
struct FilesService(Files);

/// Opens files, and counts them.
#[derive(Clone, Default)]
struct Files {
    num_opened: Rc<Cell<u32>>,
}

#[zlink::interface("org.example.files")]
impl Files {
    #[zlink(return_fds)]
    async fn open(&self) -> (Num, Vec<OwnedFd>) {
        self.open_next()
    }

    /// Open one file after the other, without end.
    #[zlink(more, return_fds)]
    async fn watch(
        &self,
        _more: bool,
    ) -> impl futures_util::Stream<Item = (Reply<Num>, Vec<OwnedFd>)> + Unpin + use<> {
        let files = self.clone();

        stream::repeat_with(move || {
            let (num, fds) = files.open_next();

            (Reply::new(Some(num)).set_continues(Some(true)), fds)
        })
    }

    async fn count(&self) -> Num {
        let num = self.num_opened.get();

        Num { num }
    }
}

impl Files {
    fn open_next(&self) -> (Num, Vec<OwnedFd>) {
        let num = self.num_opened.get() + 1;
        self.num_opened.set(num);

        (Num { num }, vec![File::open("/dev/null").unwrap().into()])
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "method")]
enum Methods {
    #[serde(rename = "org.example.files.Open")]
    Open,
    #[serde(rename = "org.example.files.Watch")]
    Watch,
    #[serde(rename = "org.example.files.Count")]
    Count,
}

#[derive(Debug, Serialize, Deserialize, introspect::Type)]
struct Num {
    num: u32,
}
