pub(crate) mod listener;
mod multi;
mod select_all;
pub mod service;

#[cfg(feature = "service")]
#[doc(hidden)]
pub mod dispatch;
mod infallible;
#[cfg(feature = "idl")]
mod interface;
mod upgrade;

use alloc::{boxed::Box, vec::Vec};
use core::{
    future::{Future, poll_fn},
    pin::{Pin, pin},
    task::{Context, Poll},
};
use futures_util::{FutureExt, StreamExt};
pub use multi::{MakeService, MultiServer, MultiStopped};
use select_all::SelectAll;
use service::{MethodReply, TakeOver, Upgraded};

use crate::{Call, Connection, Reply, connection::Socket};

/// A server.
///
/// The server listens for incoming connections and handles method calls using a service. It handles
/// one method call at a time, so that the methods of the service can take `&mut self` without any
/// locks. A method that takes a while to reply thus holds up the method calls on all the other
/// connections meanwhile, unless it defers its reply (see [`MethodReply::Deferred`]), whose future
/// can't borrow the service. [`MultiServer`] serves each connection with a service of its own
/// instead, so that the connections are served concurrently, even while a method needs its service
/// as it waits.
#[derive(Debug)]
pub struct Server<Listener, Service>
where
    Listener: listener::Listener,
{
    listener: Option<Listener>,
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
    pub fn new(listener: Listener, service: Service) -> Self {
        Self {
            listener: Some(listener),
            service,
            connections: Vec::new(),
        }
    }

    /// Serve `connections` too, along with those that the listener accepts.
    ///
    /// These are connections that something else served before, such as a server that stopped
    /// (see [`Server::run_until`]), which may have read method calls off them that it didn't
    /// handle: the server handles those first. Before anything else, it writes what they still have
    /// to write, such as the rest of a reply that a stopped server interrupted.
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
    /// another protocol, are closed, as nothing generic can continue them. A call whose reply is
    /// deferred (see [`MethodReply::Deferred`]) is in progress until its reply comes, so the server
    /// waits for it, however long that takes, and gives its connection back once the reply is
    /// written, as far as it goes without waiting for the client. It handles no other call
    /// meanwhile, so the future of a deferred reply that waits for another client must also
    /// complete once the service is told to stop.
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
    pub async fn run_until<Stop>(mut self, stop: Stop) -> crate::Result<Stopped<Listener, Service>>
    where
        Stop: Future<Output = ()>,
    {
        let stop = pin!(stop);
        let mut stop = stop.fuse();
        let mut stopped = false;
        let mut listener = self.listener.take().unwrap();
        let mut connections = Vec::with_capacity(self.connections.len());
        for mut conn in core::mem::take(&mut self.connections) {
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
            connections.push(conn);
        }
        let mut reply_streams = Vec::<ReplyStream<Service::ReplyStream, Listener::Socket>>::new();
        let mut reply_stream_futures = Vec::new();
        // Vec for futures from `Connection::receive_call`. Reused across iterations to avoid
        // per-iteration allocations.
        let mut read_futures = Vec::new();
        // The futures serving the upgraded connections, along with the IDs of the connections.
        let mut upgrades = Vec::new();
        // The replies that calls deferred, which the server waits for along with everything else.
        let mut deferred_replies =
            Vec::<DeferredReply<Service::ReplyStream, Listener::Socket>>::new();
        let mut last_reply_stream_winner = None;
        let mut last_method_call_winner = None;
        let mut listener_closed = false;

        while !stopped {
            if listener_closed
                && connections.is_empty()
                && reply_streams.is_empty()
                && upgrades.is_empty()
                && deferred_replies.is_empty()
            {
                break;
            }

            // We re-populate the `reply_stream_futures` in each iteration so we must clear it
            // first.
            reply_stream_futures.clear();
            {
                // SAFETY: Rust has no way to know that we don't re-use the mutable references in
                // each iteration (since we clear the `reply_stream_futures` vector), and that the
                // futures holding them are dropped before `reply_streams` changes, so we need to go
                // through a pointer to work around this.
                let reply_streams: &mut Vec<ReplyStream<Service::ReplyStream, Listener::Socket>> =
                    unsafe { &mut *(&mut reply_streams as *mut Vec<_>) };
                reply_stream_futures.extend(reply_streams.iter_mut().map(|s| s.stream.next()));
            }
            let start_index = last_reply_stream_winner.map(|idx| idx + 1);
            let mut reply_stream_select_all = SelectAll::new(start_index);
            for future in reply_stream_futures.iter_mut() {
                reply_stream_select_all.push(future);
            }

            // Prepare futures for reading method calls from connections.
            read_futures.clear();
            {
                // SAFETY: Same as above - mutable references are not reused across iterations, and
                // the futures holding them are dropped before `connections` changes.
                let connections: &mut Vec<Connection<Listener::Socket>> =
                    unsafe { &mut *(&mut connections as *mut Vec<_>) };
                read_futures.extend(connections.iter_mut().map(|c| c.receive_call()));
            }
            let mut read_select_all = SelectAll::new(last_method_call_winner.map(|idx| idx + 1));
            for future in &mut read_futures {
                // SAFETY: Futures in `read_futures` are dropped in place via `clear()`, before the
                // connections change or at the start of the next iteration, never moved while
                // pinned.
                unsafe {
                    read_select_all.push_unchecked(future);
                }
            }

            // Prepare the futures serving the upgraded connections. They only complete once, after
            // which they're removed, so there's no need to take turns to be polled first.
            let mut upgrade_select_all = SelectAll::new(None);
            for (_, future) in &mut upgrades {
                upgrade_select_all.push(future);
            }

            // The branches that change `connections` or `reply_streams` first drop the futures that
            // borrow them, as a push can move them all and a removal moves the last one, and the
            // futures of some sockets, such as zruntime's, use what they borrow when they're
            // dropped.
            futures_util::select_biased! {
                // 0. Stop, which comes first so that nothing more is taken once it's time to.
                () = stop => stopped = true,
                // 1. Accept a new connection.
                conn = listener.accept().fuse() => {
                    read_futures.clear();
                    match conn? {
                        Some(conn) => connections.push(conn),
                        None => listener_closed = true,
                    }
                },
                // 2. Serve the upgraded connections. They come before the method calls so that
                // they're polled even if there's always a method call to handle.
                (idx, ()) = upgrade_select_all.fuse() => {
                    let (id, _) = upgrades.swap_remove(idx);
                    trace!("Done serving upgraded client {}", id);
                },
                // 3. Write the deferred replies that came, which come before the method calls for
                // the same reason.
                idx = poll_fn(|cx| deferred_reply_came(&mut deferred_replies, cx)).fuse() => {
                    read_futures.clear();
                    // Write the reply, unless the server stops first, which gives the connection
                    // back with what's left to write.
                    let finishing = deferred_replies.swap_remove(idx).finish(&mut stop);
                    let (conn, interrupted) =
                        while_serving_in_background(finishing, &mut upgrades, &mut deferred_replies)
                            .await;
                    stopped |= interrupted;
                    connections.extend(conn);
                },
                // 4. Read method calls from the existing connections and handle them.
                (idx, result) = read_select_all.fuse() => {
                        read_futures.clear();
                        reply_stream_futures.clear();
                        #[cfg(feature = "std")]
                        let (call, fds) = match result {
                            Ok((call, fds)) => (Ok(call), fds),
                            Err(e) => (Err(e), alloc::vec![]),
                        };
                        #[cfg(not(feature = "std"))]
                        let call = result;
                        last_method_call_winner = Some(idx);

                        let next = match call {
                            Ok(call) => {
                                let conn = &mut connections[idx];
                                #[cfg(feature = "std")]
                                let handling = handle_call(&mut self.service, call, conn, fds);
                                #[cfg(not(feature = "std"))]
                                let handling = handle_call(&mut self.service, call, conn);
                                let handling = while_serving_in_background(
                                    handling,
                                    &mut upgrades,
                                    &mut deferred_replies,
                                );
                                match handling.await {
                                    Ok(next) => {
                                        // Write the reply, unless the server stops first, so that
                                        // a client that doesn't read it can't block the shutdown.
                                        let writing = unless_stopped(conn.flush(), &mut stop);
                                        let writing = while_serving_in_background(
                                            writing,
                                            &mut upgrades,
                                            &mut deferred_replies,
                                        );
                                        match writing.await {
                                            Some(Ok(())) => Some(next),
                                            Some(Err(e)) => {
                                                warn!(
                                                    "Error writing to client {}: {:?}",
                                                    conn.id(),
                                                    e
                                                );
                                                None
                                            }
                                            None => {
                                                stopped = true;
                                                Some(next)
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        warn!("Error writing to connection: {:?}", e);
                                        None
                                    }
                                }
                            }
                            Err(e) => {
                                debug!("Error reading from socket: {:?}", e);
                                None
                            }
                        };

                        match next {
                            Some(NextStep::Receive) => (),
                            Some(NextStep::Stream(stream)) => {
                                let conn = connections.swap_remove(idx);
                                reply_streams.push(ReplyStream::new(stream, conn));
                            }
                            Some(NextStep::Defer(stream, deferred)) => {
                                let conn = connections.swap_remove(idx);
                                deferred_replies.push(DeferredReply::new(stream, conn, deferred));
                            }
                            // The socket is handed over only once the reply that confirms the
                            // upgrade was written in full.
                            Some(NextStep::Upgrade(state)) if !stopped => {
                                let conn = connections.swap_remove(idx);
                                let id = conn.id();
                                trace!("Client {} upgraded, handing over its socket", id);
                                let socket = Upgraded::new(conn);
                                upgrades.push((id, Box::pin(state.take_over(socket))));
                            }
                            Some(NextStep::Upgrade(_)) => {
                                let conn = connections.swap_remove(idx);
                                debug!(
                                    "Stopped before confirming the upgrade of client {}, closing \
                                     it",
                                    conn.id()
                                );
                            }
                            Some(NextStep::Close) | None => {
                                connections.swap_remove(idx);
                            }
                        }
                }
                // 5. Read replies from the reply streams and send them off.
                reply = reply_stream_select_all.fuse() => {
                    read_futures.clear();
                    reply_stream_futures.clear();
                    let (idx, item) = reply;
                    last_reply_stream_winner = Some(idx);
                    let id = reply_streams[idx].conn.id();

                    match item {
                        Some(item) => {
                            #[cfg(feature = "std")]
                            let (item, fds) = item;
                            let conn = &mut reply_streams[idx].conn;
                            #[cfg(feature = "std")]
                            let sending = async {
                                match item {
                                    Ok(reply) => conn.send_reply(&reply, fds).await,
                                    Err(error) => conn.send_error(&error, fds).await,
                                }
                            };
                            #[cfg(not(feature = "std"))]
                            let sending = async {
                                match item {
                                    Ok(reply) => conn.send_reply(&reply).await,
                                    Err(error) => conn.send_error(&error).await,
                                }
                            };
                            // Write the reply, unless the server stops first, which closes the
                            // connection anyway.
                            let sending = unless_stopped(sending, &mut stop);
                            let sending = while_serving_in_background(
                                sending,
                                &mut upgrades,
                                &mut deferred_replies,
                            );
                            match sending.await {
                                Some(Ok(())) => (),
                                Some(Err(e)) => {
                                    warn!("Error writing to client {}: {:?}", id, e);
                                    reply_streams.swap_remove(idx);
                                }
                                None => stopped = true,
                            }
                        }
                        None => {
                            trace!("Stream closed for client {}", id);
                            let stream = reply_streams.swap_remove(idx);
                            connections.push(stream.conn);
                        }
                    }
                }
            }
        }
        // The futures borrow the connections and the reply streams.
        read_futures.clear();
        reply_stream_futures.clear();
        if stopped {
            // The calls whose replies are deferred are in progress, so they complete first, as
            // the calls in progress do.
            while let Some(conn) = deferred_reply(&mut deferred_replies, &mut upgrades).await {
                connections.push(conn);
            }
            debug!(
                "Stopping the server, giving back {} connections and closing {} that stream \
                 replies or were upgraded",
                connections.len(),
                reply_streams.len() + upgrades.len(),
            );
        }

        Ok(Stopped {
            listener,
            service: self.service,
            connections,
        })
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

/// Handle `call`, which came over `conn`, with `service`, enqueuing its reply, if any, for the
/// server to write.
///
/// `call` may borrow the read buffer of `conn`, which the callers reach through a pointer, so this
/// must not read into the buffer, nor receive on `conn`, while `call` lives: it gives the service
/// only `conn.peer_info()`, which reads nothing into it, and only enqueues the reply on `conn`.
async fn handle_call<Sock, Service>(
    service: &mut Service,
    call: Call<Service::MethodCall<'_>>,
    conn: &mut Connection<Sock>,
    #[cfg(feature = "std")] fds: Vec<std::os::fd::OwnedFd>,
) -> crate::Result<NextStep<Service::ReplyStream, Service::Upgrade>>
where
    Sock: Socket,
    Service: service::Service<Sock>,
{
    #[cfg(feature = "std")]
    let (reply, reply_fds) = service.handle(&call, conn.peer_info(), fds).await;
    #[cfg(not(feature = "std"))]
    let reply = service.handle(&call, conn.peer_info()).await;

    let (params, state) = match reply {
        // Don't send replies or errors for oneway calls.
        MethodReply::Single(_) | MethodReply::Error(_) | MethodReply::Upgrade(..)
            if call.oneway() =>
        {
            return Ok(NextStep::Receive);
        }
        MethodReply::Single(params) => (params, None),
        MethodReply::Upgrade(params, state) => (params, Some(state)),
        MethodReply::Error(err) => {
            #[cfg(feature = "std")]
            conn.enqueue(&err, reply_fds)?;
            #[cfg(not(feature = "std"))]
            conn.enqueue(&err)?;

            return Ok(NextStep::Receive);
        }
        MethodReply::Multi(s) => {
            trace!("Client {} now turning into a reply stream", conn.id());

            return Ok(NextStep::Stream(s));
        }
        MethodReply::Deferred(s) => {
            trace!("Client {} now waiting for a deferred reply", conn.id());
            let deferred = Deferred {
                oneway: call.oneway(),
                upgrade: call.upgrade(),
            };

            return Ok(NextStep::Defer(s, deferred));
        }
    };

    let reply = Reply::new(params).set_continues(Some(false));
    #[cfg(feature = "std")]
    conn.enqueue(&reply, reply_fds)?;
    #[cfg(not(feature = "std"))]
    conn.enqueue(&reply)?;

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

/// The connection of the first call in `deferred_replies` whose reply comes, after it's written,
/// or `None` once there's none left, serving the upgraded connections meanwhile.
///
/// The server has stopped, so it writes as much of the reply as goes without waiting, and the
/// connection keeps the rest, as with the calls in progress as it stops.
async fn deferred_reply<St, Sock, Params, Error, Upgrade>(
    deferred_replies: &mut Vec<DeferredReply<St, Sock>>,
    upgrades: &mut Vec<(usize, Pin<Box<Upgrade>>)>,
) -> Option<Connection<Sock>>
where
    St: futures_util::Stream<Item = service::ReplyStreamItem<Params, Error>> + Unpin,
    Sock: Socket,
    Params: serde::Serialize + core::fmt::Debug,
    Error: serde::Serialize + core::fmt::Debug,
    Upgrade: Future<Output = ()>,
{
    while !deferred_replies.is_empty() {
        let came = poll_fn(|cx| deferred_reply_came(deferred_replies, cx));
        // The replies are all polled for by `came`.
        let others: &mut [DeferredReply<St, Sock>] = &mut [];
        let idx = while_serving_in_background(came, upgrades, others).await;
        // The stop is over, so the write is never waited for.
        let mut stopped = core::future::ready(());
        let (conn, _) = deferred_replies.swap_remove(idx).finish(&mut stopped).await;
        if conn.is_some() {
            return conn;
        }
    }

    None
}

/// The index of a call in `deferred_replies` whose reply came, once one has.
///
/// All the replies are polled for, so that those that come are kept even while the first of them
/// is written.
fn deferred_reply_came<St, Sock>(
    deferred_replies: &mut [DeferredReply<St, Sock>],
    cx: &mut Context<'_>,
) -> Poll<usize>
where
    St: futures_util::Stream + Unpin,
    Sock: Socket,
{
    let mut first = None;
    for (idx, reply) in deferred_replies.iter_mut().enumerate() {
        if reply.poll_came(cx) && first.is_none() {
            first = Some(idx);
        }
    }

    first.map_or(Poll::Pending, Poll::Ready)
}

/// Enqueue the deferred reply that `came` on `conn`, unless its call is one-way, and tell whether
/// the server goes on with the connection once the reply is written.
///
/// `came` is `None` if the stream of the reply ended without it, in which case the server goes on
/// only with the connection of a one-way call, as its client waits for no reply.
fn enqueue_deferred<Sock, Params, Error>(
    conn: &mut Connection<Sock>,
    came: Option<service::ReplyStreamItem<Params, Error>>,
    deferred: Deferred,
) -> crate::Result<bool>
where
    Sock: Socket,
    Params: serde::Serialize + core::fmt::Debug,
    Error: serde::Serialize + core::fmt::Debug,
{
    let Some(item) = came else {
        if !deferred.oneway {
            warn!(
                "No deferred reply came for client {}, closing it",
                conn.id()
            );
        }

        return Ok(deferred.oneway);
    };
    #[cfg(feature = "std")]
    let (result, fds) = item;
    #[cfg(not(feature = "std"))]
    let result = item;
    // Don't send replies or errors for oneway calls.
    if deferred.oneway {
        return Ok(true);
    }
    let reply = match result {
        Ok(reply) => reply.set_continues(Some(false)),
        Err(error) => {
            #[cfg(feature = "std")]
            conn.enqueue(&error, fds)?;
            #[cfg(not(feature = "std"))]
            conn.enqueue(&error)?;

            return Ok(true);
        }
    };
    #[cfg(feature = "std")]
    conn.enqueue(&reply, fds)?;
    #[cfg(not(feature = "std"))]
    conn.enqueue(&reply)?;
    // As a single reply, a deferred one confirms an upgrade, without any state to take the
    // connection over with.
    if deferred.upgrade {
        warn!(
            "Upgrade of client {} confirmed without any state to take it over with, closing it",
            conn.id()
        );

        return Ok(false);
    }

    Ok(true)
}

/// Drive `future` to completion while serving the upgraded connections and waiting for the
/// deferred replies.
///
/// The server serves all its connections from a single task, so it would otherwise stop serving
/// the upgraded connections, and stop running the work that the deferred replies wait for, while it
/// awaits anything else, even when that waits for one of them in turn, e.g. a method call waiting
/// for a transfer over an upgraded connection, or for the work of a deferred reply, to complete.
/// The deferred replies that come meanwhile are kept, for the server to write once it gets to them.
async fn while_serving_in_background<Fut, Upgrade, St, Sock>(
    future: Fut,
    upgrades: &mut Vec<(usize, Pin<Box<Upgrade>>)>,
    deferred_replies: &mut [DeferredReply<St, Sock>],
) -> Fut::Output
where
    Fut: Future,
    Upgrade: Future<Output = ()>,
    St: futures_util::Stream + Unpin,
    Sock: Socket,
{
    let mut future = pin!(future);

    poll_fn(|cx| {
        if let Poll::Ready(output) = future.as_mut().poll(cx) {
            return Poll::Ready(output);
        }

        let mut idx = 0;
        while idx < upgrades.len() {
            if upgrades[idx].1.as_mut().poll(cx).is_pending() {
                idx += 1;
                continue;
            }
            let (id, _) = upgrades.swap_remove(idx);
            trace!("Done serving upgraded client {}", id);
        }
        for reply in deferred_replies.iter_mut() {
            reply.poll_came(cx);
        }

        Poll::Pending
    })
    .await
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
    stream: St,
    conn: Connection<Sock>,
}

impl<St, Sock> ReplyStream<St, Sock>
where
    Sock: Socket,
{
    fn new(stream: St, conn: Connection<Sock>) -> Self {
        Self { stream, conn }
    }
}

/// The deferred reply of a call (see [`MethodReply::Deferred`]), and the connection of the call.
struct DeferredReply<St, Sock>
where
    St: futures_util::Stream,
    Sock: Socket,
{
    /// The stream whose first item is the reply, until the reply comes.
    stream: Option<St>,
    conn: Connection<Sock>,
    deferred: Deferred,
    /// The reply, once it came, which is `None` if the stream ended without one.
    came: Option<Option<St::Item>>,
}

impl<St, Sock> DeferredReply<St, Sock>
where
    St: futures_util::Stream + Unpin,
    Sock: Socket,
{
    fn new(stream: St, conn: Connection<Sock>, deferred: Deferred) -> Self {
        Self {
            stream: Some(stream),
            conn,
            deferred,
            came: None,
        }
    }

    /// Poll for the reply, unless it came already, and tell whether it has.
    ///
    /// The stream is dropped as soon as the reply comes, as nothing more is taken from it.
    fn poll_came(&mut self, cx: &mut Context<'_>) -> bool {
        if let Some(stream) = &mut self.stream
            && let Poll::Ready(reply) = stream.poll_next_unpin(cx)
        {
            self.came = Some(reply);
            self.stream = None;
        }

        self.came.is_some()
    }

    /// Write the reply that came, unless the call is one-way, unless `stop` completes before the
    /// reply is written in full.
    ///
    /// Gives the connection back, unless the server is done with it, along with whether `stop` cut
    /// the write short, in which case the connection keeps the rest of the reply.
    async fn finish<Params, Error, Stop>(self, stop: &mut Stop) -> (Option<Connection<Sock>>, bool)
    where
        St: futures_util::Stream<Item = service::ReplyStreamItem<Params, Error>>,
        Params: serde::Serialize + core::fmt::Debug,
        Error: serde::Serialize + core::fmt::Debug,
        Stop: Future<Output = ()> + Unpin,
    {
        let Self {
            mut conn,
            deferred,
            came,
            ..
        } = self;
        let id = conn.id();
        let go_on = match enqueue_deferred(&mut conn, came.flatten(), deferred) {
            Ok(go_on) => go_on,
            Err(e) => {
                warn!("Error writing to client {}: {:?}", id, e);

                return (None, false);
            }
        };
        let (written, interrupted) = match unless_stopped(conn.flush(), stop).await {
            Some(Ok(())) => (true, false),
            Some(Err(e)) => {
                warn!("Error writing to client {}: {:?}", id, e);

                (false, false)
            }
            None => (true, true),
        };

        ((go_on && written).then_some(conn), interrupted)
    }
}

/// What the server does with a connection after handling a method call received on it.
enum NextStep<St, Upgrade> {
    /// Receive the next method call.
    Receive,
    /// Send the replies of the stream.
    Stream(St),
    /// Send the reply that the stream defers (see [`MethodReply::Deferred`]).
    Defer(St, Deferred),
    /// Hand the socket of the connection over to the state, since its upgrade was confirmed.
    Upgrade(Upgrade),
    /// Close the connection, since its upgrade was confirmed without any state to take it over
    /// with.
    Close,
}

/// What the server needs to know of a call whose reply is deferred to write the reply.
#[derive(Debug, Clone, Copy)]
struct Deferred {
    oneway: bool,
    upgrade: bool,
}

#[cfg(test)]
mod tests {
    use alloc::{collections::VecDeque, rc::Rc};
    use core::{
        cell::{Cell, RefCell},
        future::{Future, poll_fn},
        pin::{Pin, pin},
        task::{Context, Poll, Waker},
    };

    use serde::Deserialize;

    use super::*;
    use crate::{
        ReadyListener, Service,
        connection::{
            PeerInfo,
            socket::{ReadHalf, WriteHalf},
        },
        service::{HandleResult, Infallible, ReplyStreamItem},
        test_utils::mock_socket::{MockSocket, MockWriteHalf},
        varlink_service,
    };

    #[tokio::test]
    async fn confirmed_upgrade_is_handed_over() {
        // The data of the other protocol, which starts with a NUL byte, follows the call.
        let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Upgrade\",\"upgrade\":true}\0\0raw"];
        let state = serve(&reads, TestService).await;

        let mut state = state.take();
        assert_eq!(state.handled, 1);
        assert_eq!(state.upgraded.len(), 1);
        let (socket, upgrade_state) = state.upgraded.pop().unwrap();
        // The state that came with the reply was handed over along with the socket.
        assert_eq!(upgrade_state, "upgraded");
        let (mut read, write) = socket.split();
        // The data that followed the call is read first.
        let mut buf = [0; 16];
        let bytes_read = read.read(&mut buf).await.unwrap().bytes_read();
        assert_eq!(&buf[..bytes_read], b"\0raw");
        // The reply was sent before the socket was handed over.
        assert_eq!(write.written_data(), b"{\"continues\":false}\0");
    }

    #[tokio::test]
    async fn refused_upgrade_is_not_handed_over() {
        let reads: [&[u8]; 3] = [
            // An error reply refuses the upgrade.
            b"{\"method\":\"org.example.Refuse\",\"upgrade\":true}\0",
            // A one-way call gets no reply that could confirm its upgrade.
            b"{\"method\":\"org.example.Upgrade\",\"oneway\":true,\"upgrade\":true}\0",
            // The connection is still served after the above. A call that doesn't ask for an
            // upgrade doesn't get one either, even if the service confirms one.
            b"{\"method\":\"org.example.Upgrade\"}\0",
        ];
        let state = serve(&reads, TestService).await;

        let state = state.borrow();
        assert_eq!(state.handled, 3);
        assert!(state.upgraded.is_empty());
    }

    #[tokio::test]
    async fn upgraded_connection_is_closed_without_take_over() {
        // A single reply confirms the upgrade without any state to take the connection over with,
        // and `()` doesn't take it over either.
        for single in [true, false] {
            let reads: [&[u8]; 2] = [
                b"{\"method\":\"org.example.Upgrade\",\"upgrade\":true}\0",
                // Not read since the connection is closed once it's upgraded.
                b"{\"method\":\"org.example.Upgrade\"}\0",
            ];
            let state = serve(&reads, |state| Closing { state, single }).await;

            assert_eq!(state.borrow().handled, 1, "single: {single}");
        }
    }

    #[test]
    fn upgraded_connections_are_served_while_handling_calls() {
        let start: &[&[u8]] = &[b"{\"method\":\"org.example.Start\",\"upgrade\":true}\0"];
        let finish: &[&[u8]] = &[b"{\"method\":\"org.example.Finish\"}\0"];
        let sockets = [start, finish].map(|reads| {
            MockSocket::with_reads(
                reads,
                #[cfg(feature = "std")]
                Vec::new(),
            )
        });
        let transfer = Rc::new(Transfer::default());
        let server = Server::new(
            Sockets(Some(sockets.into())),
            Transferring(transfer.clone()),
        );

        // The sockets never block, so the server only ever waits for the transfer over the
        // upgraded connection and for the `Finish` call, which waits for the transfer in turn.
        let mut run = pin!(server.run());
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            if let Poll::Ready(result) = run.as_mut().poll(&mut cx) {
                result.unwrap();
                assert!(transfer.done.raised.get());

                return;
            }
        }
        panic!("the server stopped serving the upgraded connection");
    }

    // The reads in progress on the connections borrow them, and those of some sockets, such as
    // zruntime's, use what they borrow when they're dropped. So the server drops them before it
    // changes its connections, which a connection that it accepts can move. The `miri_core` CI job
    // runs this under Miri, which catches a read of a connection that moved.
    #[test]
    fn reads_in_progress_are_dropped_before_the_connections_move() {
        let ready = Rc::new(Cell::new(4));
        let listener = Gated {
            ready: ready.clone(),
            call: None,
        };
        let server = Server::new(listener, Silent);
        let mut run = pin!(server.run());
        let mut cx = Context::from_waker(Waker::noop());

        // The server accepts four connections and waits for calls on them, then a fifth one, which
        // the server's list of connections has to grow for.
        for accepted in [4, 5] {
            for _ in 0..10 {
                assert!(run.as_mut().poll(&mut cx).is_pending());
            }
            assert_eq!(ready.get(), 0, "{accepted} connections");
            ready.set(1);
        }
    }

    // As above, for the connection of a deferred reply, which the server puts back among its
    // connections once it has written the reply. The `miri_core` CI job runs this under Miri.
    #[test]
    fn reads_in_progress_are_dropped_before_a_deferred_reply_moves_the_connections() {
        let ready = Rc::new(Cell::new(4));
        let listener = Gated {
            ready: ready.clone(),
            call: Some(b"{\"method\":\"org.example.Defer\"}\0"),
        };
        let gate = Rc::new(ReplyGate::default());
        let server = Server::new(listener, Deferring(gate.clone()));
        let mut run = pin!(server.run());
        let mut cx = Context::from_waker(Waker::noop());

        // The server accepts four connections, the first of which defers the reply to its call,
        // and then a fifth one, which fills the server's list of connections again.
        for accepted in [4, 5] {
            for _ in 0..10 {
                assert!(run.as_mut().poll(&mut cx).is_pending());
            }
            assert_eq!(ready.get(), 0, "{accepted} connections");
            if accepted == 4 {
                ready.set(1);
            }
        }
        // The reply comes, and the list has to grow for its connection.
        gate.open.raise();
        for _ in 0..10 {
            assert!(run.as_mut().poll(&mut cx).is_pending());
        }
        assert_eq!(gate.replied.get(), 1);
    }

    // A reply can borrow its call, which borrows the read buffer of the connection, so the server
    // reads nothing into the buffer until the reply is enqueued and the call dropped. The
    // `miri_core` CI job runs this under Miri, which catches a read while a call borrows the
    // buffer.
    #[test]
    fn replies_can_borrow_their_calls() {
        // Each call comes in a read of its own, so the second call on a connection is read into the
        // buffer that the first one borrowed.
        let reads: &[&[u8]] = &[
            b"{\"method\":\"org.example.Echo\",\"parameters\":{\"name\":\"AAAAAAAA\"}}\0",
            b"{\"method\":\"org.example.Echo\",\"parameters\":{\"name\":\"ZZZZZZZZ\"}}\0",
        ];
        let sockets = [reads, reads, reads].map(|reads| {
            MockSocket::with_reads(
                reads,
                #[cfg(feature = "std")]
                Vec::new(),
            )
        });
        let echoed = Rc::new(Cell::new(0));
        let server = Server::new(Sockets(Some(sockets.into())), Echo(echoed.clone()));

        let mut run = pin!(server.run());
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            if let Poll::Ready(result) = run.as_mut().poll(&mut cx) {
                result.unwrap();
                assert_eq!(echoed.get(), 6);

                return;
            }
        }
        panic!("the server didn't handle all the calls");
    }

    #[tokio::test]
    async fn stopped_server_gives_back_its_connections() {
        // The second call comes in the same read as the first, after which the server stops, so
        // it reads the second call but doesn't handle it.
        let reads: [&[u8]; 1] =
            [b"{\"method\":\"org.example.Count\"}\0{\"method\":\"org.example.Count\"}\0"];
        let socket = MockSocket::with_reads(
            &reads,
            #[cfg(feature = "std")]
            Vec::new(),
        );
        let calls = Rc::new(Calls::stopping_after(1));
        let server = Server::new(ReadyListener::new(socket), Stopping(calls.clone()));
        let stopped = server.run_until(calls.stop.raised()).await.unwrap();
        assert_eq!(calls.counted.get(), 1);
        let [conn] = <[_; 1]>::try_from(stopped.connections).unwrap();
        // The call under way got its reply before the server stopped.
        assert_eq!(
            conn.write().write_half().written_data(),
            b"{\"continues\":false}\0"
        );

        // Another server serves the connection on, starting with the call that the first one read.
        Server::new(Sockets(Some(VecDeque::new())), stopped.service)
            .with_connections([conn])
            .run()
            .await
            .unwrap();
        assert_eq!(calls.counted.get(), 2);
    }

    #[tokio::test]
    async fn streaming_and_upgraded_connections_are_closed_on_stop() {
        let calls: [&[u8]; 2] = [
            b"{\"method\":\"org.example.Stream\",\"more\":true}\0",
            b"{\"method\":\"org.example.Upgrade\",\"upgrade\":true}\0",
        ];
        for call in calls {
            let socket = MockSocket::with_reads(
                &[call],
                #[cfg(feature = "std")]
                Vec::new(),
            );
            let counter = Rc::new(Calls::stopping_after(1));
            let server = Server::new(ReadyListener::new(socket), Stopping(counter.clone()));
            let stopped = server.run_until(counter.stop.raised()).await.unwrap();
            assert_eq!(counter.handled.get(), 1);
            assert!(
                stopped.connections.is_empty(),
                "{:?}: {:?}",
                core::str::from_utf8(call),
                stopped.connections
            );
        }
    }

    #[tokio::test]
    async fn stop_cuts_off_a_reply_that_waits_for_its_client() {
        // The client reads 4 bytes of the reply and makes room for more after a while, by which
        // time the stop that the call raised has completed.
        let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Count\"}\0"];
        let socket = MockSocket::with_reads(
            &reads,
            #[cfg(feature = "std")]
            Vec::new(),
        )
        .writing_in_chunks(4);
        let calls = Rc::new(Calls::stopping_after(1));
        let server = Server::new(ReadyListener::new(socket), Stopping(calls.clone()));
        let stopped = server.run_until(calls.stop.raised()).await.unwrap();
        let [mut conn] = <[_; 1]>::try_from(stopped.connections).unwrap();
        assert_eq!(conn.write().write_half().written_data(), b"{\"co");

        // The connection has the rest of the reply to write, which goes once.
        conn.flush().await.unwrap();
        assert_eq!(
            conn.write().write_half().written_data(),
            b"{\"continues\":false}\0"
        );
    }

    #[test]
    fn stop_cuts_off_a_streamed_reply_that_its_client_never_reads() {
        // The stream raises the stop as it yields its reply, which the client reads 4 bytes of and
        // no more.
        let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.StreamAndStop\",\"more\":true}\0"];
        let socket = MockSocket::with_reads(
            &reads,
            #[cfg(feature = "std")]
            Vec::new(),
        )
        .stalling_after(4);
        let calls = Rc::new(Calls::stopping_after(0));
        let server = Server::new(ReadyListener::new(socket), Stopping(calls.clone()));

        // Nothing wakes the server once the client stops reading, so it stops in as many polls as
        // it takes to get there, or never.
        let mut run = pin!(server.run_until(calls.stop.raised()));
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            if let Poll::Ready(stopped) = run.as_mut().poll(&mut cx) {
                // The connection whose replies stream is closed.
                assert!(stopped.unwrap().connections.is_empty());

                return;
            }
        }
        panic!("the server didn't stop");
    }

    #[tokio::test]
    async fn stop_cuts_off_what_given_connections_have_left_to_write() {
        // Each connection has a reply left to write, which its client reads 4 bytes of and makes
        // room for more of after a while, by which time the stop has completed.
        let connections = [(); 2].map(|()| {
            let mut conn = Connection::new(MockSocket::with_responses(&[]).writing_in_chunks(4));
            let reply = Reply::<()>::new(None).set_continues(Some(false));
            #[cfg(feature = "std")]
            conn.enqueue(&reply, Vec::new()).unwrap();
            #[cfg(not(feature = "std"))]
            conn.enqueue(&reply).unwrap();

            conn
        });
        let server = Server::new(Sockets(None), Stopping(Rc::new(Calls::stopping_after(0))))
            .with_connections(connections);
        let stopped = server.run_until(core::future::ready(())).await.unwrap();

        // The server stopped as it waited to write the rest of the first reply, and gave the
        // second connection back as it was.
        let mut connections = stopped.connections;
        let written: Vec<_> = connections
            .iter()
            .map(|conn| conn.write().write_half().written_data())
            .collect();
        assert_eq!(written, [&b"{\"co"[..], b""]);
        for conn in &mut connections {
            conn.flush().await.unwrap();
            assert_eq!(
                conn.write().write_half().written_data(),
                b"{\"continues\":false}\0"
            );
        }
    }

    #[tokio::test]
    async fn upgrade_is_taken_over_once_its_reply_went_in_full() {
        // The reply that confirms the upgrade goes in full, and the server then stops, closing the
        // upgraded connection, or the client reads 4 bytes of it and makes room for more after a
        // while, by which time the stop has completed, and the server closes the connection without
        // handing it over.
        for chunked in [false, true] {
            let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Upgrade\",\"upgrade\":true}\0"];
            let mut socket = MockSocket::with_reads(
                &reads,
                #[cfg(feature = "std")]
                Vec::new(),
            );
            if chunked {
                socket = socket.writing_in_chunks(4);
            }
            let calls = Rc::new(Calls::stopping_after(1));
            let server = Server::new(ReadyListener::new(socket), Stopping(calls.clone()));
            let stopped = server.run_until(calls.stop.raised()).await.unwrap();
            assert!(stopped.connections.is_empty(), "chunked: {chunked}");
            assert_eq!(
                calls.taken_over.get(),
                usize::from(!chunked),
                "chunked: {chunked}"
            );
        }
    }

    #[test]
    fn deferred_reply_holds_up_no_other_connection() {
        // The deferred reply to the call on the first connection only comes once the call on the
        // second one opens the gate.
        let sockets = [
            &b"{\"method\":\"org.example.Defer\"}\0"[..],
            b"{\"method\":\"org.example.Open\"}\0",
        ]
        .map(|read| {
            MockSocket::with_reads(
                &[read],
                #[cfg(feature = "std")]
                Vec::new(),
            )
        });
        let gate = Rc::new(ReplyGate::default());
        let server = Server::new(Sockets(Some(sockets.into())), Deferring(gate.clone()));

        // The sockets never block, so the server only ever waits for the deferred reply.
        let mut run = pin!(server.run());
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            if let Poll::Ready(result) = run.as_mut().poll(&mut cx) {
                result.unwrap();
                assert_eq!(gate.replied.get(), 1);

                return;
            }
        }
        panic!("the server didn't serve the second connection while the first one waited");
    }

    #[test]
    fn deferred_reply_comes_while_another_call_waits_for_it() {
        // The call on the second connection opens the gate that the deferred reply to the call on
        // the first one waits for, and then waits for that reply to come, while it's handled.
        let sockets = [
            &b"{\"method\":\"org.example.Defer\"}\0"[..],
            b"{\"method\":\"org.example.OpenAndWait\"}\0",
        ]
        .map(|read| {
            MockSocket::with_reads(
                &[read],
                #[cfg(feature = "std")]
                Vec::new(),
            )
        });
        let gate = Rc::new(ReplyGate::default());
        let server = Server::new(Sockets(Some(sockets.into())), Deferring(gate.clone()));

        // The server stops once the reply comes, and gives both connections back with their
        // replies written, as it kept the one that came meanwhile.
        let mut run = pin!(server.run_until(gate.replying.raised()));
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            if let Poll::Ready(stopped) = run.as_mut().poll(&mut cx) {
                let connections = stopped.unwrap().connections;
                assert_eq!(connections.len(), 2);
                for conn in &connections {
                    assert_eq!(
                        conn.write().write_half().written_data(),
                        b"{\"continues\":false}\0"
                    );
                }

                return;
            }
        }
        panic!(
            "the deferred reply didn't come while the other call waited for it, replied: {}",
            gate.replied.get()
        );
    }

    #[test]
    fn deferred_reply_can_come_before_an_earlier_one() {
        // The first connection waits for the reply to its call until the gate opens, and the
        // second one for that of a one-way call, which ends at once, and then opens the gate.
        let sockets = [
            &b"{\"method\":\"org.example.Defer\"}\0"[..],
            b"{\"method\":\"org.example.Never\",\"oneway\":true}\0\
              {\"method\":\"org.example.Open\"}\0",
        ]
        .map(|read| {
            MockSocket::with_reads(
                &[read],
                #[cfg(feature = "std")]
                Vec::new(),
            )
        });
        let gate = Rc::new(ReplyGate::default());
        let server = Server::new(Sockets(Some(sockets.into())), Deferring(gate.clone()));

        let mut run = pin!(server.run_until(gate.replying.raised()));
        let mut cx = Context::from_waker(Waker::noop());
        let stopped = (0..100)
            .find_map(|_| match run.as_mut().poll(&mut cx) {
                Poll::Ready(stopped) => Some(stopped),
                Poll::Pending => None,
            })
            .expect("the server didn't stop");
        // Each connection got the reply to its call, the second one that of `Open` alone.
        let connections = stopped.unwrap().connections;
        assert_eq!(connections.len(), 2);
        for conn in &connections {
            assert_eq!(
                conn.write().write_half().written_data(),
                b"{\"continues\":false}\0"
            );
        }
    }

    #[tokio::test]
    async fn deferred_reply_is_written_as_a_single_one() {
        for (call, written) in [
            (
                &b"{\"method\":\"org.example.Defer\"}\0"[..],
                &b"{\"continues\":false}\0"[..],
            ),
            (
                b"{\"method\":\"org.example.Fail\"}\0",
                b"{\"error\":\"org.varlink.service.InvalidParameter\",\
                   \"parameters\":{\"parameter\":\"fail\"}}\0",
            ),
            // A one-way call gets no reply.
            (b"{\"method\":\"org.example.Defer\",\"oneway\":true}\0", b""),
        ] {
            let socket = MockSocket::with_reads(
                &[call],
                #[cfg(feature = "std")]
                Vec::new(),
            );
            let gate = Rc::new(ReplyGate::default());
            gate.open.raise();
            let server = Server::new(ReadyListener::new(socket), Deferring(gate.clone()));
            let stopped = server.run_until(gate.replying.raised()).await.unwrap();
            assert_eq!(gate.replied.get(), 1);
            let [conn] = <[_; 1]>::try_from(stopped.connections).unwrap();
            assert_eq!(
                conn.write().write_half().written_data(),
                written,
                "{:?}",
                core::str::from_utf8(call)
            );
        }
    }

    #[tokio::test]
    async fn connection_without_deferred_reply_is_closed() {
        let reads: [&[u8]; 1] =
            [b"{\"method\":\"org.example.Never\"}\0{\"method\":\"org.example.Open\"}\0"];
        let socket = MockSocket::with_reads(
            &reads,
            #[cfg(feature = "std")]
            Vec::new(),
        );
        let gate = Rc::new(ReplyGate::default());
        Server::new(ReadyListener::new(socket), Deferring(gate.clone()))
            .run()
            .await
            .unwrap();
        // The call after the one that got no reply wasn't handled.
        assert!(!gate.open.raised.get());
    }

    #[tokio::test]
    async fn oneway_call_without_deferred_reply_keeps_its_connection() {
        let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Never\",\"oneway\":true}\0\
            {\"method\":\"org.example.Open\"}\0"];
        let socket = MockSocket::with_reads(
            &reads,
            #[cfg(feature = "std")]
            Vec::new(),
        );
        let gate = Rc::new(ReplyGate::default());
        Server::new(ReadyListener::new(socket), Deferring(gate.clone()))
            .run()
            .await
            .unwrap();
        // The client of a one-way call waits for no reply, so the next call was handled.
        assert!(gate.open.raised.get());
    }

    #[tokio::test]
    async fn deferred_reply_refusing_an_upgrade_keeps_its_connection() {
        for (call, written) in [
            // An error reply refuses the upgrade.
            (
                &b"{\"method\":\"org.example.Fail\",\"upgrade\":true}\0"[..],
                &b"{\"error\":\"org.varlink.service.InvalidParameter\",\
                    \"parameters\":{\"parameter\":\"fail\"}}\0{\"continues\":false}\0"[..],
            ),
            // A one-way call gets no reply that could confirm its upgrade.
            (
                b"{\"method\":\"org.example.Defer\",\"oneway\":true,\"upgrade\":true}\0",
                b"{\"continues\":false}\0",
            ),
        ] {
            // The call after it is handled, and gets its reply.
            let read = [call, b"{\"method\":\"org.example.Defer\"}\0"].concat();
            let log = Rc::new(RefCell::new(Vec::new()));
            let socket = Copying::new(
                MockSocket::with_reads(
                    &[&read],
                    #[cfg(feature = "std")]
                    Vec::new(),
                ),
                log.clone(),
            );
            let gate = Rc::new(ReplyGate::default());
            gate.open.raise();
            Server::new(ReadyListener::new(socket), Deferring(gate.clone()))
                .run()
                .await
                .unwrap();
            assert_eq!(gate.replied.get(), 2, "{:?}", core::str::from_utf8(call));
            assert_eq!(*log.borrow(), written, "{:?}", core::str::from_utf8(call));
        }
    }

    #[test]
    fn deferred_reply_confirming_an_upgrade_closes_its_connection_on_stop() {
        // The client reads 4 bytes of the reply, and makes room for more after a while, by which
        // time the server has stopped. The stop comes as the reply does, or before it.
        for stop_first in [false, true] {
            let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Defer\",\"upgrade\":true}\0"];
            let log = Rc::new(RefCell::new(Vec::new()));
            let socket = Copying::new(
                MockSocket::with_reads(
                    &reads,
                    #[cfg(feature = "std")]
                    Vec::new(),
                )
                .writing_in_chunks(4),
                log.clone(),
            );
            let gate = Rc::new(ReplyGate::default());
            let stop = Flag::default();
            let server = Server::new(ReadyListener::new(socket), Deferring(gate.clone()));
            let stopping = async {
                if stop_first {
                    stop.raised().await
                } else {
                    gate.replying.raised().await
                }
            };
            let mut run = pin!(server.run_until(stopping));
            let mut cx = Context::from_waker(Waker::noop());
            for _ in 0..10 {
                assert!(run.as_mut().poll(&mut cx).is_pending());
            }
            if stop_first {
                stop.raise();
                assert!(run.as_mut().poll(&mut cx).is_pending());
            }
            gate.open.raise();
            let stopped = (0..100)
                .find_map(|_| match run.as_mut().poll(&mut cx) {
                    Poll::Ready(stopped) => Some(stopped),
                    Poll::Pending => None,
                })
                .expect("the server didn't stop");
            // The upgrade was confirmed without any state to take the connection over with, by
            // the part of the reply that went without waiting for the client.
            assert!(
                stopped.unwrap().connections.is_empty(),
                "stop_first: {stop_first}"
            );
            assert_eq!(*log.borrow(), b"{\"co", "stop_first: {stop_first}");
        }
    }

    #[test]
    fn stop_waits_for_every_deferred_reply() {
        // The replies all come at once, after the stop. The first one confirms the upgrade that its
        // call asked for, which closes its connection, and the server goes on waiting for the
        // others, and goes on after it gives back the connection of one of them.
        let sockets = [
            &b"{\"method\":\"org.example.Defer\",\"upgrade\":true}\0"[..],
            b"{\"method\":\"org.example.Defer\"}\0",
            b"{\"method\":\"org.example.Defer\"}\0",
        ]
        .map(|read| {
            MockSocket::with_reads(
                &[read],
                #[cfg(feature = "std")]
                Vec::new(),
            )
        });
        let gate = Rc::new(ReplyGate::default());
        let stop = Flag::default();
        let server = Server::new(Sockets(Some(sockets.into())), Deferring(gate.clone()));
        let mut run = pin!(server.run_until(stop.raised()));
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..10 {
            assert!(run.as_mut().poll(&mut cx).is_pending());
        }
        stop.raise();
        assert!(run.as_mut().poll(&mut cx).is_pending());

        gate.open.raise();
        let Poll::Ready(stopped) = run.as_mut().poll(&mut cx) else {
            panic!("the server didn't stop once the deferred replies came");
        };
        let connections = stopped.unwrap().connections;
        assert_eq!(connections.len(), 2);
        for conn in &connections {
            assert_eq!(
                conn.write().write_half().written_data(),
                b"{\"continues\":false}\0"
            );
        }
    }

    #[test]
    fn upgraded_connections_are_served_while_stop_waits_for_deferred_replies() {
        // The deferred reply to the `Finish` call comes once the transfer over the connection that
        // the `Start` call upgraded completes, which it's only let start after the stop.
        let start: &[&[u8]] = &[b"{\"method\":\"org.example.Start\",\"upgrade\":true}\0"];
        let finish: &[&[u8]] = &[b"{\"method\":\"org.example.Finish\"}\0"];
        let sockets = [start, finish].map(|reads| {
            MockSocket::with_reads(
                reads,
                #[cfg(feature = "std")]
                Vec::new(),
            )
        });
        let transfer = Rc::new(Transfer::default());
        let release = Rc::new(Flag::default());
        let server = Server::new(
            Sockets(Some(sockets.into())),
            DeferredTransfer(transfer.clone(), release.clone()),
        );
        let stop = Flag::default();
        stop_waits_for_the_deferred_transfer(
            server.run_until(stop.raised()),
            &transfer,
            &release,
            &stop,
            |stopped| stopped.unwrap().connections.len(),
        );
    }

    // Poll `run`, a server that stops once `stop` is raised, until it has upgraded the connection
    // of a `Start` call of a `DeferredTransfer` service and deferred the reply to a `Finish` call,
    // then stop it, and let the transfer start once it's stopped. Check that the server goes on
    // serving the upgraded connection until the transfer completes and the reply comes, and that
    // it then gives back the connection of the `Finish` call alone, as `connections` counts them.
    pub(super) fn stop_waits_for_the_deferred_transfer<Run, Stopped, Connections>(
        run: Run,
        transfer: &Transfer,
        release: &Flag,
        stop: &Flag,
        connections: Connections,
    ) where
        Run: Future<Output = Stopped>,
        Connections: FnOnce(Stopped) -> usize,
    {
        let mut run = pin!(run);
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..10 {
            assert!(run.as_mut().poll(&mut cx).is_pending());
        }
        stop.raise();
        for _ in 0..10 {
            assert!(run.as_mut().poll(&mut cx).is_pending());
        }

        release.raise();
        let stopped = (0..100)
            .find_map(|_| match run.as_mut().poll(&mut cx) {
                Poll::Ready(stopped) => Some(stopped),
                Poll::Pending => None,
            })
            .expect("the server didn't stop");
        assert!(transfer.done.raised.get());
        assert_eq!(connections(stopped), 1);
    }

    #[test]
    fn stop_waits_for_deferred_replies() {
        // The client reads 4 bytes of the reply, and makes room for more after a while, by which
        // time the server has stopped. The call defers its reply at once, or only once the server
        // has stopped, while it's handled.
        for (call, later) in [
            (&b"{\"method\":\"org.example.Defer\"}\0"[..], false),
            (b"{\"method\":\"org.example.DeferLater\"}\0", true),
        ] {
            let reads: [&[u8]; 2] = [call, b"{\"method\":\"org.example.Open\"}\0"];
            let socket = MockSocket::with_reads(
                &reads,
                #[cfg(feature = "std")]
                Vec::new(),
            )
            .writing_in_chunks(4);
            let gate = Rc::new(ReplyGate::default());
            let stop = Flag::default();
            let server = Server::new(ReadyListener::new(socket), Deferring(gate.clone()));
            let run = async {
                let stopped = server.run_until(stop.raised()).await.unwrap();
                let [conn] = <[_; 1]>::try_from(stopped.connections).unwrap();

                conn
            };
            stop_waits_for_the_deferred_reply(run, &gate, &stop, later);
        }
    }

    // Poll `run`, a server that stops once `stop` is raised and gives back its only connection,
    // whose call defers its reply at once, or only once the server has stopped if `later`. Check
    // that the server waits for the reply, and gives the connection back with what of the reply
    // waits for the client, who reads 4 bytes of it and makes room for more after a while.
    pub(super) fn stop_waits_for_the_deferred_reply<Run>(
        run: Run,
        gate: &ReplyGate,
        stop: &Flag,
        later: bool,
    ) where
        Run: Future<Output = Connection<MockSocket>>,
    {
        let mut run = pin!(run);
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..10 {
            assert!(run.as_mut().poll(&mut cx).is_pending());
        }
        // The server stops, but the deferred reply hasn't come yet.
        stop.raise();
        for _ in 0..10 {
            assert!(run.as_mut().poll(&mut cx).is_pending());
        }
        if later {
            // The call defers its reply only now.
            gate.deferring.raise();
            for _ in 0..10 {
                assert!(run.as_mut().poll(&mut cx).is_pending());
            }
        }

        gate.open.raise();
        let Poll::Ready(mut conn) = run.as_mut().poll(&mut cx) else {
            panic!("the server didn't stop once the deferred reply came, later: {later}");
        };
        // The server wrote what went without waiting for the client, and the connection has the
        // rest. The call after the one in progress wasn't handled.
        assert_eq!(conn.write().write_half().written_data(), b"{\"co");
        assert_eq!(gate.replied.get(), 1);
        {
            let mut flush = pin!(conn.flush());
            (0..100)
                .find_map(|_| match flush.as_mut().poll(&mut cx) {
                    Poll::Ready(flushed) => Some(flushed),
                    Poll::Pending => None,
                })
                .expect("the rest of the reply wasn't written")
                .unwrap();
        }
        assert_eq!(
            conn.write().write_half().written_data(),
            b"{\"continues\":false}\0"
        );
    }

    #[tokio::test]
    async fn server_stopped_at_once_accepts_nothing() {
        let socket = MockSocket::with_responses(&[]);
        let server = Server::new(
            ReadyListener::new(socket),
            Stopping(Rc::new(Calls::stopping_after(0))),
        );
        let stopped = server.run_until(core::future::ready(())).await.unwrap();
        assert!(stopped.connections.is_empty());
        // The listener still has the connection that it didn't hand out.
        let mut listener = stopped.listener;
        let accepted = listener::Listener::accept(&mut listener).await.unwrap();
        assert!(accepted.is_some());
    }

    // Serves a connection that reads `reads` until the end or until it's handed over, with the
    // service that `new` creates.
    async fn serve<New, Svc>(reads: &[&[u8]], new: New) -> Rc<RefCell<State>>
    where
        New: FnOnce(Rc<RefCell<State>>) -> Svc,
        Svc: Service<MockSocket>,
    {
        let state = Rc::new(RefCell::new(State::default()));
        let socket = MockSocket::with_reads(
            reads,
            #[cfg(feature = "std")]
            Vec::new(),
        );
        Server::new(ReadyListener::new(socket), new(state.clone()))
            .run()
            .await
            .unwrap();

        state
    }

    #[derive(Debug, Default)]
    struct State {
        handled: usize,
        upgraded: Vec<(Upgraded<MockSocket>, &'static str)>,
    }

    #[derive(Debug)]
    struct TestService(Rc<RefCell<State>>);

    #[derive(Debug, Deserialize)]
    #[serde(tag = "method")]
    enum Method {
        #[serde(rename = "org.example.Upgrade")]
        Upgrade,
        #[serde(rename = "org.example.Refuse")]
        Refuse,
    }

    impl Service<MockSocket> for TestService {
        type MethodCall<'de> = Method;
        type ReplyParams<'ser>
            = ()
        where
            Self: 'ser;
        type ReplyStreamParams = ();
        type ReplyStreamError = Infallible;
        type ReplyStream = futures_util::stream::Empty<ReplyStreamItem<(), Infallible>>;
        type ReplyError<'ser>
            = varlink_service::Error<'ser>
        where
            Self: 'ser;
        type Upgrade = Recording;

        async fn handle<'ser>(
            &'ser mut self,
            method: &'ser Call<Self::MethodCall<'_>>,
            _peer_info: PeerInfo<'_, MockSocket>,
            #[cfg(feature = "std")] _fds: Vec<std::os::fd::OwnedFd>,
        ) -> HandleResult<(), Self::ReplyStream, varlink_service::Error<'ser>, Recording> {
            self.0.borrow_mut().handled += 1;
            let reply = match method.method() {
                Method::Upgrade => MethodReply::Upgrade(
                    None,
                    Recording {
                        state: self.0.clone(),
                        label: "upgraded",
                    },
                ),
                Method::Refuse => MethodReply::Error(varlink_service::Error::InvalidParameter {
                    parameter: "upgrade".into(),
                }),
            };

            #[cfg(feature = "std")]
            return (reply, Vec::new());
            #[cfg(not(feature = "std"))]
            return reply;
        }
    }

    // Takes over the upgraded connections by recording their sockets, along with its label.
    #[derive(Debug)]
    struct Recording {
        state: Rc<RefCell<State>>,
        label: &'static str,
    }

    impl TakeOver<MockSocket> for Recording {
        async fn take_over(self, socket: Upgraded<MockSocket>) {
            // The socket is only taken over once the server polls the future.
            self.state.borrow_mut().upgraded.push((socket, self.label));
        }
    }

    // Confirms all upgrades, with a single reply or not, but doesn't take over the upgraded
    // connections.
    #[derive(Debug)]
    struct Closing {
        state: Rc<RefCell<State>>,
        single: bool,
    }

    impl Service<MockSocket> for Closing {
        type MethodCall<'de> = Method;
        type ReplyParams<'ser>
            = ()
        where
            Self: 'ser;
        type ReplyStreamParams = ();
        type ReplyStreamError = Infallible;
        type ReplyStream = futures_util::stream::Empty<ReplyStreamItem<(), Infallible>>;
        type ReplyError<'ser>
            = varlink_service::Error<'ser>
        where
            Self: 'ser;
        type Upgrade = ();

        async fn handle<'ser>(
            &'ser mut self,
            _method: &'ser Call<Self::MethodCall<'_>>,
            _peer_info: PeerInfo<'_, MockSocket>,
            #[cfg(feature = "std")] _fds: Vec<std::os::fd::OwnedFd>,
        ) -> HandleResult<(), Self::ReplyStream, varlink_service::Error<'ser>> {
            self.state.borrow_mut().handled += 1;
            let reply = if self.single {
                MethodReply::Single(None)
            } else {
                MethodReply::Upgrade(None, ())
            };

            #[cfg(feature = "std")]
            return (reply, Vec::new());
            #[cfg(not(feature = "std"))]
            return reply;
        }
    }

    // Serves a transfer over the connection that a `Start` call upgrades, which a `Finish` call on
    // another connection waits for.
    #[derive(Debug)]
    pub(super) struct Transferring(pub(super) Rc<Transfer>);

    #[derive(Debug, Default)]
    pub(super) struct Transfer {
        // Raised by the `Finish` call for the transfer to complete.
        pub(super) go: Flag,
        // Raised by the transfer once it's complete.
        pub(super) done: Flag,
    }

    #[derive(Debug, Deserialize)]
    #[serde(tag = "method")]
    pub(super) enum TransferMethod {
        #[serde(rename = "org.example.Start")]
        Start,
        #[serde(rename = "org.example.Finish")]
        Finish,
    }

    impl Service<MockSocket> for Transferring {
        type MethodCall<'de> = TransferMethod;
        type ReplyParams<'ser>
            = ()
        where
            Self: 'ser;
        type ReplyStreamParams = ();
        type ReplyStreamError = Infallible;
        type ReplyStream = futures_util::stream::Empty<ReplyStreamItem<(), Infallible>>;
        type ReplyError<'ser>
            = varlink_service::Error<'ser>
        where
            Self: 'ser;
        type Upgrade = Transferred;

        async fn handle<'ser>(
            &'ser mut self,
            method: &'ser Call<Self::MethodCall<'_>>,
            _peer_info: PeerInfo<'_, MockSocket>,
            #[cfg(feature = "std")] _fds: Vec<std::os::fd::OwnedFd>,
        ) -> HandleResult<(), Self::ReplyStream, varlink_service::Error<'ser>, Transferred>
        {
            let reply = match method.method() {
                TransferMethod::Start => MethodReply::Upgrade(None, Transferred(self.0.clone())),
                TransferMethod::Finish => {
                    self.0.go.raise();
                    self.0.done.raised().await;

                    MethodReply::Single(None)
                }
            };

            #[cfg(feature = "std")]
            return (reply, Vec::new());
            #[cfg(not(feature = "std"))]
            return reply;
        }
    }

    // Takes over the connection that a `Start` call upgrades, to complete the transfer over it once
    // the `Finish` call lets it.
    #[derive(Debug)]
    pub(super) struct Transferred(Rc<Transfer>);

    impl TakeOver<MockSocket> for Transferred {
        async fn take_over(self, _socket: Upgraded<MockSocket>) {
            self.0.go.raised().await;
            self.0.done.raise();
        }
    }

    // How many calls `Stopping` handled, and the flag that it raises once it handled as many as it
    // was told to, and how many upgraded connections it took over.
    #[derive(Debug)]
    pub(super) struct Calls {
        pub(super) handled: Cell<usize>,
        pub(super) counted: Cell<usize>,
        pub(super) taken_over: Cell<usize>,
        stop_after: usize,
        pub(super) stop: Flag,
    }

    impl Calls {
        pub(super) fn stopping_after(stop_after: usize) -> Self {
            Self {
                handled: Cell::new(0),
                counted: Cell::new(0),
                taken_over: Cell::new(0),
                stop_after,
                stop: Flag::default(),
            }
        }
    }

    // Counts the calls that it handles, streams replies that never come, or a single one that
    // raises the stop, and parks the upgraded connections.
    #[derive(Debug)]
    pub(super) struct Stopping(pub(super) Rc<Calls>);

    #[derive(Debug, Deserialize)]
    #[serde(tag = "method")]
    pub(super) enum StoppingMethod {
        #[serde(rename = "org.example.Count")]
        Count,
        #[serde(rename = "org.example.Stream")]
        Stream,
        #[serde(rename = "org.example.StreamAndStop")]
        StreamAndStop,
        #[serde(rename = "org.example.Upgrade")]
        Upgrade,
    }

    impl Service<MockSocket> for Stopping {
        type MethodCall<'de> = StoppingMethod;
        type ReplyParams<'ser>
            = ()
        where
            Self: 'ser;
        type ReplyStreamParams = ();
        type ReplyStreamError = Infallible;
        type ReplyStream = Replies;
        type ReplyError<'ser>
            = varlink_service::Error<'ser>
        where
            Self: 'ser;
        type Upgrade = Parked;

        async fn handle<'ser>(
            &'ser mut self,
            method: &'ser Call<Self::MethodCall<'_>>,
            _peer_info: PeerInfo<'_, MockSocket>,
            #[cfg(feature = "std")] _fds: Vec<std::os::fd::OwnedFd>,
        ) -> HandleResult<(), Self::ReplyStream, varlink_service::Error<'ser>, Parked> {
            let calls = &self.0;
            calls.handled.set(calls.handled.get() + 1);
            if calls.handled.get() == calls.stop_after {
                calls.stop.raise();
            }
            let reply = match method.method() {
                StoppingMethod::Count => {
                    calls.counted.set(calls.counted.get() + 1);

                    MethodReply::Single(None)
                }
                StoppingMethod::Stream => MethodReply::Multi(Replies(None)),
                StoppingMethod::StreamAndStop => MethodReply::Multi(Replies(Some(calls.clone()))),
                StoppingMethod::Upgrade => MethodReply::Upgrade(None, Parked(calls.clone())),
            };

            #[cfg(feature = "std")]
            return (reply, Vec::new());
            #[cfg(not(feature = "std"))]
            return reply;
        }
    }

    // The replies that a call of `Stopping` streams: a single one, which raises the stop of the
    // calls as it comes, and then none, ever.
    #[derive(Debug)]
    pub(super) struct Replies(Option<Rc<Calls>>);

    impl futures_util::Stream for Replies {
        type Item = ReplyStreamItem<(), Infallible>;

        fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let Some(calls) = self.0.take() else {
                return Poll::Pending;
            };
            calls.stop.raise();
            let reply = Ok(Reply::new(None).set_continues(Some(true)));

            #[cfg(feature = "std")]
            return Poll::Ready(Some((reply, Vec::new())));
            #[cfg(not(feature = "std"))]
            return Poll::Ready(Some(reply));
        }
    }

    // Takes over an upgraded connection, counting it among those of the calls, and keeps it until
    // it's dropped.
    #[derive(Debug)]
    pub(super) struct Parked(Rc<Calls>);

    impl TakeOver<MockSocket> for Parked {
        fn take_over(self, socket: Upgraded<MockSocket>) -> impl Future<Output = ()> {
            let calls = &self.0;
            calls.taken_over.set(calls.taken_over.get() + 1);

            async move {
                let _socket = socket;
                core::future::pending().await
            }
        }
    }

    // A flag that futures can wait to be raised.
    #[derive(Debug, Default)]
    pub(super) struct Flag {
        pub(super) raised: Cell<bool>,
        waker: RefCell<Option<Waker>>,
    }

    impl Flag {
        pub(super) fn raise(&self) {
            self.raised.set(true);
            if let Some(waker) = self.waker.take() {
                waker.wake();
            }
        }

        pub(super) async fn raised(&self) {
            poll_fn(|cx| {
                if self.raised.get() {
                    return Poll::Ready(());
                }
                *self.waker.borrow_mut() = Some(cx.waker().clone());

                Poll::Pending
            })
            .await
        }
    }

    // A gate that the deferred replies of `Defer` calls wait for, which `Open` calls open.
    #[derive(Debug, Default)]
    pub(super) struct ReplyGate {
        pub(super) open: Flag,
        // Raised to let the `DeferLater` calls defer their replies, which they wait for first.
        pub(super) deferring: Flag,
        // Raised as a deferred reply comes.
        pub(super) replying: Flag,
        // The deferred replies that came.
        pub(super) replied: Cell<usize>,
    }

    // Defers the replies to `Defer` and `Fail` calls until the gate opens, as it does those of
    // `DeferLater` calls once `deferring` is raised, never replies to `Never` calls, and opens the
    // gate on `Open` calls, and on `OpenAndWait` calls, which then wait for a deferred reply to
    // come.
    #[derive(Debug)]
    pub(super) struct Deferring(pub(super) Rc<ReplyGate>);

    #[derive(Debug, Deserialize)]
    #[serde(tag = "method")]
    pub(super) enum DeferringMethod {
        #[serde(rename = "org.example.Defer")]
        Defer,
        #[serde(rename = "org.example.DeferLater")]
        DeferLater,
        #[serde(rename = "org.example.Fail")]
        Fail,
        #[serde(rename = "org.example.Never")]
        Never,
        #[serde(rename = "org.example.Open")]
        Open,
        #[serde(rename = "org.example.OpenAndWait")]
        OpenAndWait,
    }

    impl<Sock> Service<Sock> for Deferring
    where
        Sock: Socket,
    {
        type MethodCall<'de> = DeferringMethod;
        type ReplyParams<'ser>
            = ()
        where
            Self: 'ser;
        type ReplyStreamParams = ();
        type ReplyStreamError = varlink_service::Error<'static>;
        type ReplyStream = GatedReply;
        type ReplyError<'ser>
            = varlink_service::Error<'ser>
        where
            Self: 'ser;
        type Upgrade = ();

        async fn handle<'ser>(
            &'ser mut self,
            method: &'ser Call<Self::MethodCall<'_>>,
            _peer_info: PeerInfo<'_, Sock>,
            #[cfg(feature = "std")] _fds: Vec<std::os::fd::OwnedFd>,
        ) -> HandleResult<(), GatedReply, varlink_service::Error<'ser>> {
            let gate = &self.0;
            let reply = match method.method() {
                DeferringMethod::Defer => MethodReply::Deferred(GatedReply {
                    gate: Some(gate.clone()),
                    fail: false,
                }),
                DeferringMethod::DeferLater => {
                    gate.deferring.raised().await;

                    MethodReply::Deferred(GatedReply {
                        gate: Some(gate.clone()),
                        fail: false,
                    })
                }
                DeferringMethod::Fail => MethodReply::Deferred(GatedReply {
                    gate: Some(gate.clone()),
                    fail: true,
                }),
                DeferringMethod::Never => MethodReply::Deferred(GatedReply {
                    gate: None,
                    fail: false,
                }),
                DeferringMethod::Open => {
                    gate.open.raise();

                    MethodReply::Single(None)
                }
                DeferringMethod::OpenAndWait => {
                    gate.open.raise();
                    gate.replying.raised().await;

                    MethodReply::Single(None)
                }
            };

            #[cfg(feature = "std")]
            return (reply, Vec::new());
            #[cfg(not(feature = "std"))]
            return reply;
        }
    }

    // The deferred reply of `Deferring`, which comes once the gate opens, or never comes if it
    // has no gate. It's a stream that ends after it.
    #[derive(Debug)]
    pub(super) struct GatedReply {
        gate: Option<Rc<ReplyGate>>,
        fail: bool,
    }

    impl futures_util::Stream for GatedReply {
        type Item = ReplyStreamItem<(), varlink_service::Error<'static>>;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let Some(gate) = self.gate.clone() else {
                return Poll::Ready(None);
            };
            if !gate.open.raised.get() {
                *gate.open.waker.borrow_mut() = Some(cx.waker().clone());

                return Poll::Pending;
            }
            self.gate = None;
            gate.replied.set(gate.replied.get() + 1);
            gate.replying.raise();
            let reply = if self.fail {
                Err(varlink_service::Error::InvalidParameter {
                    parameter: "fail".into(),
                })
            } else {
                Ok(Reply::new(None))
            };

            #[cfg(feature = "std")]
            return Poll::Ready(Some((reply, Vec::new())));
            #[cfg(not(feature = "std"))]
            return Poll::Ready(Some(reply));
        }
    }

    // Upgrades the connection of a `Start` call, for the transfer over it that a `Finish` call
    // waits for, as `Transferring` does, but defers the reply to the `Finish` call, and lets the
    // transfer start only once `release` is raised.
    #[derive(Debug)]
    pub(super) struct DeferredTransfer(pub(super) Rc<Transfer>, pub(super) Rc<Flag>);

    impl Service<MockSocket> for DeferredTransfer {
        type MethodCall<'de> = TransferMethod;
        type ReplyParams<'ser>
            = ()
        where
            Self: 'ser;
        type ReplyStreamParams = ();
        type ReplyStreamError = Infallible;
        type ReplyStream = TransferReply;
        type ReplyError<'ser>
            = varlink_service::Error<'ser>
        where
            Self: 'ser;
        type Upgrade = Transferred;

        async fn handle<'ser>(
            &'ser mut self,
            method: &'ser Call<Self::MethodCall<'_>>,
            _peer_info: PeerInfo<'_, MockSocket>,
            #[cfg(feature = "std")] _fds: Vec<std::os::fd::OwnedFd>,
        ) -> HandleResult<(), TransferReply, varlink_service::Error<'ser>, Transferred> {
            let reply = match method.method() {
                TransferMethod::Start => MethodReply::Upgrade(None, Transferred(self.0.clone())),
                TransferMethod::Finish => MethodReply::Deferred(TransferReply {
                    transfer: Some(self.0.clone()),
                    release: self.1.clone(),
                }),
            };

            #[cfg(feature = "std")]
            return (reply, Vec::new());
            #[cfg(not(feature = "std"))]
            return reply;
        }
    }

    // The deferred reply of `DeferredTransfer`, which lets the transfer start once `release` is
    // raised, and comes once the transfer completes. It's a stream that ends after it.
    #[derive(Debug)]
    pub(super) struct TransferReply {
        transfer: Option<Rc<Transfer>>,
        release: Rc<Flag>,
    }

    impl futures_util::Stream for TransferReply {
        type Item = ReplyStreamItem<(), Infallible>;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let Some(transfer) = self.transfer.clone() else {
                return Poll::Ready(None);
            };
            if !self.release.raised.get() {
                *self.release.waker.borrow_mut() = Some(cx.waker().clone());

                return Poll::Pending;
            }
            transfer.go.raise();
            if !transfer.done.raised.get() {
                *transfer.done.waker.borrow_mut() = Some(cx.waker().clone());

                return Poll::Pending;
            }
            self.transfer = None;
            let reply = Ok(Reply::new(None));

            #[cfg(feature = "std")]
            return Poll::Ready(Some((reply, Vec::new())));
            #[cfg(not(feature = "std"))]
            return Poll::Ready(Some(reply));
        }
    }

    // A mock socket that also copies what it writes to `log`, which outlives it, so that a test can
    // see what was written to a connection that the server closed.
    #[derive(Debug)]
    pub(super) struct Copying {
        socket: MockSocket,
        log: Rc<RefCell<Vec<u8>>>,
    }

    impl Copying {
        pub(super) fn new(socket: MockSocket, log: Rc<RefCell<Vec<u8>>>) -> Self {
            Self { socket, log }
        }
    }

    impl Socket for Copying {
        type ReadHalf = <MockSocket as Socket>::ReadHalf;
        type WriteHalf = CopyingWriteHalf;

        fn split(self) -> (Self::ReadHalf, Self::WriteHalf) {
            let (read, write) = self.socket.split();

            (
                read,
                CopyingWriteHalf {
                    write,
                    log: self.log,
                },
            )
        }

        fn join(read: Self::ReadHalf, write: Self::WriteHalf) -> crate::Result<Self> {
            let socket = MockSocket::join(read, write.write)?;

            Ok(Self {
                socket,
                log: write.log,
            })
        }
    }

    #[derive(Debug)]
    pub(super) struct CopyingWriteHalf {
        write: MockWriteHalf,
        log: Rc<RefCell<Vec<u8>>>,
    }

    impl WriteHalf for CopyingWriteHalf {
        async fn write(
            &mut self,
            buf: &[u8],
            #[cfg(feature = "std")] fds: &[impl std::os::fd::AsFd],
            #[cfg(all(feature = "std", target_os = "linux"))] credentials: Option<
                &crate::connection::PassedCredentials,
            >,
        ) -> crate::Result<usize> {
            let written = self.write.write(
                buf,
                #[cfg(feature = "std")]
                fds,
                #[cfg(all(feature = "std", target_os = "linux"))]
                credentials,
            );
            let len = written.await?;
            self.log.borrow_mut().extend_from_slice(&buf[..len]);

            Ok(len)
        }
    }

    // Replies with the name that each call passes, borrowed from the call, once it has waited for
    // a poll with it, checks that the name didn't change meanwhile, and counts the calls.
    pub(super) struct Echo(pub(super) Rc<Cell<usize>>);

    #[derive(Debug, Deserialize)]
    #[serde(tag = "method", content = "parameters")]
    pub(super) enum EchoMethod<'a> {
        #[serde(rename = "org.example.Echo")]
        Echo {
            #[serde(borrow)]
            name: &'a str,
        },
    }

    #[derive(Debug, serde::Serialize)]
    pub(super) struct Echoed<'a> {
        name: &'a str,
    }

    impl Service<MockSocket> for Echo {
        type MethodCall<'de> = EchoMethod<'de>;
        type ReplyParams<'ser>
            = Echoed<'ser>
        where
            Self: 'ser;
        type ReplyStreamParams = ();
        type ReplyStreamError = Infallible;
        type ReplyStream = futures_util::stream::Empty<ReplyStreamItem<(), Infallible>>;
        type ReplyError<'ser>
            = varlink_service::Error<'ser>
        where
            Self: 'ser;
        type Upgrade = ();

        async fn handle<'ser>(
            &'ser mut self,
            method: &'ser Call<Self::MethodCall<'_>>,
            _peer_info: PeerInfo<'_, MockSocket>,
            #[cfg(feature = "std")] _fds: Vec<std::os::fd::OwnedFd>,
        ) -> HandleResult<Echoed<'ser>, Self::ReplyStream, varlink_service::Error<'ser>, ()>
        {
            let EchoMethod::Echo { name } = method.method();
            let mut before = [0; 8];
            before.copy_from_slice(name.as_bytes());
            let mut waited = false;
            poll_fn(|cx| {
                if waited {
                    return Poll::Ready(());
                }
                waited = true;
                cx.waker().wake_by_ref();

                Poll::Pending
            })
            .await;
            // Nothing read into the buffer that the name borrows while the call waited.
            assert_eq!(name.as_bytes(), before);
            assert!(matches!(*name, "AAAAAAAA" | "ZZZZZZZZ"), "{name}");
            self.0.set(self.0.get() + 1);
            let reply = MethodReply::Single(Some(Echoed { name }));

            #[cfg(feature = "std")]
            return (reply, Vec::new());
            #[cfg(not(feature = "std"))]
            return reply;
        }
    }

    // Hands out a connection each time it's polled while `ready` is above zero, and waits
    // otherwise. The first connection sends `call`, if any, and then nothing, and the others send
    // nothing at all.
    #[derive(Debug)]
    struct Gated {
        ready: Rc<Cell<usize>>,
        call: Option<&'static [u8]>,
    }

    impl listener::Listener for Gated {
        type Socket = Idle;

        async fn accept(&mut self) -> crate::Result<Option<Connection<Idle>>> {
            poll_fn(|_| match self.ready.get() {
                0 => Poll::Pending,
                ready => {
                    self.ready.set(ready - 1);

                    Poll::Ready(())
                }
            })
            .await;
            let idle = Idle {
                call: self.call.take(),
                canary: Canary::default(),
            };

            Ok(Some(Connection::new(idle)))
        }
    }

    // A service for connections that never send a call.
    struct Silent;

    impl Service<Idle> for Silent {
        type MethodCall<'de> = Method;
        type ReplyParams<'ser>
            = ()
        where
            Self: 'ser;
        type ReplyStreamParams = ();
        type ReplyStreamError = Infallible;
        type ReplyStream = futures_util::stream::Empty<ReplyStreamItem<(), Infallible>>;
        type ReplyError<'ser>
            = varlink_service::Error<'ser>
        where
            Self: 'ser;
        type Upgrade = ();

        async fn handle<'ser>(
            &'ser mut self,
            _method: &'ser Call<Self::MethodCall<'_>>,
            _peer_info: PeerInfo<'_, Idle>,
            #[cfg(feature = "std")] _fds: Vec<std::os::fd::OwnedFd>,
        ) -> HandleResult<(), Self::ReplyStream, varlink_service::Error<'ser>, ()> {
            unreachable!("no connection sends a call");
        }
    }

    // A socket that sends `call`, if any, and then nothing, whose reads that wait look at the
    // socket when they're dropped, as those of zruntime's sockets do.
    #[derive(Debug)]
    struct Idle {
        call: Option<&'static [u8]>,
        canary: Canary,
    }

    impl Socket for Idle {
        type ReadHalf = Idle;
        type WriteHalf = crate::test_utils::mock_socket::MockWriteHalf;

        fn split(self) -> (Self::ReadHalf, Self::WriteHalf) {
            (self, Self::WriteHalf::new())
        }

        fn join(read: Self::ReadHalf, _write: Self::WriteHalf) -> crate::Result<Self> {
            Ok(read)
        }
    }

    impl ReadHalf for Idle {
        async fn read(
            &mut self,
            buf: &mut [u8],
        ) -> crate::Result<crate::connection::socket::ReadResult> {
            if let Some(call) = self.call.take() {
                buf[..call.len()].copy_from_slice(call);

                return Ok(crate::connection::socket::ReadResult::new(call.len()));
            }
            let _looking = Looking(&self.canary);

            core::future::pending().await
        }
    }

    // Looks at the canary of its socket as it's dropped.
    struct Looking<'a>(&'a Canary);

    impl Drop for Looking<'_> {
        fn drop(&mut self) {
            assert_eq!(self.0.0, CANARY);
        }
    }

    // A value that a read looks at as it's dropped, which it finds intact while the socket is.
    #[derive(Debug)]
    struct Canary(u64);

    impl Default for Canary {
        fn default() -> Self {
            Self(CANARY)
        }
    }

    const CANARY: u64 = 0x5afe_5afe_5afe_5afe;

    // Hands out its sockets, one connection after the other, and then reports its closure.
    #[derive(Debug)]
    pub(super) struct Sockets(pub(super) Option<VecDeque<MockSocket>>);

    impl listener::Listener for Sockets {
        type Socket = MockSocket;

        async fn accept(&mut self) -> crate::Result<Option<Connection<MockSocket>>> {
            let Some(sockets) = &mut self.0 else {
                return core::future::pending().await;
            };
            let socket = sockets.pop_front();
            if socket.is_none() {
                self.0 = None;
            }

            Ok(socket.map(Connection::new))
        }
    }
}
