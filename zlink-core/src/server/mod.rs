#[cfg(all(feature = "handover", target_os = "linux"))]
mod handover;
mod in_turn;
pub(crate) mod listener;
mod multi;
mod replies;
pub mod service;

#[cfg(feature = "service")]
#[doc(hidden)]
pub mod dispatch;
#[cfg(feature = "idl")]
mod interface;
mod upgrade;

use alloc::{boxed::Box, vec::Vec};
use core::{
    fmt::Debug,
    future::{Future, poll_fn},
    pin::{Pin, pin},
    sync::atomic::{AtomicBool, Ordering},
    task::{Context, Poll},
};
use futures_util::{FutureExt, StreamExt};
use in_turn::poll_in_turn;
pub use multi::{MakeService, MultiServer, MultiStopped, Unsaved};
use replies::{Replies, Unfinished};
use serde::Serialize;
use service::{MethodReply, ReplyStreamItem, TakeOver, Upgraded};

use crate::{Connection, Reply, call::Incoming, connection::Socket, varlink_service};

/// A server.
///
/// The server listens for incoming connections and handles method calls using a service. It handles
/// one method call at a time, so that the methods of the service can take `&mut self` without any
/// locks, and a method that takes a while to reply holds up the method calls on all the other
/// connections meanwhile. [`MultiServer`] serves each connection with a service of its own instead,
/// so that the connections are served concurrently.
#[derive(Debug)]
pub struct Server<Listener, Service>
where
    Listener: listener::Listener,
{
    listener: Listener,
    service: Service,
    /// The connections to serve along with those that the listener accepts.
    connections: Vec<Connection<Listener::Socket>>,
}

impl<Listener, Service> Server<Listener, Service>
where
    Listener: listener::Listener,
    Service: service::Service<Listener::Socket>,
{
    /// Create a new server that serves `service` to incoming connections from `listener`.
    ///
    /// As it runs, the server has its listener and the connections that it serves take file
    /// descriptors only if the service receives them (see `Service::RECEIVES_FDS`, `std` only).
    pub fn new(listener: Listener, service: Service) -> Self {
        Self {
            listener,
            service,
            connections: Vec::new(),
        }
    }

    /// Serve `connections` too, along with those that the listener accepts.
    ///
    /// These are connections that something else served before, such as a server that stopped
    /// (see [`Server::run_until`]), which may have read method calls off them that it didn't
    /// handle: the server handles those first. Before anything else, it writes what they still have
    /// to write, such as the rest of a reply that a stopped server interrupted. It sets them up to
    /// take file descriptors as the service does, whatever they were set up for before.
    pub fn with_connections<Connections>(mut self, connections: Connections) -> Self
    where
        Connections: IntoIterator<Item = Connection<Listener::Socket>>,
    {
        self.connections.extend(connections);

        self
    }

    /// Run the server.
    ///
    /// The server serves each connection until it's closed, unless its upgrade to another protocol
    /// is confirmed: its socket is then handed over to the state that came with the reply (see
    /// [`TakeOver`]), and the server polls the future serving it instead, until it completes. If
    /// the listener stops accepting connections, the server returns once it's done with all of
    /// them, including the upgraded ones. [`Server::run_until`] stops it gracefully instead.
    ///
    /// # Caveats
    ///
    /// Due to [a bug in the rust compiler][abrc], the future returned by this method can not be
    /// treated as `Send`, even if all the specific types involved are `Send`. A major consequence
    /// of this fact unfortunately, is that it can not be spawned in a task of a multi-threaded
    /// runtime. For example, you can not currently do `tokio::spawn(server.run())`.
    ///
    /// Fortunately, there are easy workarounds for this. You can either:
    ///
    /// * Use a thread-local runtime (for example [`tokio::runtime::LocalRuntime`] or
    ///   [`tokio::task::LocalSet`]) to run the server in a local task, perhaps in a separate
    ///   thread.
    /// * Use some common API to run multiple futures at once, such as [`futures::select!`] or
    ///   [`tokio::select!`].
    ///
    /// Most importantly, this is most likely a temporary issue and will be fixed in the future. 😊
    ///
    /// [abrc]: https://github.com/rust-lang/rust/issues/100013
    /// [`tokio::runtime::LocalRuntime`]: https://docs.rs/tokio/latest/tokio/runtime/struct.LocalRuntime.html
    /// [`tokio::task::LocalSet`]: https://docs.rs/tokio/latest/tokio/task/struct.LocalSet.html
    /// [`futures::select!`]: https://docs.rs/futures/latest/futures/macro.select.html
    /// [`tokio::select!`]: https://docs.rs/tokio/latest/tokio/macro.select.html
    pub async fn run(self) -> crate::Result<()> {
        self.run_until(core::future::pending()).await?;

        Ok(())
    }

    /// Run the server until `stop` completes, and then stop it gracefully.
    ///
    /// The server serves its connections as [`Server::run`] does until `stop` completes. It checks
    /// `stop` between method calls, so that the calls in progress are handled first, and while it
    /// waits to write to a client, so that a client that doesn't read its replies can't block the
    /// shutdown. It then stops accepting connections and reading method calls, and returns its
    /// listener, its service and the connections that it served, each between two method calls
    /// (see [`Stopped`]). Dropping them shuts the server down, and serving them again continues
    /// from where it stopped, as another server does that is given the connections (see
    /// [`Server::with_connections`]): the method calls that the server read but didn't handle stay
    /// in their connections, and so does the unwritten part of an interrupted reply, which is
    /// written first. The connections whose replies still stream, and those that were upgraded to
    /// another protocol, are closed, as nothing generic can continue them.
    ///
    /// A write is interrupted whenever it has to wait for the client, as it does for a reply larger
    /// than the socket buffer, even if the client is reading. Dropping the connection then loses
    /// the rest of the reply, so flush the connections before dropping them (see
    /// [`Connection::flush`]), with a timeout of your choice.
    ///
    /// If the listener stops accepting connections, the server returns once it's done with all of
    /// them, as [`Server::run`] does, without any connection to give back.
    ///
    /// # Caveats
    ///
    /// As for [`Server::run`], the returned future can't be treated as `Send`.
    pub async fn run_until<Stop>(self, stop: Stop) -> crate::Result<Stopped<Listener, Service>>
    where
        Stop: Future<Output = ()>,
    {
        let Self {
            mut listener,
            mut service,
            connections,
        } = self;
        Service::set_up_listener(&listener);
        let connections = Self::serve(&mut listener, &mut service, connections, stop).await?;

        Ok(Stopped {
            listener,
            service,
            connections,
        })
    }

    /// Serve `connections`, along with those that `listener` accepts, with `service` until `stop`
    /// completes or the listener and all of the connections are closed, and give back the
    /// connections that are between two method calls by then.
    async fn serve<Stop>(
        listener: &mut Listener,
        service: &mut Service,
        connections: Vec<Connection<Listener::Socket>>,
        stop: Stop,
    ) -> crate::Result<Vec<Connection<Listener::Socket>>>
    where
        Stop: Future<Output = ()>,
    {
        let stop = pin!(stop);
        let mut stop = stop.fuse();
        let mut stopped = false;
        // Whether the reads below are to give their connections back. They borrow it, so a `Cell`
        // would rule out that the future of the server is `Send`, which only a bug of the compiler
        // does as it is (see `Server::run`).
        let give_back = AtomicBool::new(false);
        // The futures that read the next method call on each connection, and hold it meanwhile.
        // Like the one that accepts the next connection, they're kept while the server handles the
        // calls on other connections, as a new one starts with a system call on the sockets of some
        // runtimes.
        let mut reads = Vec::with_capacity(connections.len());
        for mut conn in connections {
            Service::take_in(&mut conn);
            // Once stopped, the server returns the remaining connections as they are.
            if !stopped {
                match unless_stopped(conn.flush(), &mut stop).await {
                    Some(Ok(())) => (),
                    Some(Err(e)) => {
                        warn!("Error writing to client {}: {:?}", conn.id(), e);
                        continue;
                    }
                    None => stopped = true,
                }
            }
            reads.push(Box::pin(read_call(Box::new(conn), &give_back)));
        }
        let mut accepting = pin!(accept(listener).fuse());
        let mut listener_closed = false;
        let mut reply_streams = Vec::<ReplyStream<Service::ReplyStream, Listener::Socket>>::new();
        // The futures serving the upgraded connections.
        let mut upgrades = Vec::new();
        // The read and the reply stream to poll first, so that they take turns.
        let mut next_read = 0;
        let mut next_reply_stream = 0;

        while !stopped {
            if listener_closed
                && reads.is_empty()
                && reply_streams.is_empty()
                && upgrades.is_empty()
            {
                break;
            }

            let reading =
                poll_fn(|cx| poll_in_turn(&mut reads, next_read, |read| read.as_mut().poll(cx)));
            let replying = poll_fn(|cx| {
                poll_in_turn(&mut reply_streams, next_reply_stream, |replies| {
                    replies.stream.poll_next_unpin(cx)
                })
            });

            futures_util::select_biased! {
                // 0. Stop, which comes first so that nothing more is taken once it's time to.
                () = stop => stopped = true,
                // 1. Accept a new connection.
                (listener, conn) = accepting => {
                    match conn? {
                        Some(mut conn) => {
                            Service::take_in(&mut conn);
                            reads.push(Box::pin(read_call(Box::new(conn), &give_back)));
                        }
                        None => listener_closed = true,
                    }
                    accepting.set(accept(listener).fuse());
                }
                // 2. Serve the upgraded connections. They come before the method calls so that
                // they're polled even if there's always a method call to handle.
                () = poll_fn(|cx| poll_upgrades(&mut upgrades, cx)).fuse() => (),
                // 3. Handle the method calls read from the connections.
                (idx, (mut conn, read)) = reading.fuse() => {
                    next_read = idx + 1;
                    let mut next = match read {
                        Ok(()) => {
                            let handling = handle_next(&mut conn, service);
                            while_serving_upgrades(handling, &mut upgrades).await
                        }
                        Err(e) => {
                            debug!("Error reading from client {}: {:?}", conn.id(), e);
                            None
                        }
                    };
                    if next.is_some() {
                        // Write the reply, unless the server stops first, so that a client that
                        // doesn't read it can't block the shutdown.
                        let writing = unless_stopped(conn.flush(), &mut stop);
                        match while_serving_upgrades(writing, &mut upgrades).await {
                            Some(Ok(())) => (),
                            Some(Err(e)) => {
                                warn!("Error writing to client {}: {:?}", conn.id(), e);
                                next = None;
                            }
                            None => stopped = true,
                        }
                    }

                    match next {
                        Some(NextStep::Receive) => {
                            reads[idx].set(read_call(conn, &give_back));
                            continue;
                        }
                        Some(NextStep::Stream(stream)) => {
                            reply_streams.push(ReplyStream::new(stream, conn));
                        }
                        // The socket is handed over only once the reply that confirms the upgrade
                        // was written in full.
                        Some(NextStep::Upgrade(state)) if !stopped => {
                            let id = conn.id();
                            trace!("Client {} upgraded, handing over its socket", id);
                            let serving = state.take_over(Upgraded::new(*conn));
                            upgrades.push(Box::pin(async move {
                                serving.await;
                                trace!("Done serving upgraded client {}", id);
                            }));
                        }
                        Some(NextStep::Upgrade(_)) => debug!(
                            "Stopped before confirming the upgrade of client {}, closing it",
                            conn.id()
                        ),
                        Some(NextStep::Close) | None => (),
                    }
                    // The server reads no more calls from the connection, for now or for good.
                    let _read = reads.swap_remove(idx);
                }
                // 4. Read replies from the reply streams and send them off.
                (idx, item) = replying.fuse() => {
                    next_reply_stream = idx + 1;
                    let conn = &mut reply_streams[idx].conn;
                    let id = conn.id();

                    match item {
                        Some(Ok(item)) => {
                            let sending = async {
                                enqueue_item(conn, item)?;

                                conn.flush().await
                            };
                            // Write the reply, unless the server stops first, which closes the
                            // connection anyway.
                            let sending = unless_stopped(sending, &mut stop);
                            match while_serving_upgrades(sending, &mut upgrades).await {
                                Some(Ok(())) => (),
                                Some(Err(e)) => {
                                    warn!("Error writing to client {}: {:?}", id, e);
                                    reply_streams.swap_remove(idx);
                                }
                                None => stopped = true,
                            }
                        }
                        Some(Err(Unfinished)) => {
                            warn!(
                                "The replies to client {} ended without the final one, closing it",
                                id
                            );
                            reply_streams.swap_remove(idx);
                        }
                        None => {
                            trace!("Stream closed for client {}", id);
                            let ReplyStream { conn, .. } = reply_streams.swap_remove(idx);
                            reads.push(Box::pin(read_call(conn, &give_back)));
                        }
                    }
                }
            }
        }
        if stopped {
            debug!(
                "Stopping the server, giving back {} connections and closing {} that stream \
                 replies or were upgraded",
                reads.len(),
                reply_streams.len() + upgrades.len(),
            );
        }
        give_back.store(true, Ordering::Relaxed);
        let mut connections = Vec::with_capacity(reads.len());
        for read in reads {
            let (conn, _) = read.await;
            connections.push(*conn);
        }

        Ok(connections)
    }
}

/// What a server gives back as it stops (see [`Server::run_until`]).
#[derive(Debug)]
#[non_exhaustive]
pub struct Stopped<Listener, Service>
where
    Listener: listener::Listener,
{
    /// The listener, which has accepted no more connections since the server stopped.
    pub listener: Listener,
    /// The service.
    pub service: Service,
    /// The connections that the server served, each between two method calls. They keep the method
    /// calls that the server read but didn't handle, and the unwritten part of an interrupted
    /// reply (see [`Server::run_until`]).
    pub connections: Vec<Connection<Listener::Socket>>,
}

/// How a server sets its listener and the connections that it serves up for a service: their peers
/// can pass file descriptors only if the service receives them (see `Service::RECEIVES_FDS`, `std`
/// only).
trait SetUp<Sock>: service::Service<Sock>
where
    Sock: Socket,
{
    /// Set `listener` up for the connections of the service.
    ///
    /// A listener that fails to refuse file descriptors is no reason not to serve: the connections
    /// receive none all the same (see [`SetUp::take_in`]).
    fn set_up_listener<Listener>(listener: &Listener)
    where
        Listener: listener::Listener<Socket = Sock>,
    {
        #[cfg(feature = "std")]
        if let Err(e) = listener.set_pass_fds(Self::RECEIVES_FDS) {
            warn!(
                "Failed to set whether clients can pass file descriptors to the listener: {:?}",
                e
            );
        }
        #[cfg(not(feature = "std"))]
        let _ = listener;
    }

    /// Set `conn`, which the server takes in to serve with the service, to receive file
    /// descriptors only if the service does, and its peer to pass them only then, as far as its
    /// socket can tell.
    ///
    /// The server takes in the connections that it accepts and those that it's given, which another
    /// server or another process may have set otherwise.
    fn take_in(conn: &mut Connection<Sock>) {
        #[cfg(feature = "std")]
        {
            use crate::connection::socket::ReadHalf;

            conn.read_mut().set_receive_fds(Self::RECEIVES_FDS);
            if let Err(e) = conn.read().read_half().set_pass_fds(Self::RECEIVES_FDS) {
                warn!(
                    "Failed to set whether client {} can pass file descriptors: {:?}",
                    conn.id(),
                    e
                );
            }
        }
        #[cfg(not(feature = "std"))]
        let _ = conn;
    }
}

impl<Sock, Service> SetUp<Sock> for Service
where
    Sock: Socket,
    Service: service::Service<Sock>,
{
}

/// Accept the next connection from `listener`, which comes back along with it.
async fn accept<Listener>(
    listener: &mut Listener,
) -> (
    &mut Listener,
    crate::Result<Option<Connection<Listener::Socket>>>,
)
where
    Listener: listener::Listener,
{
    let conn = listener.accept().await;

    (listener, conn)
}

/// Read the next method call on `conn` into its buffer, and give `conn` back along with whether
/// that failed.
///
/// Once `give_back` is set, the future gives `conn` back as soon as it's polled, whether there is a
/// call or not. The connection is in a box, as it moves into such a future and back out of it for
/// each call.
async fn read_call<Sock>(
    mut conn: Box<Connection<Sock>>,
    give_back: &AtomicBool,
) -> (Box<Connection<Sock>>, crate::Result<()>)
where
    Sock: Socket,
{
    let read = {
        let mut reading = pin!(conn.read_mut().fill());

        poll_fn(|cx| {
            if give_back.load(Ordering::Relaxed) {
                return Poll::Ready(Ok(()));
            }

            reading.as_mut().poll(cx)
        })
        .await
    };

    (conn, read)
}

/// Handle the method call that `conn` has read with `service`, enqueuing its reply, if any, for the
/// server to write.
///
/// The output is `None` if that fails, which this logs: the server then has nothing to write, and
/// closes the connection.
async fn handle_next<Sock, Service>(
    conn: &mut Connection<Sock>,
    service: &mut Service,
) -> Option<NextStep<Service::ReplyStream, Service::Upgrade>>
where
    Sock: Socket,
    Service: service::Service<Sock>,
{
    let id = conn.id();
    let conn_ptr: *mut Connection<Sock> = conn;
    // SAFETY: The call borrows only the read buffer of `conn`, but its lifetime is that of a borrow
    // of all of `conn`, so it borrows through a pointer for `conn` to stay usable while the call
    // lives. The call points into the heap allocation of the buffer, which a borrow of `conn`
    // doesn't cover, and nothing writes to that allocation while the call lives: `handle_call`
    // reads nothing into the buffer (see its documentation).
    let handled = match unsafe { &mut *conn_ptr }.receive_incoming().await {
        #[cfg(feature = "std")]
        Ok((call, fds)) => handle_call(service, call, conn, fds).await,
        #[cfg(not(feature = "std"))]
        Ok(call) => handle_call(service, call, conn).await,
        Err(e) => {
            debug!("Error reading from client {}: {:?}", id, e);

            return None;
        }
    };

    handled
        .inspect_err(|e| warn!("Error writing to client {}: {:?}", id, e))
        .ok()
}

/// Handle `call`, which came over `conn`, with `service`, enqueuing its reply, if any, for the
/// server to write.
///
/// `call` may borrow the read buffer of `conn`, which the caller reaches through a pointer, so this
/// must not read into the buffer, nor receive on `conn`, while `call` lives: it gives the service
/// only `conn.peer_info()`, which reads nothing into it, and only enqueues the reply on `conn`.
async fn handle_call<Sock, Service>(
    service: &mut Service,
    call: Incoming<Service::MethodCall<'_>>,
    conn: &mut Connection<Sock>,
    #[cfg(feature = "std")] fds: Vec<std::os::fd::OwnedFd>,
) -> crate::Result<NextStep<Service::ReplyStream, Service::Upgrade>>
where
    Sock: Socket,
    Service: service::Service<Sock>,
{
    let call = match call {
        Incoming::Call(call) => call,
        // The service never gets the call, which an error answers, unless it's oneway.
        Incoming::InvalidParameter { oneway: true, .. } => return Ok(NextStep::Receive),
        Incoming::InvalidParameter { parameter, .. } => {
            let error = varlink_service::Error::InvalidParameter {
                parameter: parameter.into(),
            };
            conn.enqueue(
                &error,
                #[cfg(feature = "std")]
                alloc::vec![],
            )?;

            return Ok(NextStep::Receive);
        }
    };
    #[cfg(feature = "std")]
    let (reply, reply_fds) = service.handle(&call, conn.peer_info(), fds).await;
    #[cfg(not(feature = "std"))]
    let reply = service.handle(&call, conn.peer_info()).await;

    let (params, state) = match reply {
        // Oneway calls get no reply at all, not even from a stream, which is dropped.
        _ if call.oneway() => return Ok(NextStep::Receive),
        MethodReply::Single(params) => (params, None),
        MethodReply::Upgrade(params, state) => (params, Some(state)),
        MethodReply::Error(err) => {
            conn.enqueue(
                &err,
                #[cfg(feature = "std")]
                reply_fds,
            )?;

            return Ok(NextStep::Receive);
        }
        // The first reply of the stream would confirm the upgrade that the call asked for.
        MethodReply::Multi(_) if call.upgrade() => {
            warn!(
                "Upgrade of client {} answered by a stream, closing it",
                conn.id()
            );

            return Ok(NextStep::Close);
        }
        MethodReply::Multi(s) => {
            trace!("Client {} now turning into a reply stream", conn.id());

            return Ok(NextStep::Stream(Replies::new(s, call.more())));
        }
    };

    // Only the replies to calls that set `more` can say whether more follow.
    let reply = Reply::new(params);
    conn.enqueue(
        &reply,
        #[cfg(feature = "std")]
        reply_fds,
    )?;

    // A successful reply confirms an upgrade, whether or not it comes with the state to take
    // the connection over with.
    let next = match (call.upgrade(), state) {
        (true, Some(state)) => NextStep::Upgrade(state),
        (true, None) => {
            warn!(
                "Upgrade of client {} confirmed without any state to take it over with, \
                 closing it",
                conn.id()
            );
            NextStep::Close
        }
        (false, Some(_)) => {
            warn!(
                "Upgrade of client {} confirmed although it didn't ask for one, ignoring it",
                conn.id()
            );
            NextStep::Receive
        }
        (false, None) => NextStep::Receive,
    };

    Ok(next)
}

/// Enqueue `item`, which a stream of replies gave, on `conn`, for the server to write.
fn enqueue_item<Sock, Params, Error>(
    conn: &mut Connection<Sock>,
    item: ReplyStreamItem<Params, Error>,
) -> crate::Result<()>
where
    Sock: Socket,
    Params: Serialize + Debug,
    Error: Serialize + Debug,
{
    #[cfg(feature = "std")]
    let (item, fds) = item;

    match item {
        Ok(reply) => conn.enqueue(
            &reply,
            #[cfg(feature = "std")]
            fds,
        ),
        Err(error) => conn.enqueue(
            &error,
            #[cfg(feature = "std")]
            fds,
        ),
    }
}

/// Drive `future` to completion while serving the upgraded connections.
///
/// The server serves all its connections from a single task, so it would otherwise stop serving
/// the upgraded connections while it awaits anything else, even when that waits for one of them in
/// turn, e.g. a method call waiting for a transfer over an upgraded connection to complete.
async fn while_serving_upgrades<Fut, Upgrade>(
    future: Fut,
    upgrades: &mut Vec<Pin<Box<Upgrade>>>,
) -> Fut::Output
where
    Fut: Future,
    Upgrade: Future<Output = ()>,
{
    let mut future = pin!(future);

    poll_fn(|cx| {
        if let Poll::Ready(output) = future.as_mut().poll(cx) {
            return Poll::Ready(output);
        }

        let _ = poll_upgrades(upgrades, cx);

        Poll::Pending
    })
    .await
}

/// Poll all the futures that serve the upgraded connections, and drop those that are done.
///
/// The output is [`Poll::Ready`] if any of them was.
fn poll_upgrades<Upgrade>(upgrades: &mut Vec<Pin<Box<Upgrade>>>, cx: &mut Context<'_>) -> Poll<()>
where
    Upgrade: Future<Output = ()>,
{
    let num_upgrades = upgrades.len();
    upgrades.retain_mut(|upgrade| upgrade.as_mut().poll(cx).is_pending());
    if upgrades.len() == num_upgrades {
        return Poll::Pending;
    }

    Poll::Ready(())
}

/// The output of `future`, unless `stop` completes first.
///
/// `future` is polled first, so that it completes if it doesn't have to wait.
async fn unless_stopped<Fut, Stop>(future: Fut, stop: &mut Stop) -> Option<Fut::Output>
where
    Fut: Future,
    Stop: Future<Output = ()> + Unpin,
{
    let mut future = pin!(future);

    poll_fn(|cx| {
        if let Poll::Ready(output) = future.as_mut().poll(cx) {
            return Poll::Ready(Some(output));
        }

        stop.poll_unpin(cx).map(|()| None)
    })
    .await
}

/// Method reply stream and connection pair.
#[derive(Debug)]
struct ReplyStream<St, Sock: Socket> {
    stream: Replies<St>,
    conn: Box<Connection<Sock>>,
}

impl<St, Sock> ReplyStream<St, Sock>
where
    Sock: Socket,
{
    fn new(stream: Replies<St>, conn: Box<Connection<Sock>>) -> Self {
        Self { stream, conn }
    }
}

/// What the server does with a connection after handling a method call received on it.
enum NextStep<St, Upgrade> {
    /// Receive the next method call.
    Receive,
    /// Send the replies of the stream.
    Stream(Replies<St>),
    /// Hand the socket of the connection over to the state, since its upgrade was confirmed.
    Upgrade(Upgrade),
    /// Close the connection, since its upgrade was confirmed without any state to take it over
    /// with.
    Close,
}

#[cfg(test)]
mod tests;
