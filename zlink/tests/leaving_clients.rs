//! Test that the servers stop streaming replies to a client once it leaves, and no sooner.

#![cfg(all(feature = "service", feature = "proxy"))]

mod server_utils;

use std::{
    error::Error,
    io::{self, Write},
    net::Shutdown,
    os::{fd::AsFd, unix::net::UnixStream},
    path::Path,
    pin::pin,
    rc::Rc,
    time::Duration,
};

use futures_util::{Stream, StreamExt, stream};
use server_utils::{QUIET, with_server};
use tokio::{
    sync::Notify,
    time::{sleep, timeout},
};
use zlink::{MultiServer, Reply, Server, proxy};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix::{bind, connect};
#[cfg(feature = "tokio")]
use zlink::tokio::unix::{bind, connect};
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix::{bind, connect};

#[test_log::test(tokio::test)]
async fn stream_ends_once_its_client_leaves() -> Result<(), Box<dyn Error>> {
    for last_act in [WAIT, SEND_CALL, STOP_WRITING] {
        with_servers(async |path, watch| {
            {
                let mut client = connect(path).await?;
                let socket = client
                    .write_mut()
                    .write_half()
                    .as_fd()
                    .try_clone_to_owned()?;
                let mut replies = pin!(client.watch().await?);
                watch.changed.notify_one();
                replies.next().await.unwrap()?.unwrap();
                last_act(socket.into())?;
            }

            // The server had no reply to send since then.
            watch.dropped.notified().await;
            // It handles no call of a client that left.
            assert!(timeout(QUIET, watch.pinged.notified()).await.is_err());

            Ok(())
        })
        .await?;
    }

    Ok(())
}

#[test_log::test(tokio::test)]
async fn stream_goes_on_while_its_client_waits() -> Result<(), Box<dyn Error>> {
    for act in [SEND_CALL, STOP_WRITING] {
        with_servers(async |path, watch| {
            {
                let mut client = connect(path).await?;
                let socket = client
                    .write_mut()
                    .write_half()
                    .as_fd()
                    .try_clone_to_owned()?;
                let mut replies = pin!(client.watch().await?);
                act(socket.into())?;
                for _ in 0..2 {
                    // The server has the time to look for the client before it sends the reply.
                    sleep(QUIET).await;
                    watch.changed.notify_one();
                    replies.next().await.unwrap()?.unwrap();
                }
            }

            // The server finds out that the client left when it sends the next reply.
            sleep(QUIET).await;
            watch.changed.notify_one();
            watch.dropped.notified().await;

            Ok(())
        })
        .await?;
    }

    Ok(())
}

#[test_log::test(tokio::test)]
async fn client_that_stopped_writing_is_looked_for_again() -> Result<(), Box<dyn Error>> {
    let run = async |act: Act| {
        with_servers(async |path, watch| {
            {
                let mut client = connect(path).await?;
                let socket = client
                    .write_mut()
                    .write_half()
                    .as_fd()
                    .try_clone_to_owned()?;
                let mut replies = pin!(client.watch().await?);
                act(socket.into())?;

                // The server finds the client there, also when it looks for it again, which it does
                // once another client wakes it a while later.
                sleep(LOOK_INTERVAL + QUIET).await;
                let _other = connect(path).await?;
                sleep(QUIET).await;
                watch.changed.notify_one();
                replies.next().await.unwrap()?.unwrap();
            }

            // Nothing tells the server that the client left, so it finds out the same way.
            sleep(LOOK_INTERVAL).await;
            let _other = connect(path).await?;
            watch.dropped.notified().await;

            Ok(())
        })
        .await
    };
    tokio::try_join!(run(SEND_CALL), run(STOP_WRITING))?;

    Ok(())
}

/// How long a server waits before it looks for the same client again.
const LOOK_INTERVAL: Duration = Duration::from_secs(1);

/// What a client does with its socket while it waits for the next reply.
type Act = fn(UnixStream) -> io::Result<()>;

const WAIT: Act = |_| Ok(());
const SEND_CALL: Act = |mut socket| socket.write_all(b"{\"method\":\"org.example.watch.Ping\"}\0");
const STOP_WRITING: Act = |socket| socket.shutdown(Shutdown::Write);

/// Run `client` with a server of each kind, given the path of its socket and what its service
/// streams from.
async fn with_servers<Client>(client: Client) -> Result<(), Box<dyn Error>>
where
    Client: AsyncFn(&Path, &Watch) -> Result<(), Box<dyn Error>>,
{
    let dir = tempfile::tempdir()?;

    let path = dir.path().join("server.sock");
    let watch = Rc::<Watch>::default();
    let server = Server::new(bind(&path)?, WatchService(Watched(watch.clone())));
    let with_one = with_server(server.run(), client(&path, &watch));

    let path = dir.path().join("multi-server.sock");
    let watch = Rc::<Watch>::default();
    let watched = watch.clone();
    let make_service = move |_: &mut _| WatchService(Watched(watched.clone()));
    let server = MultiServer::new(bind(&path)?, make_service);
    let with_multi = with_server(server.run(), client(&path, &watch));

    tokio::try_join!(with_one, with_multi)?;

    Ok(())
}

/// What the test makes the service stream replies with, and learns of its calls from.
#[derive(Default)]
struct Watch {
    /// Has the stream give a reply.
    changed: Notify,
    /// Tells that the stream was dropped.
    dropped: Notify,
    /// Tells that the service handled a call of `Ping`.
    pinged: Notify,
}

#[derive(zlink::Service)]
struct WatchService(Watched);

struct Watched(Rc<Watch>);

#[zlink::interface("org.example.watch")]
impl Watched {
    #[zlink(more)]
    async fn watch(&self, _more: bool) -> impl Stream<Item = Reply<()>> + Unpin + use<> {
        let replies = stream::unfold(Replies(self.0.clone()), |replies| async {
            replies.0.changed.notified().await;

            Some((Reply::new(Some(())).set_continues(Some(true)), replies))
        });

        Box::pin(replies)
    }

    async fn ping(&self) {
        self.0.pinged.notify_one();
    }
}

/// What the stream of a call holds until it's dropped.
struct Replies(Rc<Watch>);

impl Drop for Replies {
    fn drop(&mut self) {
        self.0.dropped.notify_one();
    }
}

#[proxy("org.example.watch")]
trait WatchProxy {
    #[zlink(more)]
    async fn watch(&mut self) -> zlink::Result<impl Stream<Item = zlink::Result<Result<(), ()>>>>;
}
