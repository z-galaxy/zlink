# Writing a client proxy

<!-- toc -->

In this chapter, we are going to see how to write a convenient, type-safe client for a Varlink
service using the `proxy` attribute macro.

To make this learning "hands-on", we are going to talk to a real service: `systemd-resolved`, the
DNS resolver service of systemd, which exposes the `io.systemd.Resolve` Varlink interface.

Let's start by playing with the service from the shell with [`varlinkctl`]:

```bash
varlinkctl call /run/systemd/resolve/io.systemd.Resolve \
  io.systemd.Resolve.ResolveHostname '{"name": "systemd.io", "family": 2}'
```

You should get something like:

```json
{
        "addresses" : [
                {
                        "ifindex" : 2,
                        "family" : 2,
                        "address" : [ 185, 199, 111, 153 ]
                }
        ],
        "name" : "systemd.io",
        "flags" : 1048577
}
```

This command shows us all the elements of a Varlink method call:

- **address**: the path of the socket the service listens on
  (`/run/systemd/resolve/io.systemd.Resolve`).
- **method**: the fully-qualified method name — interface (`io.systemd.Resolve`) + method
  (`ResolveHostname`).
- **parameters**: a JSON object. Since the wire format *is* JSON, what you type is exactly what the
  service receives.

We saw in the [previous chapter](connection.html#low-level-method-calls) how to make such a call
with the low-level `Connection` API. It works, but declaring method enums and matching up reply
types by hand is verbose and error-prone. Let's have a macro do it for us.

## Trait-derived proxy

The `proxy` attribute macro takes a trait declaration and implements it **directly on
`Connection`**:

```rust,no_run
use serde::Deserialize;
use zlink::{proxy, ReplyError};

#[proxy("io.systemd.Resolve")]
trait ResolveProxy {
    async fn resolve_hostname(
        &mut self,
        name: &str,
    ) -> zlink::Result<Result<ResolveHostnameReply, ResolveError>>;
}

#[derive(Debug, Deserialize)]
struct ResolveHostnameReply {
    addresses: Vec<ResolvedAddress>,
}

#[derive(Debug, Deserialize)]
struct ResolvedAddress {
    family: i32,
    address: Vec<u8>,
}

#[derive(Debug, ReplyError)]
#[zlink(interface = "io.systemd.Resolve")]
enum ResolveError {
    NoNameServers,
    NoSuchResourceRecord,
    QueryTimedOut,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    zlink::zruntime::block_on(run())
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut conn = zlink::zruntime::unix::connect("/run/systemd/resolve/io.systemd.Resolve").await?;

    // The proxy methods are available directly on the connection.
    match conn.resolve_hostname("systemd.io").await? {
        Ok(reply) => println!("{:?}", reply.addresses),
        Err(e) => eprintln!("lookup failed: {e:?}"),
    }

    Ok(())
}
```

If you're coming from zbus, notice what's *missing* here: there is no proxy object. In zbus you
create a `Proxy` value that wraps a (shared) connection; in zlink the generated trait is
implemented for `Connection<S>` itself, so once the trait is in scope, you call interface methods
directly on your connection. A connection *is* a client. (The flip side: since the trait needs to
be in scope, be mindful of what you import — two traits declaring the same method name will require
disambiguation.)

The snake_case method names are automatically converted to PascalCase for the wire format
(`resolve_hostname` → `ResolveHostname`). Use `#[zlink(rename = "...")]` on a method when the
default mapping doesn't fit.

A proxy method must:

- take `&mut self` (remember: exclusive access, no locks — see
  [Design for efficiency](design.html)),
- return `zlink::Result<Result<ReplyParams, ReplyError>>` — the same nested-`Result` shape we met
  in the previous chapter: transport-level errors on the outside, method errors from the service on
  the inside — or, for a method that can't fail, just `zlink::Result<ReplyParams>`, which turns any
  unexpected error reply into a `zlink::Error`,
- use types that implement `Serialize` and `Debug` for the parameters sent as JSON (all but the
  `#[zlink(fds)]` ones, [below](#other-method-attributes)), and types that implement `Deserialize`
  and `Debug` for the reply and the error.

Reply types may borrow from the connection's read buffer for zero-copy deserialization — just give
them a lifetime parameter (e.g. `Result<Status<'_>, MyError<'_>>`). We used owned types (`Vec<u8>`)
above for simplicity.

## Reply errors

The `ReplyError` derive macro maps a Rust enum to Varlink error replies of an interface. The
mandatory `interface` attribute provides the reverse-domain prefix; the variant name is the error
name; named fields become the error's parameters:

```rust,noplayground
use zlink::ReplyError;

#[derive(Debug, ReplyError)]
#[zlink(interface = "org.example.ftl")]
enum FtlError {
    // -> {"error": "org.example.ftl.NotEnoughEnergy"}
    NotEnoughEnergy,
    // -> {"error": "org.example.ftl.ParameterOutOfRange", "parameters": {"field": "..."}}
    ParameterOutOfRange { field: String },
}
```

Variant and field names can be adjusted with `#[zlink(rename = "...")]` / `rename_all`, and string
fields can borrow zero-copy with `#[zlink(borrow)]` on a `Cow<'_, str>` field. Tuple variants are
not supported — Varlink error parameters are named, so use struct variants.

The errors of the `org.varlink.service` interface, such as `MethodNotFound`, are returned in the
outer `Result` instead, as `zlink::Error::VarlinkService`. So are the errors that the reply error
type doesn't know, e.g. one that a newer version of the service added, as
`zlink::Error::UnknownErrorReply` with the name of the error.

## Streaming calls

Where D-Bus has signals and properties-changed notifications, Varlink has
[`more` calls](concepts.html#method-calls): a single call that yields a stream of replies. On the
proxy side, mark the method with `#[zlink(more)]` and return a `Stream`:

```rust,noplayground
use futures_util::Stream;
use zlink::proxy;
# #[derive(Debug, serde::Deserialize)]
# struct DriveCondition { state: String }
# #[derive(Debug, zlink::ReplyError)]
# #[zlink(interface = "org.example.ftl")]
# enum FtlError { NotEnoughEnergy }

#[proxy("org.example.ftl")]
trait FtlProxy {
    #[zlink(more)]
    async fn monitor_drive_condition(
        &mut self,
    ) -> zlink::Result<impl Stream<Item = zlink::Result<Result<DriveCondition, FtlError>>>>;
}
```

Each stream item is one reply. Note that the reply and error types of a streaming method must be
owned (`DeserializeOwned`): the connection's read buffer is reused from one stream item to the
next, so borrowed data can't outlive a single iteration.

The stream isn't `Unpin`, so it has to be pinned to be polled, e.g. with `std::pin::pin!`, or
boxed with [`StreamExt::boxed`], or [`StreamExt::boxed_local`] if it isn't `Send`, which also gives
it a type that can be named, e.g. to keep it in a struct. It's `Send` if the connection and the
futures of its socket are, so a task that holds it across an `.await` can be spawned on a
multi-threaded runtime. The Unix sockets of zlink's runtimes all are, but for those on zruntime's
`LocalRuntime`, such as the ones that `connect_local` and `bind_local` make, which stay on their
thread.

A streaming call occupies its connection until the service has sent the last reply, even if you
drop the stream before that (see [below](#giving-up-on-a-call)). The idiomatic pattern is therefore
to dedicate a connection to each subscription and open another one for your request/response
traffic. Connections are cheap — this is the Varlink way. ✨

## Giving up on a call

To stop waiting for a call, e.g. after a timeout, drop its future, or the stream of its replies. You
can go on using the connection, but Varlink has no way to cancel a call: the service still handles
it, and sends its replies before those to your later calls. A later call therefore waits for these
first, and discards them, and is only sent after that. So if you try a call again after each
timeout, the tries don't pile up in the service: one that you give up on while it still waits is
never made. The service can still handle any other, though, so the call can take effect more than
once.

A streaming call and the calls of a [chain](pipelining.html) are sent without waiting for the
replies to earlier calls, so tries of these do pile up: only their own replies wait for the earlier
ones. A `oneway` call, which gets no reply, doesn't wait.

Drop the connection as well, and open another one, if:

- you don't want to wait for the replies, or they have no end, as those to a subscription. That's
  how a client tells a service that it's no longer interested, though the calls that it sent can
  still take effect.
- the call asks for an [upgrade](service.html#upgrading-connections). The service may have accepted
  it by then, and take whatever you send next for data of the other protocol.

## Other method attributes

- `#[zlink(oneway)]`: fire-and-forget; the method must return `zlink::Result<()>` since there is no
  reply at all.
- `#[zlink(rename = "...")]` on a parameter: customize the wire name of that parameter.
- `#[zlink(fds)]` on a parameter: pass file descriptors along with the call. They can be owned,
  borrowed or shared, so the caller can keep them: the parameter can be any collection of
  [`Fd`]s, or of what converts into one, such as `Vec<OwnedFd>`, `[BorrowedFd<'_>; _]` or
  `Vec<Arc<File>>`. `#[zlink(return_fds)]` on the method makes it also return the descriptors
  that came with the reply, as a `Vec<OwnedFd>`: whether the service sent them owned, borrowed
  or shared, the caller receives file descriptors of its own, which it closes by dropping them.
  As on D-Bus, the convention is for the JSON parameters to carry *indexes* into the descriptor
  array. As the Varlink specification has it, the connection receives file descriptors only for
  the methods marked with `#[zlink(return_fds)]`: those that come with other replies are closed.
- `#[zlink(upgrade)]`: ask for the connection to be upgraded to another protocol. See
  [Upgrading connections](service.html#upgrading-connections).
- Methods can be generic over their parameter types, with the usual `Serialize` bounds.

## Pipelining

The macro additionally generates a `chain_<method>` variant of every method with owned reply types,
letting you batch several calls into a single write and read the replies as a stream. That deserves
its own chapter: see [Pipelining method calls](pipelining.html).

## Generating the proxy from IDL

If the service you're binding publishes its IDL (via introspection or as a `.varlink` file), you
don't have to write any of the above by hand — [`zlink-codegen`](introspection.html#code-generation)
can generate the trait, types, and error enums for you.

[`varlinkctl`]: https://www.freedesktop.org/software/systemd/man/latest/varlinkctl.html
[`StreamExt::boxed`]: https://docs.rs/futures-util/latest/futures_util/stream/trait.StreamExt.html#method.boxed
[`StreamExt::boxed_local`]: https://docs.rs/futures-util/latest/futures_util/stream/trait.StreamExt.html#method.boxed_local
[`Fd`]: https://docs.rs/zlink/latest/zlink/struct.Fd.html
