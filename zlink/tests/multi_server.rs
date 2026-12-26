//! Test a server that serves each connection with a service of its own, so that a method call that
//! waits on one connection doesn't hold up the method calls on the others.

#![cfg(all(feature = "service", feature = "proxy"))]

use std::{
    cell::Cell, future::poll_fn, io::Write, os::unix, path::Path, rc::Rc, task::Poll,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{select, sync::Notify, time::timeout};
use zlink::{Connection, MultiServer, introspect, proxy};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix::{Stream, bind, connect};
#[cfg(feature = "tokio")]
use zlink::tokio::unix::{Stream, bind, connect};
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix::{Stream, bind, connect};

#[test_log::test(tokio::test)]
async fn waiting_call_holds_up_no_other_connection() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket_path = dir.path().join("multi-server.sock");

    let shared = Rc::new(Shared::default());
    let server = MultiServer::new(bind(&socket_path)?, make_service(shared.clone()));
    let clients = timeout(TIMEOUT, run_clients(&socket_path, &shared));
    select! {
        res = server.run() => res?,
        res = clients => res??,
    }

    Ok(())
}

#[test_log::test(tokio::test)]
async fn calls_after_a_quiet_while_are_handled() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket_path = dir.path().join("multi-server.sock");
    let shared = Rc::new(Shared::default());
    let server = MultiServer::new(bind(&socket_path)?, make_service(shared.clone()));

    // The server runs in a task of its own, so that only what it waits for wakes it, rather than
    // the clients as well.
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let server = tokio::task::spawn_local(server.run());
            let clients = async {
                let mut first = connect(&socket_path).await?;
                let mut second = connect(&socket_path).await?;
                // Each call comes once the server has waited for a while for calls on both
                // connections, two calls on each connection in a row.
                for total in 1..=4 {
                    tokio::time::sleep(QUIET).await;
                    let conn = if total <= 2 { &mut first } else { &mut second };
                    assert_eq!(conn.count().await?.unwrap().total, total);
                }

                Ok::<_, Box<dyn std::error::Error>>(())
            };
            let clients = timeout(TIMEOUT, clients).await;
            server.abort();

            clients?
        })
        .await
}

#[test_log::test(tokio::test)]
async fn clients_take_turns() -> Result<(), Box<dyn std::error::Error>> {
    // Tokio lets a task do only so much I/O before it yields, so the server can't serve this many
    // clients in one go.
    const NUM_CLIENTS: usize = 70;

    let dir = tempfile::tempdir()?;
    let socket_path = dir.path().join("multi-server.sock");
    let listener = bind(&socket_path)?;
    let mut clients = (0..NUM_CLIENTS)
        .map(|_| unix::net::UnixStream::connect(&socket_path))
        .collect::<Result<Vec<_>, _>>()?;

    let shared = Rc::new(Shared::default());
    let mut make_service = make_service(shared.clone());
    let mut num_made = 0;
    let server = MultiServer::new(listener, |conn| {
        num_made += 1;
        if num_made == NUM_CLIENTS {
            // The server accepted all clients, each of which now has two calls for it.
            for client in &mut clients {
                let call = b"{\"method\":\"org.example.counter.Count\"}\0";
                client.write_all(&call.repeat(2)).unwrap();
            }
        }

        make_service(conn)
    });
    let stop = poll_fn(|_| {
        if shared.total.get() == NUM_CLIENTS as u64 {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    });
    let stopped = timeout(TIMEOUT, server.run_until(stop)).await??;

    // None of them got a second turn before all of them had their first.
    assert_eq!(stopped.connections.len(), NUM_CLIENTS);
    for (_, service) in stopped.connections {
        assert_eq!(service.counter.calls, 1);
    }

    Ok(())
}

const TIMEOUT: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(50);

fn make_service(shared: Rc<Shared>) -> impl FnMut(&mut Connection<Stream>) -> Example {
    move |_: &mut Connection<Stream>| Example {
        counter: Counter {
            calls: 0,
            shared: shared.clone(),
        },
    }
}

async fn run_clients(
    socket_path: &Path,
    shared: &Shared,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut first = connect(socket_path).await?;
    let mut second = connect(socket_path).await?;

    // Each connection counts its own calls, while all of them count in the total.
    assert_eq!(first.count().await?.unwrap(), Count { calls: 1, total: 1 });
    assert_eq!(first.count().await?.unwrap(), Count { calls: 2, total: 2 });
    assert_eq!(second.count().await?.unwrap(), Count { calls: 1, total: 3 });

    // The call on the first connection waits until the second connection opens the gate, which it
    // only does once the first call waits.
    let waiting = async {
        let count = first.wait().await?.unwrap();
        assert_eq!(count, Count { calls: 3, total: 5 });

        Ok::<_, zlink::Error>(())
    };
    let opening = async {
        shared.waiting.notified().await;
        let count = second.open().await?.unwrap();
        assert_eq!(count, Count { calls: 2, total: 4 });

        Ok::<_, zlink::Error>(())
    };
    let (waited, opened) = tokio::join!(waiting, opening);
    waited?;
    opened?;

    Ok(())
}

#[derive(zlink::Service)]
struct Example {
    counter: Counter,
}

/// What the services of all the connections share.
#[derive(Debug, Default)]
struct Shared {
    /// The calls on all the connections.
    total: Cell<u64>,
    /// Notified once a `Wait` call waits for the gate.
    waiting: Notify,
    /// The gate that `Wait` calls wait for, which `Open` calls open.
    gate: Notify,
}

/// The interface of a connection, which counts the calls on it.
struct Counter {
    calls: u64,
    shared: Rc<Shared>,
}

#[zlink::interface("org.example.counter")]
impl Counter {
    async fn count(&mut self) -> Count {
        self.counted()
    }

    async fn wait(&mut self) -> Count {
        self.shared.waiting.notify_one();
        self.shared.gate.notified().await;

        self.counted()
    }

    async fn open(&mut self) -> Count {
        self.shared.gate.notify_one();

        self.counted()
    }
}

impl Counter {
    fn counted(&mut self) -> Count {
        self.calls += 1;
        self.shared.total.set(self.shared.total.get() + 1);

        Count {
            calls: self.calls,
            total: self.shared.total.get(),
        }
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize, introspect::Type)]
struct Count {
    calls: u64,
    total: u64,
}

#[proxy("org.example.counter")]
trait CounterProxy {
    async fn count(&mut self) -> zlink::Result<Result<Count, ()>>;
    async fn wait(&mut self) -> zlink::Result<Result<Count, ()>>;
    async fn open(&mut self) -> zlink::Result<Result<Count, ()>>;
}
