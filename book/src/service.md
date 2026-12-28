# Writing a service

<!-- toc -->

In this chapter, we are going to implement a small service with a method `SayHello`, to greet back
the calling client — and then grow it into something more interesting.

## No name to take — just bind a socket

Readers coming from D-Bus may expect a section here about requesting a well-known name on the bus
and its associated pitfalls. There is no such thing in the Varlink world: your service *is* the
socket it listens on. Setting up shop is exactly two steps — bind a listener and hand it to a
`Server` together with your service implementation:

```rust,noplayground
# struct Greeter;
# #[derive(Debug, serde::Serialize, serde::Deserialize, zlink::introspect::Type)]
# struct Greeting { greeting: String }
# #[zlink::interface("org.zlink.MyGreeter")]
# impl Greeter {
#     async fn say_hello(&self, name: String) -> Greeting {
#         Greeting { greeting: format!("Hello {name}!") }
#     }
# }
# #[derive(zlink::Service)]
# struct GreeterService(Greeter);
# async fn example(service: GreeterService) -> Result<(), Box<dyn std::error::Error>> {
let listener = zlink::zruntime::unix::bind("/run/user/1000/org.zlink.MyGreeter")?;
let server = zlink::Server::new(listener, service);
server.run().await?;
# Ok(())
# }
```

There is no "hang on, incoming calls might be lost" window either: as soon as `bind` returns, the
socket exists and clients can connect; their calls simply queue up until `run` starts servicing
them.

## Interfaces and services

A Varlink service is made up of one or more *interfaces*, and zlink models it the same way. An
interface is a type with an `impl` block that has the `interface` attribute macro: its methods are
the methods of the Varlink interface. A service is a struct that derives `Service` and holds the
interface types as its fields, even if it has just the one. The macros generate the message
handling, method dispatch, and introspection support:

```rust,no_run
use zlink::{interface, zruntime::unix, Server, Service};
use serde::{Deserialize, Serialize};
use zlink::introspect;

#[derive(Service)]
#[zlink(vendor = "The zlink project", product = "Greeter", version = "1")]
struct GreeterService(Greeter);

struct Greeter;

#[derive(Debug, Serialize, Deserialize, introspect::Type)]
struct Greeting {
    greeting: String,
}

#[interface("org.zlink.MyGreeter")]
impl Greeter {
    async fn say_hello(&self, name: &str) -> Greeting {
        Greeting {
            greeting: format!("Hello {name}!"),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    zlink::zruntime::block_on(run())
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let socket_path = std::env::var("XDG_RUNTIME_DIR").map(std::path::PathBuf::from)?
        .join("org.zlink.MyGreeter");
    let listener = unix::bind(&socket_path)?;
    Server::new(listener, GreeterService(Greeter)).run().await?;

    Ok(())
}
```

Let's greet the service from the shell:

```bash
$ varlinkctl call $XDG_RUNTIME_DIR/org.zlink.MyGreeter org.zlink.MyGreeter.SayHello '{"name": "zlink"}'
{
        "greeting" : "Hello zlink!"
}
```

And it can introspect itself, out of the box:

```bash
$ varlinkctl introspect $XDG_RUNTIME_DIR/org.zlink.MyGreeter org.zlink.MyGreeter
interface org.zlink.MyGreeter

method SayHello(name: string) -> (greeting: string)
```

Some things to note:

* Method names are converted from snake_case to PascalCase on the wire, parameters keep their names
  (`#[zlink(rename = "...")]` overrides either).
* Since Varlink methods return *named* output parameters and Rust has no anonymous structs, the
  reply is wrapped in a struct deriving `introspect::Type`; the macro unwraps its fields into the
  method's output parameters (`-> (greeting: string)`), both on the wire and in the IDL above.
* Types that should appear as *named* custom types in the IDL derive `introspect::CustomType`
  instead. The description of the interface includes the ones that its methods use, directly or in
  other types. Giving one the name of a method, of an error or of a type with another definition is
  a *compile-time* error, since they all share one namespace. Types with the same name and
  definition, such as the borrowed and the owned version of one, share a single entry. Make sure
  that the types that they use in turn match as well, since the macro doesn't compare all of these.
* The metadata that `org.varlink.service.GetInfo` reports (`vendor`, `product`, `version` and
  `url`) goes on the struct that derives `Service`, as above; all of it is optional.
* The struct is what you hand to the `Server`. A service with several interfaces has one field for
  each, as the [section on that](#several-interfaces-and-shared-state) shows.

Readers coming from zlink 0.10 or earlier may miss the `service` attribute macro, which did all of
this on a single `impl` block. It is gone as of 0.11: put `interface` on the `impl` block instead,
and move the `vendor`, `product`, `version` and `url` attributes to a struct that derives `Service`.
If the methods of the block belong to several interfaces, give each interface a type and an `impl`
block of its own, and keep what they share in the [state of the
service](#several-interfaces-and-shared-state). Clients see two differences then:

* `service` ignored unknown parameters in calls to methods that take others. With `interface`, such
  a call doesn't run the method: it gets an `InvalidParameter` error, or nothing at all if it's
  `oneway`. This concerns clients that already send a parameter that a newer version of the
  interface adds.
* For other parameters that don't fit, and for unknown methods, `service` closed the connection, or
  named the method `unknown` in its error. With `interface`, these calls get an error that names the
  parameter, the method or its interface, unless they are `oneway`.

### ⚠ `Server::run` and `tokio::spawn`

Due to a [compiler bug][rustc-100013], the future returned by `Server::run` cannot currently be
`Send`, which means you can't `tokio::spawn(server.run())`. Run it on a
[`LocalSet`]/[`LocalRuntime`] (or a dedicated thread), or drive it concurrently with your other
work using `select!`:

```rust,noplayground
# async fn example<Svc: zlink::Service<zlink::zruntime::unix::Stream>>(
#     server: zlink::Server<zlink::zruntime::unix::Listener, Svc>,
# ) -> Result<(), Box<dyn std::error::Error>> {
# async fn do_other_things() -> Result<(), Box<dyn std::error::Error>> { Ok(()) }
tokio::select! {
    res = server.run() => res?,
    res = do_other_things() => res?,
}
# Ok(())
# }
```

The examples and tests in the zlink repository all follow this pattern.

### How many clients a server serves

A server limits the number of file descriptors that its clients take up. Otherwise, they could use
up all those of the process. Each connection counts as two. Each file descriptor that a client
[sends along with a call](#passing-file-descriptors) counts as one until the method returns. If the
method streams its replies, it counts until the stream ends. Each file descriptor of a reply counts
as one while it waits to be sent. On macOS, each socket of a reply counts as one until the
connection ends, because the server has to keep it open until then. The server closes the
connections that go over the limit. Further clients can connect again once others leave.

All clients together can take up three quarters of `RLIMIT_NOFILE`, the number of file descriptors
that the process can have open. It's usually 1024 on Linux. That makes 768 file descriptors, or 384
connections if the clients send no file descriptors.

The clients of one user can take up three quarters of what the clients of the other users leave. A
single user can thus not shut the others out. If there are no other users, that makes 288
connections. The server knows the users of the clients that connect over Unix domain sockets.

On macOS, `RLIMIT_NOFILE` is usually 256. That makes 96 connections, or 72 if all clients are of one
user.

On Linux, a server also limits how many file descriptors of replies the clients leave unread. This
limit is as large as the one above, and each user can have the same share of it. Linux has such a
limit too, for all processes of a user together. Beyond that, replies with file descriptors fail.
While the clients of a user leave more than a third of the user's share unread, the server handles
no further calls of that user.

If your service has more clients at once, or passes many file descriptors, raise `RLIMIT_NOFILE`
before you run the server. In a systemd unit, `LimitNOFILE=` does that.

### How large messages can be

A method call can take up 16 MiB at most. Services that use systemd's `sd-varlink` have the same
limit. The server closes the connection of a client that sends a larger one. If a method takes more
data than that, have it take a [file descriptor](#passing-file-descriptors) instead, such as that of
a pipe or of a memory file.

A server also limits the memory that the messages of all clients take up together, to 512 MiB. Each
method call counts until its method returns. Each reply counts until the server has written it.
Messages of up to 64 KiB don't count. As with file descriptors, the clients of one user can take up
three quarters of what the clients of the other users leave, and the server closes the connections
that go over the limit.

## Service state: mutable, without locks

Here's something that tends to raise eyebrows when people first see it. Let's give our service some
state:

```rust,noplayground
# use zlink::{interface, introspect};
# #[derive(Debug, serde::Serialize, serde::Deserialize, introspect::Type)]
# struct Count { count: u64 }
struct Counter {
    count: u64,
}

#[interface("org.zlink.Counter")]
impl Counter {
    async fn increment(&mut self) -> Count {
        self.count += 1; // <- plain mutation. No Mutex. No RwLock. No atomics.
        Count { count: self.count }
    }
}

#[derive(zlink::Service)]
struct CounterService(Counter);
```

That's a `&mut self` method mutating a plain field — no `Arc<Mutex<...>>` in sight. In zbus, an
interface method blocking on `&mut self` for too long famously stalls all other method calls on
that interface, and the recommended fix is interior mutability. zlink takes the opposite stance,
which we call **exterior mutability**: the `Server` drives all connections from a single task, so
at any moment at most one method handler is running, and it may freely get exclusive access to the
state. The compiler statically guarantees there is no concurrent access — no locks, no lock
contention, no deadlocks, at zero runtime cost.

"But doesn't one task limit throughput?" For the vast majority of control-plane services, no — and
the [Design for efficiency](design.html) chapter explains why this model, combined with cheap
connections and pipelining, usually comes out *ahead*. If a method genuinely needs long-running
work, spawn a task for it and stream progress back through a
[streaming method](#streaming-methods), or serve
[each connection with a service of its own](#serving-each-connection-with-a-service-of-its-own).

## Serving each connection with a service of its own

A method that waits — for a disk, a timer or another service — holds up the method calls of every
other client while it does, since the `Server` handles one call at a time. `MultiServer` makes a
service for each connection that it serves instead, with a closure that it calls with the
connection, and serves the connections concurrently: while a call on one connection waits, the calls
on the others are handled. Each service is dropped along with its connection, once the server finds
the connection closed. Like the `Server`, it spawns no tasks, and its methods still take `&mut self`
without any locks, since nothing but its connection reaches a service. The calls on each connection
are still handled one after the other, as Varlink requires.

What the connections share, the services each hold an `Rc` of, which the closure clones:

```rust,noplayground
use std::{cell::Cell, rc::Rc};

use zlink::MultiServer;
# #[derive(Debug, serde::Serialize, serde::Deserialize, zlink::introspect::Type)]
# struct Count { count: u64 }

struct Session {
    // The calls on this connection.
    calls: u64,
    // The calls on all the connections.
    all_calls: Rc<Cell<u64>>,
}

#[zlink::interface("org.zlink.Session")]
impl Session {
    async fn count(&mut self) -> Count {
        self.calls += 1;
        self.all_calls.set(self.all_calls.get() + 1);
        Count { count: self.calls }
    }
}

#[derive(zlink::Service)]
struct SessionService(Session);

# async fn example() -> Result<(), Box<dyn std::error::Error>> {
let all_calls = Rc::new(Cell::new(0));
let listener = zlink::zruntime::unix::bind("/run/org.zlink.Session")?;
let make_service = |_conn: &mut _| SessionService(Session {
    calls: 0,
    all_calls: all_calls.clone(),
});
MultiServer::new(listener, make_service).run().await?;
# Ok(())
# }
```

The calls on different connections interleave at every `.await`, so shared state that a method
changes across an `.await` can change under it, and a `RefCell` borrow must not be held across one:
a call on another connection that borrows it meanwhile panics. The connections take turns, each
having at most one call handled in a round, in which the server accepts at most one connection, so
that neither a client that keeps sending calls nor clients that keep connecting can hold up the
others. Like the `Server`, the `MultiServer` runs on the task that polls it, so a method that blocks
the thread, by computing for long rather than awaiting, still holds up every connection: spawn such
work, or run it on a thread of its own.

`MultiServer::run_until` stops it [gracefully](restarts.html), as `Server::run_until` does, and
gives back each connection with its service. The closure gets each connection, as a mutable
reference, as it's accepted, except for those that the server has
[no room for](#how-many-clients-a-server-serves). A service that needs to know more of the peer than
the closure can find out synchronously, such as its credentials, finds it out in a method, through a
`#[zlink(peer_info)]` parameter, and keeps it. Anything else that makes the services, such as a type
of your own that holds what they're made from, implements `MakeService`, and is given to
`MultiServer::from_make_service` instead.

## Several interfaces and shared state

A service with several interfaces is easier to keep in order with one type per interface, each in
a module of its own. Give each its own `interface` attribute, and make them the fields of the
struct that derives `Service`:

```rust,noplayground
mod greeter {
    #[derive(Debug, serde::Serialize, zlink::introspect::Type)]
    pub struct Greeting { greeting: String }

    pub struct Greeter;

    #[zlink::interface("org.zlink.Greeter")]
    impl Greeter {
        async fn get(&self, name: &str) -> Greeting {
            Greeting { greeting: format!("Hello {name}!") }
        }
    }
}

mod clock {
    #[derive(Debug, serde::Serialize, zlink::introspect::Type)]
    pub struct Time { seconds: u64 }

    pub struct Clock;

    #[zlink::interface("org.zlink.Clock")]
    impl Clock {
        async fn get(&self) -> Time {
            let since_epoch = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
            Time { seconds: since_epoch.as_secs() }
        }
    }
}

#[derive(zlink::Service)]
#[zlink(vendor = "The zlink project", product = "Greeter and clock", version = "1")]
struct Example {
    greeter: greeter::Greeter,
    clock: clock::Clock,
}
```

Each call goes to the interface it is for, and the standard `org.varlink.service` interface covers
them all: `GetInfo` lists every interface along with the `vendor`, `product`, `version` and `url`
from the attributes on the struct, and `GetInterfaceDescription` describes each one. Note that both
interfaces above have a method named `Get`. That's fine, as a method is told apart by the interface
it belongs to. An `impl` block is always one interface: a method can't switch to another.

Separate values can't reach each other's data. Interfaces that have to share some mark one field of
the struct with `#[zlink(state)]` and borrow it in the methods that need it, through a parameter
with the same attribute. Like `&self`, it's not a parameter on the wire:

```rust,noplayground
# #[derive(Debug, serde::Serialize, zlink::introspect::Type)]
# struct Count { count: u64 }
# #[derive(Debug, serde::Serialize, zlink::introspect::Type)]
# struct Total<'a> { name: &'a str, count: u64 }
# struct Greeter;
# #[zlink::interface("org.zlink.Greeter")]
# impl Greeter {
#     async fn greet(&self) {}
# }
struct Visits;

#[zlink::interface("org.zlink.Visits")]
impl Visits {
    async fn record(&mut self, #[zlink(state)] shared: &mut Shared) -> Count {
        shared.count += 1;
        Count { count: shared.count }
    }

    // The reply may borrow from the state.
    async fn total<'a>(&self, #[zlink(state)] shared: &'a Shared) -> Total<'a> {
        Total { name: &shared.name, count: shared.count }
    }
}

struct Shared {
    name: String,
    count: u64,
}

#[derive(zlink::Service)]
struct Example {
    #[zlink(state)]
    shared: Shared,
    visits: Visits,
    greeter: Greeter, // Needs no state, and gets none.
}
```

An interface whose methods borrow the state fits only a service that has a state of that type,
which is where the state comes from. One that doesn't fits any service, so interfaces that share
nothing need none of this. A service has at most one `#[zlink(state)]` field.

## Method errors

To return errors from methods, declare an error enum (the same `ReplyError` +
`introspect::ReplyError` pair we saw in the [client chapter](client.html#reply-errors)) and return
a `Result`:

```rust,noplayground
use zlink::{ReplyError, interface, introspect};

#[derive(Debug, ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.zlink.Counter")]
enum CounterError {
    Overflow,
}

# struct Counter { count: u64 }
# #[derive(Debug, serde::Serialize, serde::Deserialize, introspect::Type)]
# struct Count { count: u64 }
#[interface("org.zlink.Counter")]
impl Counter {
    async fn increment(&mut self) -> Result<Count, CounterError> {
        self.count = self.count.checked_add(1).ok_or(CounterError::Overflow)?;
        Ok(Count { count: self.count })
    }
}

# #[derive(zlink::Service)]
# struct CounterService(Counter);
```

An `Err` return is sent as a Varlink error reply — for the wire format, see the
[concepts chapter](concepts.html#errors). Different methods can use different error types; the
macro unifies them internally, and the description of the interface lists the errors of all of them.
It leaves out those of a type whose `#[zlink(interface = "...")]` names another interface, since
they are sent under that name. The errors of an interface have unique names, so if several types
define an error of the same name, give it the same parameters in the same order in all of them, or
rename it in one. Anything else is a *compile-time* error.

The `org.varlink.service` interface defines generic errors, which any method can return as well,
such as `InvalidParameter`, for a parameter that's out of range, or `PermissionDenied`. To return
them, give the enum a variant that holds one, marked with `#[zlink(varlink_service)]`:

```rust,noplayground
use zlink::{ReplyError, interface, introspect, varlink_service};

#[derive(Debug, ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.zlink.Counter")]
enum CounterError {
    Overflow,
    #[zlink(varlink_service)]
    Service(varlink_service::Error<'static>),
}

# struct Counter { count: u64 }
# #[derive(Debug, serde::Serialize, serde::Deserialize, introspect::Type)]
# struct Count { count: u64 }
#[interface("org.zlink.Counter")]
impl Counter {
    async fn add(&mut self, amount: u64) -> Result<Count, CounterError> {
        if amount == 0 {
            let parameter = "amount".into();
            return Err(varlink_service::Error::InvalidParameter { parameter }.into());
        }

        self.count = self.count.checked_add(amount).ok_or(CounterError::Overflow)?;
        Ok(Count { count: self.count })
    }
}

# #[derive(zlink::Service)]
# struct CounterService(Counter);
```

The variant is sent as the error that it holds, and isn't part of the description of the interface.

A zlink client receives these errors as `zlink::Error::VarlinkService`, whatever the error type of
the method, so its enum needs no such variant.

## Streaming methods

A method annotated with `#[zlink(more)]` implements Varlink's streaming — the service-side
counterpart of what D-Bus offers through signals and property-change notifications. Such a method:

* takes `more: bool` as its first parameter (after `self`) — the flag from the incoming call,
* returns a `Stream` of `Reply` values (each with `continues` set appropriately).

For a call with the `more` flag, the server sends the replies of the stream up to the final one: an
error reply, or the first reply whose `continues` isn't `Some(true)`. A call without the flag gets
the first reply alone, without `continues`, and a `oneway` call none, as the Varlink specification
requires.

The `notified::State` helper makes the most common case — "let clients monitor a value" — a
one-liner. Here's the relevant part of the FTL (faster-than-light drive 🚀) example from zlink's
test suite:

```rust,noplayground
use zlink::zruntime::notified::{self, traits::State as _};
use zlink::interface;
# #[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, zlink::introspect::CustomType)]
# struct DriveCondition { tylium_level: i64 }

struct Ftl {
    drive_condition: notified::State<DriveCondition, DriveCondition>,
}

#[interface(interface = "org.example.ftl")]
impl Ftl {
    /// When `more` is false, reply once with the current condition;
    /// when true, stream every change as it happens.
    #[zlink(more)]
    async fn get_drive_condition(&self, more: bool) -> notified::Stream<DriveCondition> {
        if more {
            self.drive_condition.stream()
        } else {
            self.drive_condition.stream_once()
        }
    }

    async fn set_drive_condition(&mut self, condition: DriveCondition) -> DriveCondition {
        self.drive_condition.set(condition).await;
        condition
    }
}
# #[derive(zlink::Service)]
# struct FtlService(Ftl);
```

Every client that called `GetDriveCondition` with the `more` flag receives a new reply whenever
`set` is called. While a stream is active, the `Server` keeps serving other calls and other
connections; the streaming connection is simply parked in the server's event loop. Once the server
finds that the client left, it drops the stream.

For full control, a streaming method can also return any custom
`impl Stream<Item = Reply<T>>` (or `Item = Result<Reply<T>, E>` to be able to emit errors
mid-stream), constructing replies with `Reply::new(...).set_continues(...)` yourself.

A client can monitor the drive condition with:

```bash
varlinkctl call --more /run/org.example.ftl org.example.ftl.GetDriveCondition '{}'
```

## Passing file descriptors

Over Unix domain sockets, messages can carry file descriptors alongside their JSON. A method
receives those of the call through a parameter marked with `#[zlink(fds)]`, a `Vec<OwnedFd>`, or an
array, such as `[OwnedFd; 2]`, for a method that takes exactly as many, and a method marked with
`#[zlink(return_fds)]` returns the ones to send along with its reply, next to the reply in a tuple.
Since the Varlink IDL has no type for file descriptors, the parameters of a call refer to them by
their index in the list, as the specification has it.

Receiving file descriptors is opt-in, as the Varlink specification has it, so that clients can't
make a service take in file descriptors that it never asked for. A service receives them only if one
of its methods takes some: the server of any other service reads from its connections without them,
and has their sockets refuse them, on Linux 6.16 and later. A method that takes an array of them is
called only with as many as the array holds: a call that comes with more or fewer gets the
`org.varlink.service.InvalidParameter` error, as the specification recommends, naming the parameter
that refers to them by their index, which the method marks with `#[zlink(fd_index)]` (the first, if
it marks several). Only their number is checked: the method still has to check that each index that
it's called with is within the array. When a method takes a `Vec`, only the method knows how many to
expect, so it has to check their number itself, and can return `InvalidParameter` if it's wrong (see
[Method errors](#method-errors)).

A method can return file descriptors that it owns, such as a `Vec<OwnedFd>`, which zlink closes once
it has sent them, or ones that the service keeps, borrowed from the interface or from the service's
state:

```rust,noplayground
use std::{
    fs::File,
    os::fd::{AsFd, BorrowedFd},
};
use zlink::interface;
# #[derive(Debug, serde::Serialize, serde::Deserialize, zlink::introspect::Type)]
# struct Region { fd: u32 }

struct Memory {
    /// The memory that the service shares with its clients.
    region: File,
}

#[interface("org.zlink.Memory")]
impl Memory {
    /// The memory to map, as the file descriptor at the index `fd`.
    #[zlink(return_fds)]
    async fn map(&self) -> (Region, [BorrowedFd<'_>; 1]) {
        (Region { fd: 0 }, [self.region.as_fd()])
    }
}
# #[derive(zlink::Service)]
# struct MemoryService(Memory);
```

zlink sends a duplicate of a borrowed file descriptor, which it makes as it queues the reply. To
send one without duplicating it, share it instead: keep the file in an `Arc`, and return clones of
the `Arc`, such as a `Vec<Arc<File>>`, which zlink holds until it has sent them. That's also how
the replies of a [streaming method](#streaming-methods) send file descriptors that the service
keeps, since the stream can't borrow from the interface. [`Fd`] describes the kinds of file
descriptors that can be sent.

On Linux, the server waits until a client has read the file descriptors of a reply before it sends
that client another one. It serves the other clients meanwhile. With Tokio, the runtime needs its
timers for that. Without them, the server panics at the first reply with file descriptors.
`#[tokio::main]` and `zlink::tokio::block_on` enable them. If you build the runtime yourself, call
[`enable_all`].

## Upgrading connections

Some calls are better served by a protocol other than JSON messages, for example to stream large
amounts of data or to pass file descriptors around. That's what the `upgrade` flag of a call is
for: it asks for the connection to be taken over by a custom protocol after the call. The service
confirms the upgrade with a single successful reply, after which neither side speaks Varlink on the
connection anymore. An error reply refuses the upgrade instead, and the connection remains a
Varlink one.

A service marks the methods that upgrade their connections with `#[zlink(upgrade)]`. Along with its
reply, such a method returns the state that takes the upgraded connection over: a value of a type
that implements `TakeOver`, whose `take_over` method gets the socket of the connection and returns
the future that speaks the new protocol over it. Here's a service that sends a blob over the
connection it upgrades:

```rust,noplayground
use serde::Serialize;
use std::os::fd::OwnedFd;
use zlink::{
    connection::socket::{Socket, WriteHalf},
    interface, introspect,
    service::{TakeOver, Upgraded},
};

#[derive(Debug, Serialize, introspect::Type)]
struct Download {
    size: u64,
}

struct Blobs {
    blob: Vec<u8>,
}

#[interface("org.example.Blobs")]
impl Blobs {
    /// Replies with the size of the blob, which is then sent over the upgraded connection.
    #[zlink(upgrade)]
    async fn download(&self) -> (Download, SendBlob) {
        let blob = self.blob.clone();
        let download = Download {
            size: blob.len() as u64,
        };

        (download, SendBlob(blob))
    }
}
# #[derive(zlink::Service)]
# struct BlobsService(Blobs);

struct SendBlob(Vec<u8>);

impl<Sock> TakeOver<Sock> for SendBlob
where
    Sock: Socket,
{
    async fn take_over(self, socket: Upgraded<Sock>) {
        let (_read, mut write) = socket.split();
        let fds = &[] as &[OwnedFd];
        let _ = write
            .write_all(&self.0, fds, #[cfg(target_os = "linux")] None)
            .await;
    }
}
```

Some things to note:

* The state carries what the new protocol needs from the call, like the blob above, so the service
  doesn't have to store anything for it. `take_over` gets the socket of the upgraded connection, an
  `Upgraded<Sock>`, and returns the future that speaks the new protocol over it. The `Server` polls
  the future along with all the other connections until it completes, so it doesn't need a task of
  its own. The future can't borrow from the service though, since the server keeps calling into the
  service meanwhile: move what it needs into the state.
* An `Upgraded<Sock>` is a `Socket` itself, and `split` gives the halves to read from and write to.
  The client doesn't have to wait for the reply before it starts talking the new protocol, so the
  server may have read some of its data along with the call: the read half returns that data first.
* The future is `Send` whenever the state and the futures of the socket are, so a server with
  upgrade methods can be `Send` as well, once the [compiler bug](#-serverrun-and-tokiospawn) that
  keeps `Server::run` from being `Send` is fixed.
* All the upgrade methods return the same type of state. To upgrade to several protocols, make it
  an enum with a variant for each, whose `take_over` matches on itself.
* The reply confirming the upgrade has already been sent by the time the state takes over, so it
  can't refuse the upgrade anymore. Do the checks that the upgrade depends on, e.g. of the peer's
  credentials, in the upgrade method instead, using a `#[zlink(peer_info)]` parameter, and return an
  error to refuse the upgrade.
* The socket of the upgraded connection stays as the server set it up for the service: it passes
  file descriptors if a method of the service takes some, and refuses them otherwise, where the
  kernel can. So the new protocol of such a service gets file descriptors with no further step. On
  a socket that refuses them, a protocol that takes them has the socket pass them, with
  `set_pass_fds(true)` on the read half, before the client sends any. The specification puts the
  new protocol under the same opt-in rules for file descriptors as Varlink itself.
* The `interface` macro refuses what wouldn't make sense, without calling the method: a call to an
  upgrade method that doesn't ask for an upgrade gets the `ExpectedUpgrade` error that systemd's
  services reply with as well, and a call that asks for an upgrade of any other method gets the
  standard `InvalidParameter` error naming `upgrade`. One-way calls to an upgrade method aren't
  served either, since they can't get a reply that confirms the upgrade. Upgrade methods can't be
  combined with `#[zlink(more)]`, since a single reply confirms an upgrade, or
  `#[zlink(return_fds)]`: pass file descriptors over the upgraded connection instead.

On the client side, mark the proxy method with `#[zlink(upgrade)]` too. If the call returns a
successful reply, the upgrade is confirmed and the socket can be taken out of the connection. The
connection reads from the socket in chunks, so the reply may well come with the beginning of the new
protocol's data: the read half that `into_read_half` returns hands it out first, ahead of what is
left to read from the socket.

```rust,noplayground
use zlink::{connection::socket::ReadHalf, proxy};
# #[derive(Debug, serde::Deserialize)]
# struct Download { size: u64 }
# #[derive(Debug, zlink::ReplyError)]
# #[zlink(interface = "org.example.Blobs")]
# enum BlobError { NotFound }

#[proxy("org.example.Blobs")]
trait BlobsProxy {
    #[zlink(upgrade)]
    async fn download(&mut self) -> zlink::Result<Result<Download, BlobError>>;
}

async fn download(
    mut conn: zlink::zruntime::unix::Connection,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let download = conn.download().await?.map_err(|e| format!("{e:?}"))?;

    // The upgrade is confirmed so the connection doesn't speak Varlink anymore.
    let (read, _write) = conn.split();
    let mut read = read.into_read_half();
    let mut blob = Vec::new();
    let mut buf = [0; 4096];
    while (blob.len() as u64) < download.size {
        let len = read.read(&mut buf).await?.bytes_read();
        if len == 0 {
            return Err("the connection was closed before the blob was received".into());
        }
        blob.extend_from_slice(&buf[..len]);
    }

    Ok(blob)
}
```

An error reply means the service refused the upgrade, which leaves a working Varlink connection.
That is why proxy upgrade methods take `&mut self`, and why the data of the new protocol is best
not sent before the reply has confirmed the upgrade: it would break the Varlink connection if the
upgrade is refused. If you give up on the call before its reply comes, e.g. after a timeout, you
can't tell which protocol the connection speaks, so drop the connection as well.

## Introspection for free

The `Service` derive implements the standard `org.varlink.service` interface for you:

* **`GetInfo`** returns the service metadata you declare on the struct:

  ```rust,noplayground
  # struct Ftl;
  # #[derive(Debug, serde::Serialize, serde::Deserialize, zlink::introspect::Type)]
  # struct Speed { speed: i64 }
  # #[zlink::interface("org.example.ftl")]
  # impl Ftl {
  #     async fn get_speed(&self) -> Speed { Speed { speed: 42 } }
  # }
  #[derive(zlink::Service)]
  #[zlink(
      vendor = "The FTL project",
      product = "FTL-capable Spaceship 🚀",
      version = "1",
      url = "https://example.org/ftl",
  )]
  struct FtlService(Ftl);
  ```

* **`GetInterfaceDescription`** returns the IDL of any implemented interface, generated at compile
  time from your method signatures.
* Calls to unknown methods or interfaces automatically get the standard `MethodNotFound` /
  `InterfaceNotFound` error replies, the former naming the method that was called.
* Calls with parameters that don't fit their method, such as one that it doesn't have, get the
  standard `InvalidParameter` error reply, naming the parameter.

## Socket activation and inherited sockets

Beyond `unix::bind`, a `Listener` can be created from an inherited file descriptor via
`TryFrom<OwnedFd>` — handy for systemd socket activation (`Accept=no`). For the `Accept=yes` style
(and `varlinkctl`'s `exec:` addresses), where the process is handed a single already-connected
socket, `ReadyListener` wraps that one connection; `Server::run` then serves it and returns cleanly
when the client disconnects.

## Discoverable sockets

On Linux, zlink tags every socket it creates with a `user.varlink` extended attribute, following
the convention systemd's `sd-varlink` established in v262: the socket inode `bind` creates is
marked `entrypoint`, the listener itself `listen`, connected client sockets `client` and accepted
ones `server`. This is what lets `varlinkctl list-sockets` enumerate the Varlink services on a
system, and what future eBPF-based tracing of Varlink traffic will key on. Tagging is best effort:
kernels older than Linux 7.1 do not allow extended attributes on sockets and are silently tolerated.
Extended attributes are only readable by users who may read the inode itself, so a restrictive
umask at `bind` time also hides the tag from other users. Like `sd-varlink`, zlink only tags the
inode when `bind` was given an absolute path; listeners adopted from a file descriptor or bound
to a relative path only get the `listen` tag, since their inode cannot be located safely.

The inode appears in the file system as soon as `bind` creates it, but clients can only connect
to the socket once it listens, so a client that waits for the inode to appear, watching the file
system with `inotify(7)`, may try too early. Once the listener is tagged, zlink hence updates the
timestamps of the inode, on Linux, as the [Varlink specification][uapi-listening] recommends:
clients retry on the change of attributes that this reports. As with the `entrypoint` tag, only the
inode of an absolute path is updated.

A service can publish attributes of its own on its entrypoint inode with `Listener::set_xattr`, so
that clients and tooling learn something about it before connecting. systemd's user database, for
instance, reads `user.userdb.uid` and friends to skip providers that cannot serve a query. The
method is part of the `Listener` trait and, like the attributes themselves, only exists on Linux.
It fails with `Unsupported` for listeners without a socket of their own such as `ReadyListener`,
and with `InvalidInput` for a listener adopted from a file descriptor or bound to a relative path,
whose entrypoint inode is unknown.

```rust,noplayground
# use zlink::Listener as _;
# fn example() -> Result<(), Box<dyn std::error::Error>> {
let listener = zlink::zruntime::unix::bind("/run/user/1000/io.example.Accounts")?;
#[cfg(target_os = "linux")]
if let Err(e) = listener.set_xattr("user.userdb.uid", "1000-1999") {
    eprintln!("could not publish the UID range: {e}");
}
# Ok(())
# }
```

## Under the hood: the `Service` and `Interface` traits

The `zlink::Service` trait is what a `Server` serves. Its `handle` method receives each incoming
`Call` and returns a `MethodReply` (single reply, error, stream, or upgrade). An upgrade reply comes
with a value of the trait's `Upgrade` type, which implements `TakeOver` to take the connection over
once the reply is sent. You can implement the trait by hand for maximum control — the generated
introspection then becomes your responsibility, and so does `RECEIVES_FDS`, which a service with
methods that take file descriptors sets to `true`, for its server to have its connections receive
them — but for nearly all services, the two macros are the way to go.

`service::Interface` is the `Service` trait for a single interface, which also gets the state that
the interfaces share. The `interface` macro implements it for the type of the `impl` block: it
generates the call type that the methods deserialize from, the dispatch to the methods, the IDL
description, and the `Upgrade` type, which it sets to the state that the upgrade methods return, and
to `()`, which just closes the connection, if there are none. It also sets `RECEIVES_FDS` if a
method takes file descriptors. `#[derive(Service)]` implements `Service` for the struct that holds
the interfaces, by handing every call to the field it is for, and answering the calls of
`org.varlink.service` itself.

[rustc-100013]: https://github.com/rust-lang/rust/issues/100013
[`LocalSet`]: https://docs.rs/tokio/latest/tokio/task/struct.LocalSet.html
[`LocalRuntime`]: https://docs.rs/tokio/latest/tokio/runtime/struct.LocalRuntime.html
[`Fd`]: https://docs.rs/zlink/latest/zlink/struct.Fd.html
[`enable_all`]: https://docs.rs/tokio/latest/tokio/runtime/struct.Builder.html#method.enable_all
[uapi-listening]: https://uapi-group.org/specifications/specs/varlink/#listening-sockets-and-access-control
