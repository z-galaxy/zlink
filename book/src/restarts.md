# Restarting without dropping clients

A service can stop gracefully, between method calls, and on Linux it can restart under systemd
without its clients noticing anything but a pause: the instance that stops hands its connections
over to the next one, along with the state of the services that serve them, and the next one goes
on with them from where they were.

## Stopping gracefully

`Server::run_until` runs a server until a future of yours completes, such as one that waits for
`SIGTERM`. It checks the future between method calls, so the calls in progress are handled first,
but waits for no client to make room for a reply, so a client that doesn't read its replies can't
block the shutdown. The server then stops accepting connections and reading method calls, and
returns its listener, its service and its connections, as `zlink::Stopped`. If it interrupted a
reply that the socket couldn't take at once, the unwritten part stays in the connection, which
writes it when it's flushed. A service that shuts down can give its clients a moment to read it:

```rust,noplayground
# async fn example<Svc: zlink::Service<zlink::zruntime::unix::Stream>>(
#     server: zlink::Server<zlink::zruntime::unix::Listener, Svc>,
#     sigterm: impl Future<Output = ()>,
# ) -> Result<(), Box<dyn std::error::Error>> {
use std::time::Duration;

use futures_util::future::join_all;

// Give all the clients a second to read the rest of their replies. The connections are flushed
// concurrently, so that one slow client can't use up the time of the others. Dropping `stopped`
// then shuts the server down.
let mut stopped = server.run_until(sigterm).await?;
let flushes = join_all(stopped.connections.iter_mut().map(|conn| conn.flush()));
let _ = zruntime::SharedRuntime::current()?.timeout(Duration::from_secs(1), flushes).await;
# Ok(())
# }
```

`join_all` is from the [futures-util] crate, and this timeout from the [zruntime] crate. Add both to
your `Cargo.toml`, or use the timeout API of your runtime instead of zruntime's.

A server that is given connections (`Server::with_connections`) continues each from where it was:
it first writes what the connection still has to write, and then handles the method calls that were
read but not handled.

A [`MultiServer`](service.html#serving-each-connection-with-a-service-of-its-own) stops in the same
way, once the calls in progress on all its connections are handled, and gives back each connection
with its service, which `MultiServer::with_connections` takes back. It handles no other call on any
connection once it's stopping, so a call in progress that waits for a call on another connection
never completes, and neither does `run_until`: a method that waits for another client must also
complete once the service is told to stop.

## Restarting under systemd

With the `handover` feature, `Connection::hand_over` gives a connection up as a
`zlink::connection::Handover`: its socket, what was read off it and not received yet, with the
credentials that came with it, and what was to be written to it and wasn't yet, along with their
file descriptors, and the calls made over it whose replies weren't all received. [zoter] stores the
hand-overs of a service, and its state, in the file descriptor store that systemd keeps for the
service across its restarts, and gives them back in the next instance, where `Connection::take_over`
goes on with each.

The servers do this themselves, for a service that implements `zlink::service::Resume`, which tells
what the state of the service is, and how a service goes on from it: `Stopped::hand_over` hands the
connections of a stopped server over through a zoter `Store`, along with the state of its service,
and `Server::take_over` takes them over in the next instance, from what `Store::take_over` gives
back, with a service that goes on from that state. zoter errors convert to `zlink::Error::Handover`,
so `?` works in functions returning `zlink::Result`. Taking the file descriptors that systemd passes
changes the environment, which no other thread may read or write meanwhile, so the service takes
them before its runtime starts any. A greeter that counts its greetings goes on counting in the next
instance:

```rust,noplayground
use std::time::Duration;

use futures_util::future::join_all;
use zlink::{Server, service::Resume, zruntime::unix::Listener};
use zoter::{Passed, Store};

# #[derive(Debug, serde::Serialize, serde::Deserialize, zlink::introspect::Type)]
# struct Greeting { greeting: String }
struct Greeter {
    greetings: u64,
}

#[zlink::interface("org.zlink.MyGreeter")]
impl Greeter {
    async fn say_hello(&mut self, name: String) -> Greeting {
        self.greetings += 1;
        let greeting = format!("Hello {name}! You're visitor number {}.", self.greetings);

        Greeting { greeting }
    }
}

#[derive(zlink::Service)]
struct GreeterService(Greeter);

impl Resume for GreeterService {
    // What goes over to the next instance, as JSON.
    type State = u64;

    fn save(self) -> u64 {
        self.0.greetings
    }

    fn resume(&mut self, greetings: u64) {
        self.0.greetings = greetings;
    }
}

// What `main` comes down to, with `sigterm` completing once the service is told to stop.
fn start(sigterm: impl Future<Output = ()>) -> Result<(), Box<dyn std::error::Error>> {
    // The next instance takes the file descriptors of the hand-over under this limit.
    zoter::raise_fd_limit()?;
    // SAFETY: No runtime has started yet, so no other thread runs to read or write the environment
    // meanwhile, and nothing took the file descriptors that systemd passed.
    let passed = unsafe { Passed::from_env() }?;

    zlink::zruntime::block_on(run(passed, sigterm))
}

async fn run(
    mut passed: Passed,
    sigterm: impl Future<Output = ()>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut store = match Store::from_env("greeter", Some(&passed)) {
        Ok(store) => Some(store),
        // systemd takes no notifications from the service, as when it doesn't run it, so there
        // is no store to restart through.
        Err(zoter::Error::NoManager) => None,
        Err(e) => return Err(e.into()),
    };
    let restored = match &mut store {
        Some(store) => store.take_over(&mut passed)?,
        None => None,
    };
    // The socket of socket activation, which systemd keeps open while the service restarts.
    let socket = passed.take("greeter.socket").ok_or("no socket to listen on")?;
    let service = GreeterService(Greeter { greetings: 0 });
    // Where the previous instance handed anything over, the service goes on from its state, and
    // the server with its connections.
    let server = Server::new(Listener::try_from(socket)?, service).take_over(restored);

    let mut stopped = server.run_until(sigterm).await?;
    // Without a store, the service shuts down as it does without systemd, giving its clients a
    // second at most to read the rest of their replies.
    let Some(store) = store else {
        let flushes = join_all(stopped.connections.iter_mut().map(|conn| conn.flush()));
        let _ = zruntime::SharedRuntime::current()?
            .timeout(Duration::from_secs(1), flushes)
            .await;

        return Ok(());
    };
    stopped.hand_over(store)?;

    Ok(())
}
```

`Store::take_over` also tells systemd that the service has started, whether or not anything was
handed over, so the service doesn't. The unit of the service sets `FileDescriptorStoreMax=` for
systemd to keep a store, and a socket unit has systemd keep the socket that the service listens on,
and the clients that connect while no instance runs. The unit of the service has `Requires=` on the
socket unit, as systemd would otherwise start the service without the socket where the socket unit
isn't active. The greeter passes `Some(&passed)` to `Store::from_env` so that it reports
`zoter::Error::NoSocket` if systemd passed no socket. zoter's documentation tells more.

The state goes over as JSON, which the next instance reads as its own `Resume::State`, so a version
of the program reads what the previous one saved as long as its state reads that JSON, as a struct
does whose added fields have defaults (`#[serde(default)]`). As systemd was told by then that the
service started, taking over doesn't fail: if the state can't be read, the service starts afresh,
and the connections that were handed over are closed, so that their clients reconnect to it rather
than go on with a service that lost what it knew of them, while a connection that can't be taken
over is closed alone. Both are logged as warnings. A service that keeps nothing of its connections
implements `Resume` with `()` as its state.

The connections whose replies still stream (methods called with `more`), and those that were
upgraded to another protocol, are closed as the server stops: nothing generic can carry on with
them.

### Handing sessions over

A `MultiServer` hands each connection over along with the state of its own service, which the
services that it makes implement `Resume` for, and the state that the services share, which what
makes them, a type of your own that implements `MakeService`, holds and implements `Resume` for too.
`MultiServer::take_over` has what makes the services resume first, and then makes the service of
each connection that it takes over, as it makes that of a connection that it accepts, which goes on
from the state of the service that served the connection in the previous instance. The sessions of
[the example](service.html#serving-each-connection-with-a-service-of-its-own) of a `MultiServer` go
on in the next instance as follows:

```rust,noplayground
use std::{cell::Cell, rc::Rc};

use zlink::{
    Connection, MakeService, MultiServer, connection::Socket, service::Resume,
    zruntime::unix::Listener,
};
# #[derive(Debug, serde::Serialize, serde::Deserialize, zlink::introspect::Type)]
# struct Count { count: u64 }
# struct Session { calls: u64, all_calls: Rc<Cell<u64>> }
# #[zlink::interface("org.zlink.Session")]
# impl Session {
#     async fn count(&mut self) -> Count {
#         self.calls += 1;
#         self.all_calls.set(self.all_calls.get() + 1);
#         Count { count: self.calls }
#     }
# }
# #[derive(zlink::Service)]
# struct SessionService(Session);

impl Resume for SessionService {
    // The calls on the connection of the session.
    type State = u64;

    fn save(self) -> u64 {
        self.0.calls
    }

    fn resume(&mut self, calls: u64) {
        self.0.calls = calls;
    }
}

// What makes the session of each connection, with what the sessions share.
struct Sessions {
    // The calls on all the connections.
    all_calls: Rc<Cell<u64>>,
}

impl<Sock> MakeService<Sock> for Sessions
where
    Sock: Socket,
{
    type Service = SessionService;

    fn make_service(&mut self, _conn: &mut Connection<Sock>) -> SessionService {
        SessionService(Session {
            calls: 0,
            all_calls: self.all_calls.clone(),
        })
    }
}

impl Resume for Sessions {
    // The calls on all the connections.
    type State = u64;

    fn save(self) -> u64 {
        self.all_calls.get()
    }

    fn resume(&mut self, all_calls: u64) {
        self.all_calls.set(all_calls);
    }
}

# async fn example(
#     mut passed: zoter::Passed,
#     mut store: zoter::Store,
#     sigterm: impl Future<Output = ()>,
# ) -> Result<(), Box<dyn std::error::Error>> {
# let restored = store.take_over(&mut passed)?;
# let socket = passed.take("session.socket").ok_or("no socket to listen on")?;
let sessions = Sessions {
    all_calls: Rc::new(Cell::new(0)),
};
// The calls on all the connections go on from those of the previous instance before any session
// is made.
let server =
    MultiServer::from_make_service(Listener::try_from(socket)?, sessions).take_over(restored);

let stopped = server.run_until(sigterm).await?;
stopped.hand_over(store)?;
# Ok(())
# }
```

If the shared state can't be read, all the connections that were handed over are closed, as their
services depend on it, while a connection whose service's state can't be read is closed alone. A
connection that was handed over without the state of its service, as `Connection::hand_over` hands
one over, keeps the service that `make_service` makes for it. As `make_service` runs for each
connection taken over, after what makes the services resumed, what it counts or registers of the
connections in the shared state, it counts or registers anew for those: leave that out of the state
of what makes the services, lest they count twice.

What makes the services, if it has nothing of its own to hand over, such as a closure, goes through
`zlink::Unsaved`, whose state is `()`: `MultiServer::from_make_service` takes it, with a closure
that has the type of its argument, as in `Unsaved(|_conn: &mut _| ...)`. `()` is `null` in JSON,
and reads nothing else. Where what makes the services changes between versions of the program, from
`Unsaved` to a type of your own or the other way around, the next instance closes all the
connections handed over if what makes its services can't read the state that the previous one
handed over. A type of your own that replaces `Unsaved` reads that `null` with an `Option` as its
`State`, as `None`.

[futures-util]: https://docs.rs/futures-util
[zoter]: https://github.com/z-galaxy/zoter
[zruntime]: https://github.com/z-galaxy/zruntime
