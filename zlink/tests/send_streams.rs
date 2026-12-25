//! Test that the streams of the replies to `more` calls and to chains of calls are `Send` over the
//! sockets of each runtime, even if the replies aren't, so that a task that holds one across an
//! `.await`, pinned or boxed, can be spawned on a multi-threaded runtime.

#![cfg(all(feature = "service", feature = "proxy"))]

use std::{error::Error, path::Path, pin::pin, rc::Rc, time::Duration};

use futures_util::{Stream, StreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::{select, time::timeout};
use zlink::{Reply, Server, introspect};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix::bind;
#[cfg(feature = "tokio")]
use zlink::tokio::unix::bind;
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix::bind;

#[test_log::test(tokio::test(flavor = "multi_thread"))]
async fn send_streams() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let socket_path = dir.path().join("send-streams.sock");

    let server = Server::new(bind(&socket_path)?, TickerService(Ticker));
    select! {
        res = server.run() => res?,
        res = timeout(TIMEOUT, run_clients(&socket_path)) => {
            res.map_err(|_| format!("the clients didn't get their replies within {TIMEOUT:?}"))??
        }
    }

    Ok(())
}

/// The future of a task that receives `TICKS` over the connection `$conn`, holding the streams of
/// the replies to the `more` calls and to the chains across `.await`s, pinned and boxed.
///
/// It's a macro rather than a function generic over the socket, as only the type of the socket
/// tells whether the streams are `Send`, which `StreamExt::boxed` takes them to be.
macro_rules! receive_ticks {
    ($conn:expr) => {
        async move {
            let mut conn = $conn;
            let mut ticks = Vec::new();

            {
                let mut replies = pin!(conn.ticks().await?);
                while let Some(reply) = replies.next().await {
                    ticks.push(reply?.unwrap().tick);
                }
            }
            {
                let mut replies = conn.ticks().await?.boxed();
                while let Some(reply) = replies.next().await {
                    ticks.push(reply?.unwrap().tick);
                }
            }

            ticks.push(conn.tick(4).await?.unwrap().tick);

            {
                let mut replies = pin!(conn.chain_tick(5)?.tick(6)?.send::<RcTick, ()>().await?);
                while let Some(reply) = replies.next().await {
                    let (reply, _fds) = reply?;
                    ticks.push(reply.unwrap().into_parameters().unwrap().tick);
                }
            }
            {
                let replies = conn.chain_tick(7)?.tick(8)?.send::<RcTick, ()>().await?;
                let mut replies = replies.boxed();
                while let Some(reply) = replies.next().await {
                    let (reply, _fds) = reply?;
                    ticks.push(reply.unwrap().into_parameters().unwrap().tick);
                }
            }

            zlink::Result::Ok(ticks)
        }
    };
}

// Each client runs in a task of its own, which `tokio::spawn` takes only if it's `Send`.
async fn run_clients(socket_path: &Path) -> Result<(), Box<dyn Error>> {
    #[cfg(feature = "tokio")]
    {
        let conn = zlink::tokio::unix::connect(socket_path).await?;
        assert_eq!(tokio::spawn(receive_ticks!(conn)).await??, TICKS);
    }

    #[cfg(feature = "smol")]
    {
        let conn = zlink::smol::unix::connect(socket_path).await?;
        assert_eq!(tokio::spawn(receive_ticks!(conn)).await??, TICKS);
    }

    #[cfg(feature = "zruntime")]
    {
        let conn = zlink::zruntime::unix::connect(socket_path).await?;
        assert_eq!(tokio::spawn(receive_ticks!(conn)).await??, TICKS);
    }

    Ok(())
}

/// How long the clients may take to get their replies, so that a lost wake-up fails the test
/// rather than hang it.
const TIMEOUT: Duration = Duration::from_secs(10);

/// The ticks of two `more` calls to `Ticks`, of a call to `Tick`, and then of two chains of two.
const TICKS: [u32; 11] = [1, 2, 3, 1, 2, 3, 4, 5, 6, 7, 8];

#[derive(zlink::Service)]
struct TickerService(Ticker);

struct Ticker;

#[zlink::interface("org.example.ticker")]
impl Ticker {
    #[zlink(more)]
    async fn ticks(&self, more: bool) -> impl Stream<Item = Reply<Tick>> + Unpin {
        let count = if more { 3 } else { 1 };
        let ticks = (1..=count)
            .map(move |tick| Reply::new(Some(Tick { tick })).set_continues(Some(tick < count)));

        stream::iter(ticks)
    }

    async fn tick(&self, tick: u32) -> Tick {
        Tick { tick }
    }
}

#[zlink::proxy("org.example.ticker")]
trait TickerProxy {
    #[zlink(more)]
    async fn ticks(
        &mut self,
    ) -> zlink::Result<impl Stream<Item = zlink::Result<Result<RcTick, ()>>>>;

    async fn tick(&mut self, tick: u32) -> zlink::Result<Result<RcTick, ()>>;
}

#[derive(Debug, Serialize, introspect::Type)]
struct Tick {
    tick: u32,
}

/// A [`Tick`] as the clients receive it, in a type that isn't `Send`.
#[derive(Debug, Deserialize)]
struct RcTick {
    tick: u32,
    #[serde(skip)]
    _rc: Rc<()>,
}
