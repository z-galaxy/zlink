//! Test the methods whose replies are deferred: a call to one that waits doesn't hold up the method
//! calls on the other connections, although they are all served with one service. A `MultiServer`,
//! which serves each connection with a service of its own, serves them as well.

#![cfg(all(
    feature = "service",
    feature = "proxy",
    feature = "introspection",
    feature = "idl-parse"
))]

use std::{path::Path, pin::pin, rc::Rc, time::Duration};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::{select, sync::Notify, time::timeout};
use zlink::{MultiServer, Server, introspect, varlink_service::Proxy as _};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix::{bind, connect};
#[cfg(feature = "tokio")]
use zlink::tokio::unix::{bind, connect};
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix::{bind, connect};

#[test_log::test(tokio::test)]
async fn deferred_reply_holds_up_no_other_connection() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket_path = dir.path().join("deferred.sock");

    let gate = Rc::new(Gate::default());
    let server = Server::new(bind(&socket_path)?, Example::new(&gate));
    let clients = timeout(TIMEOUT, run_clients(&socket_path, &gate));
    select! {
        res = server.run() => res?,
        res = clients => res??,
    }

    Ok(())
}

#[test_log::test(tokio::test)]
async fn multi_server_serves_deferred_replies() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket_path = dir.path().join("deferred.sock");

    let gate = Rc::new(Gate::default());
    let server = MultiServer::new(bind(&socket_path)?, |_| Example::new(&gate));
    let clients = timeout(TIMEOUT, run_clients(&socket_path, &gate));
    select! {
        res = server.run() => res?,
        res = clients => res??,
    }

    Ok(())
}

#[test_log::test(tokio::test)]
async fn deferred_reply_can_wait_for_a_timer() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let gate = Rc::new(Gate::default());

    // The client calls nothing else, so the server only gets to the reply as the timer wakes the
    // future of the reply.
    for multi in [false, true] {
        let socket_path = dir.path().join(format!("timer-{multi}.sock"));
        let listener = bind(&socket_path)?;
        let client = timeout(TIMEOUT, async {
            let tick = connect(&socket_path).await?.next_tick().await?.unwrap();
            assert_eq!(tick.tick, 1);

            Ok::<_, zlink::Error>(())
        });
        if multi {
            select! {
                res = MultiServer::new(listener, |_| Example::new(&gate)).run() => res?,
                res = client => res??,
            }
        } else {
            select! {
                res = Server::new(listener, Example::new(&gate)).run() => res?,
                res = client => res??,
            }
        }
    }

    Ok(())
}

const TIMEOUT: Duration = Duration::from_secs(5);

async fn run_clients(socket_path: &Path, gate: &Gate) -> Result<(), Box<dyn std::error::Error>> {
    let mut first = connect(socket_path).await?;
    let mut second = connect(socket_path).await?;

    // The call on the first connection waits until the second connection opens the gate, which it
    // only does once the first call waits.
    let rebuilding = async {
        let rebuilt = first.rebuild("index").await?.unwrap();
        assert_eq!(
            rebuilt,
            Rebuilt {
                name: "index".into(),
                rebuilds: 1,
            }
        );

        Ok::<_, zlink::Error>(())
    };
    let opening = async {
        gate.waiting.notified().await;
        second.open().await?.unwrap();

        Ok::<_, zlink::Error>(())
    };
    let (rebuilt, opened) = tokio::join!(rebuilding, opening);
    rebuilt?;
    opened?;

    // A deferred reply can be an error, and the connection goes on after it.
    assert_eq!(
        first.check(true).await?.unwrap_err(),
        RebuilderError::CheckFailed
    );
    first.check(false).await?.unwrap();

    // A deferred method can take a `PeerInfo`, and the outputs of deferred methods can have the
    // same name.
    assert!(first.peer(true).await?.unwrap().known);
    assert_eq!(first.peer(false).await?.unwrap_err(), PeersError::Unknown);
    assert_eq!(first.kind().await?.unwrap().kind, "local");

    // The streaming method of the interface yields all its items.
    let ticks = {
        let mut stream = pin!(second.ticks().await?);
        let mut ticks = Vec::new();
        while let Some(tick) = stream.next().await {
            ticks.push(tick?.unwrap().tick);
        }
        ticks
    };
    assert_eq!(ticks, [1, 2, 3]);

    // The description of the interface describes the deferred methods as any others.
    let description = first
        .get_interface_description("org.example.rebuilder".try_into()?)
        .await?
        .map_err(|e| e.to_string())?;
    let description = description.parse().unwrap();
    let methods: Vec<_> = description
        .methods()
        .map(|method| method.to_string())
        .collect();
    assert_eq!(
        methods,
        [
            "# Rebuild what has the name, once the gate opens.\n\
             method Rebuild(name: string) -> (name: string, rebuilds: int)",
            "method Check(fail: bool) -> ()",
            "method Open() -> ()",
        ]
    );
    let errors: Vec<_> = description
        .errors()
        .map(|error| error.name().as_str())
        .collect();
    assert_eq!(errors, ["CheckFailed"]);

    Ok(())
}

#[derive(zlink::Service)]
struct Example {
    rebuilder: Rebuilder,
    ticker: Ticker,
    peers: Peers,
}

impl Example {
    fn new(gate: &Rc<Gate>) -> Self {
        Self {
            rebuilder: Rebuilder {
                gate: gate.clone(),
                rebuilds: 0,
            },
            ticker: Ticker,
            peers: Peers,
        }
    }
}

/// A gate that the rebuilds wait for.
#[derive(Debug, Default)]
struct Gate {
    /// Notified once a rebuild waits for the gate.
    waiting: Notify,
    /// The gate.
    open: Notify,
}

/// An interface whose methods defer their replies, but for the one that opens the gate.
struct Rebuilder {
    gate: Rc<Gate>,
    rebuilds: u64,
}

#[zlink::interface("org.example.rebuilder")]
impl Rebuilder {
    /// Rebuild what has the name, once the gate opens.
    #[zlink(deferred)]
    async fn rebuild(&mut self, name: String) -> impl Future<Output = Rebuilt> {
        self.rebuilds += 1;
        let rebuilds = self.rebuilds;
        let gate = self.gate.clone();

        async move {
            gate.waiting.notify_one();
            gate.open.notified().await;

            Rebuilt { name, rebuilds }
        }
    }

    #[zlink(deferred)]
    async fn check(&self, fail: bool) -> impl Future<Output = Result<(), RebuilderError>> {
        async move {
            if fail {
                return Err(RebuilderError::CheckFailed);
            }

            Ok(())
        }
    }

    async fn open(&mut self) {
        self.gate.open.notify_one();
    }
}

/// An interface with a streaming method, along with a deferred one.
struct Ticker;

#[zlink::interface("org.example.ticker")]
impl Ticker {
    #[zlink(more)]
    async fn ticks(&self, more: bool) -> Ticks<Tick> {
        let count = if more { 3 } else { 1 };
        let ticks: Vec<_> = (1..=count)
            .map(|tick| zlink::Reply::new(Some(Tick { tick })).set_continues(Some(tick < count)))
            .collect();

        Ticks(ticks.into_iter())
    }

    // The tick comes after a while, which the server waits for with nothing else to do.
    #[zlink(deferred)]
    async fn next_tick(&self) -> impl Future<Output = Tick> {
        async {
            tokio::time::sleep(Duration::from_millis(10)).await;

            Tick { tick: 1 }
        }
    }
}

/// An interface with a deferred method that takes a `PeerInfo`, and two whose outputs have the same
/// name.
struct Peers;

#[zlink::interface("org.example.peers")]
impl<Sock> Peers
where
    Sock: zlink::connection::Socket,
{
    #[zlink(deferred)]
    async fn peer(
        &self,
        known: bool,
        #[zlink(peer_info)] peer_info: zlink::connection::PeerInfo<'_, Sock>,
    ) -> impl Future<Output = Result<peer::Info, PeersError>> {
        let _ = peer_info.connection_id();

        async move {
            if !known {
                return Err(PeersError::Unknown);
            }

            Ok(peer::Info { known })
        }
    }

    #[zlink(deferred)]
    async fn kind(&self) -> impl Future<Output = kind::Info> {
        async {
            kind::Info {
                kind: "local".into(),
            }
        }
    }
}

mod peer {
    #[derive(Debug, serde::Serialize, serde::Deserialize, zlink::introspect::Type)]
    pub(super) struct Info {
        pub(super) known: bool,
    }
}

mod kind {
    #[derive(Debug, serde::Serialize, serde::Deserialize, zlink::introspect::Type)]
    pub(super) struct Info {
        pub(super) kind: String,
    }
}

#[derive(Debug, PartialEq, zlink::ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.example.peers")]
enum PeersError {
    Unknown,
}

#[zlink::proxy("org.example.peers")]
trait PeersProxy {
    async fn peer(&mut self, known: bool) -> zlink::Result<Result<peer::Info, PeersError>>;
    async fn kind(&mut self) -> zlink::Result<Result<kind::Info, PeersError>>;
}

/// The replies of a streaming method, of a concrete type.
struct Ticks<T>(std::vec::IntoIter<zlink::Reply<T>>);

impl<T> futures_util::Stream for Ticks<T>
where
    T: Unpin,
{
    type Item = zlink::Reply<T>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::task::Poll::Ready(self.0.next())
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize, introspect::Type)]
struct Rebuilt {
    name: String,
    rebuilds: u64,
}

#[derive(Debug, Serialize, Deserialize, introspect::Type)]
struct Tick {
    tick: u32,
}

#[derive(Debug, PartialEq, zlink::ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.example.rebuilder")]
enum RebuilderError {
    CheckFailed,
}

#[zlink::proxy("org.example.rebuilder")]
trait RebuilderProxy {
    async fn rebuild(&mut self, name: &str) -> zlink::Result<Result<Rebuilt, RebuilderError>>;
    async fn check(&mut self, fail: bool) -> zlink::Result<Result<(), RebuilderError>>;
    async fn open(&mut self) -> zlink::Result<Result<(), RebuilderError>>;
}

#[zlink::proxy("org.example.ticker")]
trait TickerProxy {
    #[zlink(more)]
    async fn ticks(
        &mut self,
    ) -> zlink::Result<impl futures_util::Stream<Item = zlink::Result<Result<Tick, ()>>>>;
    async fn next_tick(&mut self) -> zlink::Result<Result<Tick, ()>>;
}
