//! Test that a client that doesn't read its replies holds up no other client of a server.

#![cfg(all(feature = "service", feature = "proxy"))]

use std::{cell::Cell, error::Error, path::Path, pin::pin, rc::Rc, time::Duration};

use futures_util::{Stream, StreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::{
    task::{LocalSet, spawn_local},
    time::timeout,
};
use zlink::{Reply, Server, introspect, proxy};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix::{bind, connect};
#[cfg(feature = "tokio")]
use zlink::tokio::unix::{bind, connect};
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix::{bind, connect};

#[test_log::test(tokio::test)]
async fn client_that_doesnt_read_holds_up_no_other() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let socket_path = dir.path().join("slow-clients.sock");

    let server = Server::new(bind(&socket_path)?, ItemsService(Items::default()));

    // The server runs in a task of its own, so that only what it waits for wakes it, rather than
    // the clients as well.
    LocalSet::new()
        .run_until(async {
            let server = spawn_local(server.run());
            let clients = timeout(TIMEOUT, run_clients(&socket_path)).await;
            server.abort();

            clients?
        })
        .await
}

async fn run_clients(socket_path: &Path) -> Result<(), Box<dyn Error>> {
    // One client asks for a stream of items, and reads none of them for now.
    let mut slow = connect(socket_path).await?;
    let mut items = pin!(slow.items().await?);

    // The server replies to another client meanwhile. The items fill the socket of the first one
    // however large its buffer is, so at some point the server takes no more of them.
    let mut other = connect(socket_path).await?;
    let mut num_taken = 0;
    let mut num_same = 0;
    while num_taken == 0 || num_same < 100 {
        let num = other.num_taken().await?.unwrap().num;
        num_same = if num == num_taken { num_same + 1 } else { 0 };
        num_taken = num;
    }

    // Once the first client reads, it gets all of the items, those that the server takes only then
    // included.
    for index in 0..2 * num_taken {
        assert_eq!(items.next().await.unwrap()?.unwrap().index, index);
    }

    Ok(())
}

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(zlink::Service)]
struct ItemsService(Items);

/// Streams items without end, and counts those that the server took from the stream.
#[derive(Default)]
struct Items {
    num_taken: Rc<Cell<u32>>,
}

#[zlink::interface("org.example.items")]
impl Items {
    #[zlink(more)]
    async fn items(&self, _more: bool) -> impl Stream<Item = Reply<Item>> + Unpin + use<> {
        let num_taken = self.num_taken.clone();

        stream::repeat_with(move || {
            let index = num_taken.replace(num_taken.get() + 1);
            let padding = "a".repeat(64 * 1024);

            Reply::new(Some(Item { index, padding })).set_continues(Some(true))
        })
    }

    async fn num_taken(&self) -> NumTaken {
        let num = self.num_taken.get();

        NumTaken { num }
    }
}

#[derive(Debug, Serialize, Deserialize, introspect::Type)]
struct Item {
    index: u32,
    padding: String,
}

#[derive(Debug, Serialize, Deserialize, introspect::Type)]
struct NumTaken {
    num: u32,
}

#[proxy("org.example.items")]
trait ItemsProxy {
    #[zlink(more)]
    async fn items(&mut self)
    -> zlink::Result<impl Stream<Item = zlink::Result<Result<Item, ()>>>>;
    async fn num_taken(&mut self) -> zlink::Result<Result<NumTaken, ()>>;
}
