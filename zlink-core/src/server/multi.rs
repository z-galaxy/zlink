//! A server that serves each connection with a service of its own.

use alloc::{boxed::Box, vec::Vec};
use core::{
    fmt,
    future::{Future, poll_fn},
    mem,
    pin::{Pin, pin},
    task::Poll,
};

use futures_util::StreamExt;

use super::{
    Deferred, NextStep, enqueue_deferred, handle_call, listener,
    service::{self, TakeOver, Upgraded},
};
use crate::{Connection, connection::Socket};

/// A server that serves each connection with a service of its own.
///
/// [`Server`] serves all its connections with one service, which handles one method call at a time
/// so that its methods can take `&mut self` without any locks. A method that takes a while to reply
/// therefore holds up the method calls of all the other clients as well, unless it defers its reply
/// (see [`MethodReply::Deferred`]), which it can only do where it doesn't need the service while it
/// waits, as the future of the reply can't borrow it. This server makes a service for each
/// connection that it accepts instead, through a [`MakeService`], such as a closure that it calls
/// with the connection, and serves the connections concurrently: while the method handling a call
/// on one connection waits, such as for a timer or for I/O, the calls on the other connections are
/// handled and replied to. The calls on each connection are still handled one after the other, as
/// Varlink requires, and its methods still take `&mut self` without any locks, as nothing else
/// reaches the service of a connection. Each service is dropped along with its connection, once the
/// server finds the connection closed.
///
/// The connections take turns: in each round, each connection has at most one method call handled,
/// or one streamed or deferred reply sent, and at most one connection is accepted, so that neither
/// a client that keeps sending calls nor clients that keep connecting can hold up the others.
///
/// Like [`Server`], the server spawns no tasks: it serves all its connections from the task that
/// polls it, so a method that blocks the thread, rather than awaiting, still holds up every other
/// connection.
///
/// # Shared state
///
/// Services that share state, such as a counter of all the calls that the server handled, can each
/// hold an [`Rc`] of it, which `make_service` clones, with interior mutability such as a [`Cell`]
/// or a [`RefCell`]. Their calls interleave at every `.await`, so don't hold a borrow of a
/// `RefCell` across one: a call on another connection that borrows it meanwhile would panic.
///
/// [`Server`]: super::Server
/// [`MethodReply::Deferred`]: service::MethodReply::Deferred
/// [`Rc`]: alloc::rc::Rc
/// [`Cell`]: core::cell::Cell
/// [`RefCell`]: core::cell::RefCell
pub struct MultiServer<Listener, Make>
where
    Listener: listener::Listener,
    Make: MakeService<Listener::Socket>,
{
    listener: Listener,
    make_service: Make,
    /// The connections to serve along with those that the listener accepts, with their services.
    connections: Vec<(Connection<Listener::Socket>, Make::Service)>,
}

impl<Listener, Make> MultiServer<Listener, Make>
where
    Listener: listener::Listener,
    Make: MakeService<Listener::Socket>,
{
    /// Create a new server that serves each connection that `listener` accepts with the service
    /// that the closure `make_service` makes for it.
    ///
    /// `make_service` is called with each connection as it's accepted. A service that needs to know
    /// more of the peer at the other end, such as its credentials, can find it out in its methods,
    /// which are given a [`PeerInfo`], and keep it. [`MultiServer::from_make_service`] takes
    /// anything else that makes the services.
    ///
    /// A closure that's bound to a variable before it's passed needs the type of its argument, as
    /// in `|_conn: &mut _| ...`, for the compiler to infer that it takes a reference of any
    /// lifetime. Without it, the compiler finds no `run` or `run_until` method on the server.
    ///
    /// [`PeerInfo`]: crate::connection::PeerInfo
    pub fn new(listener: Listener, make_service: Make) -> Self
    where
        Make: FnMut(&mut Connection<Listener::Socket>) -> Make::Service,
    {
        Self::from_make_service(listener, make_service)
    }

    /// Create a new server that serves each connection that `listener` accepts with the service
    /// that `make_service` makes for it.
    ///
    /// This is [`MultiServer::new`] for anything else that makes the services, such as a type of
    /// your own that holds what they're made from, which also gives the server a type that can be
    /// named. A closure needs the type of its argument here, as in `|_conn: &mut _| ...`, which
    /// `new` infers.
    pub fn from_make_service(listener: Listener, make_service: Make) -> Self {
        Self {
            listener,
            make_service,
            connections: Vec::new(),
        }
    }

    /// Serve `connections` too, each with the service that it comes with, along with those that
    /// the listener accepts.
    ///
    /// These are connections that something else served before, such as a server that stopped
    /// (see [`MultiServer::run_until`]). The server goes on with each from where it was, as
    /// [`Server::with_connections`] does.
    ///
    /// [`Server::with_connections`]: super::Server::with_connections
    pub fn with_connections<Connections>(mut self, connections: Connections) -> Self
    where
        Connections: IntoIterator<Item = (Connection<Listener::Socket>, Make::Service)>,
    {
        self.connections.extend(connections);

        self
    }

    /// Run the server.
    ///
    /// The server serves each connection as [`Server::run`] does, until it's closed. If the
    /// listener stops accepting connections, the server returns once it's done with all of them.
    /// [`MultiServer::run_until`] stops it gracefully instead.
    ///
    /// If the listener fails to accept a connection, the server stops serving its connections as it
    /// does once the future given to [`MultiServer::run_until`] completes, and then returns the
    /// error, dropping the connections.
    ///
    /// # Caveats
    ///
    /// As for [`Server::run`], the returned future can't be treated as `Send`.
    ///
    /// [`Server::run`]: super::Server::run
    pub async fn run(self) -> crate::Result<()> {
        self.run_until(core::future::pending()).await?;

        Ok(())
    }

    /// Run the server until `stop` completes, and then stop it gracefully.
    ///
    /// The server serves its connections as [`MultiServer::run`] does until `stop` completes. It
    /// then stops accepting connections, and stops serving each connection as [`Server::run_until`]
    /// does, which handles the method call in progress on it first, and waits for its reply if the
    /// call deferred it (see [`MethodReply::Deferred`]). Once it has stopped serving all of them,
    /// the server returns its listener, `make_service` and the connections that it served, each
    /// with its service (see [`MultiStopped`]). Serving them again continues from where the server
    /// stopped (see [`MultiServer::with_connections`]), and dropping them shuts it down. As with
    /// [`Server::run_until`], the connections whose replies still stream, and those that were
    /// upgraded to another protocol, are closed, and their services dropped. Until then, the server
    /// goes on serving the upgraded connections, as a call in progress may wait for one, but it
    /// doesn't wait for them.
    ///
    /// Once `stop` completes, no other method call is handled on any connection, so a call in
    /// progress that waits for a call on another connection never completes, and neither does
    /// `run_until`. A method that waits for another client must also complete once the service is
    /// told to stop.
    ///
    /// If the listener stops accepting connections, the server returns once it's done with all of
    /// them, as [`MultiServer::run`] does, without any connection to give back. If the listener
    /// fails, the server returns the error, as [`MultiServer::run`] does.
    ///
    /// # Caveats
    ///
    /// As for [`Server::run`], the returned future can't be treated as `Send`.
    ///
    /// [`Server::run`]: super::Server::run
    /// [`Server::run_until`]: super::Server::run_until
    /// [`MethodReply::Deferred`]: service::MethodReply::Deferred
    pub async fn run_until<Stop>(self, stop: Stop) -> crate::Result<MultiStopped<Listener, Make>>
    where
        Stop: Future<Output = ()>,
    {
        let Self {
            mut listener,
            mut make_service,
            connections,
        } = self;
        let mut stop = pin!(stop);
        // Each connection that comes with the server first writes what it still has to write, such
        // as the rest of a reply that a server that stopped interrupted.
        let mut slots: Vec<Slot<Listener::Socket, Make::Service, _, _>> = connections
            .into_iter()
            .map(|(conn, service)| Slot::Writing {
                conn,
                service,
                next: NextStep::Receive,
            })
            .collect();
        let mut stopped = false;
        let mut listener_closed = false;
        // The error of the listener, which the server returns once it has stopped.
        let mut listener_error = None;

        loop {
            // Once stopped, the server only finishes the calls in progress, and their replies.
            if stopped && !slots.iter().any(Slot::is_busy) {
                break;
            }
            if listener_closed && slots.is_empty() {
                break;
            }

            // The futures that serve the connections, a turn of each at a time, and the one that
            // accepts the next connection, are polled until the server is to stop, accepts a
            // connection or is done with the connections. They're kept from one poll to the next so
            // that what they wait for wakes the server, and each poll is a round, in which each
            // connection takes a turn.
            let (stops, accepted) = {
                let mut accept = pin!((!stopped && !listener_closed).then(|| listener.accept()));
                // Once stopped, the server only takes turns on the connections that it still has to
                // finish something on, and on those that were upgraded, which a call in progress
                // may wait for. Each turn comes with whether its connection was upgraded.
                let mut turns: Vec<_> = slots
                    .iter_mut()
                    .filter(|slot| !stopped || slot.is_busy() || slot.is_upgraded())
                    .map(|slot| {
                        let upgraded = slot.is_upgraded();

                        (
                            upgraded,
                            Some(Box::pin(slot.turn(
                                stopped,
                                handle_next,
                                TakeOver::take_over,
                            ))),
                        )
                    })
                    .collect();
                let mut accepted = None;
                // Whether the server is done with a connection, which it then takes no more turns
                // on, for now if it's stopping, or for good.
                let mut done = false;
                let stops = poll_fn(|cx| {
                    // Stop comes first so that nothing more is accepted once it's time to.
                    if !stopped && stop.as_mut().poll(cx).is_ready() {
                        return Poll::Ready(true);
                    }
                    // At most one connection is accepted in a round, which polls the others all
                    // the same, so that a listener that always has a connection to accept can't
                    // keep them from being served.
                    if let Some(accept) = accept.as_mut().as_pin_mut()
                        && let Poll::Ready(conn) = accept.poll(cx)
                    {
                        accepted = Some(conn);
                    }
                    let mut turned = false;
                    for (i, (_, turn)) in turns.iter_mut().enumerate() {
                        let Some(serving) = turn else {
                            continue;
                        };
                        // A method call on the connection polled before this one may have
                        // completed `stop`, after which no call is to be handled.
                        if i > 0 && !stopped && stop.as_mut().poll(cx).is_ready() {
                            return Poll::Ready(true);
                        }
                        let Poll::Ready(slot) = serving.as_mut().poll(cx) else {
                            continue;
                        };
                        turned = true;
                        if matches!(slot, Slot::Closed) || (stopped && !slot.is_busy()) {
                            *turn = None;
                            done = true;
                        } else {
                            // The connection's next turn comes in the next round.
                            serving.set(slot.turn(stopped, handle_next, TakeOver::take_over));
                        }
                    }
                    // Once stopped, the server doesn't wait for the upgraded connections, which it
                    // only serves for the calls in progress.
                    let finished = turns
                        .iter()
                        .all(|(upgraded, turn)| turn.is_none() || (stopped && *upgraded));
                    if accepted.is_some() || (done && finished) {
                        return Poll::Ready(false);
                    }
                    if turned {
                        // The next round, once the other futures of the task had theirs.
                        cx.waker().wake_by_ref();
                    }

                    Poll::Pending
                })
                .await;

                (stops, accepted)
            };
            stopped |= stops;

            // What the round accepted is taken care of whether `stop` cut it short or not.
            match accepted {
                Some(Ok(Some(mut conn))) => {
                    let service = make_service.make_service(&mut conn);
                    slots.push(Slot::Reading { conn, service });
                    // The server yields once it has accepted a connection, as it does after a
                    // round in which a connection did something, so that a listener that always
                    // has a connection to accept can't keep the other futures of the task from
                    // running.
                    yield_now().await;
                }
                Some(Ok(None)) => listener_closed = true,
                Some(Err(e)) => {
                    warn!("Error accepting a connection, stopping the server: {:?}", e);
                    listener_error = Some(e);
                    stopped = true;
                }
                None => (),
            }
            slots.retain(|slot| !matches!(slot, Slot::Closed));
        }
        if let Some(e) = listener_error {
            return Err(e);
        }
        let served = slots.len();
        let connections: Vec<_> = slots.into_iter().filter_map(Slot::into_reading).collect();
        if stopped {
            debug!(
                "Stopped the server, giving back {} connections and closing {} that stream replies \
                 or were upgraded",
                connections.len(),
                served - connections.len(),
            );
        }

        Ok(MultiStopped {
            listener,
            make_service,
            connections,
        })
    }
}

impl<Listener, Make> fmt::Debug for MultiServer<Listener, Make>
where
    Listener: listener::Listener,
    Make: MakeService<Listener::Socket>,
    Make::Service: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MultiServer")
            .field("listener", &self.listener)
            .field("connections", &self.connections)
            .finish_non_exhaustive()
    }
}

/// What a [`MultiServer`] gives back as it stops (see [`MultiServer::run_until`]).
#[non_exhaustive]
pub struct MultiStopped<Listener, Make>
where
    Listener: listener::Listener,
    Make: MakeService<Listener::Socket>,
{
    /// The listener, which has accepted no more connections since the server stopped.
    pub listener: Listener,
    /// What makes the service of each connection.
    pub make_service: Make,
    /// The connections that the server served, each with its service, and each between two method
    /// calls, as [`Stopped::connections`] are.
    ///
    /// [`Stopped::connections`]: super::Stopped::connections
    pub connections: Vec<(Connection<Listener::Socket>, Make::Service)>,
}

impl<Listener, Make> fmt::Debug for MultiStopped<Listener, Make>
where
    Listener: listener::Listener,
    Make: MakeService<Listener::Socket>,
    Make::Service: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MultiStopped")
            .field("listener", &self.listener)
            .field("connections", &self.connections)
            .finish_non_exhaustive()
    }
}

/// What makes the service of each connection that a [`MultiServer`] accepts.
///
/// The server calls [`MakeService::make_service`] with each connection as it accepts it, and serves
/// the connection with the service that it returns until the connection is closed or the server
/// stops.
///
/// It's implemented for the closures and functions that take the connection and return its service,
/// which [`MultiServer::new`] takes. A type of your own that implements it, which
/// [`MultiServer::from_make_service`] takes, can hold what the services are made from, and gives
/// the server a type that can be named.
pub trait MakeService<Sock>
where
    Sock: Socket,
{
    /// The service of a connection.
    type Service: service::Service<Sock>;

    /// Make the service of `conn`, a connection that the server just accepted.
    fn make_service(&mut self, conn: &mut Connection<Sock>) -> Self::Service;
}

impl<Sock, F, Svc> MakeService<Sock> for F
where
    Sock: Socket,
    F: FnMut(&mut Connection<Sock>) -> Svc,
    Svc: service::Service<Sock>,
{
    type Service = Svc;

    fn make_service(&mut self, conn: &mut Connection<Sock>) -> Svc {
        self(conn)
    }
}

/// A connection that a [`MultiServer`] serves, with its service, in the state that it's in.
enum Slot<Sock, Service, Handling, TakingOver>
where
    Sock: Socket,
    Service: service::Service<Sock>,
{
    /// Waiting for the next method call.
    Reading {
        conn: Connection<Sock>,
        service: Service,
    },
    /// Handling a method call, in a future that holds the connection and the service: the call
    /// borrows the former, and the method the latter.
    Handling(Pin<Box<Handling>>),
    /// Writing what was enqueued, such as the reply to a method call, to go on with `next` once
    /// it's written.
    Writing {
        conn: Connection<Sock>,
        service: Service,
        next: NextStep<Service::ReplyStream, Service::Upgrade>,
    },
    /// Sending the replies of a stream, one at a time.
    Streaming {
        conn: Connection<Sock>,
        service: Service,
        stream: Service::ReplyStream,
    },
    /// Waiting for the reply that a method call deferred, the first item of the stream (see
    /// [`MethodReply::Deferred`]).
    ///
    /// [`MethodReply::Deferred`]: service::MethodReply::Deferred
    Deferring {
        conn: Connection<Sock>,
        service: Service,
        stream: Service::ReplyStream,
        deferred: Deferred,
    },
    /// Upgraded to another protocol, and served by the future that took the connection over. The
    /// service is dropped once the future completes, as it is with the connection otherwise.
    Upgraded {
        id: usize,
        taking_over: Pin<Box<TakingOver>>,
        _service: Service,
    },
    /// Closed, or failed, and so done with.
    Closed,
}

impl<Sock, Service, Handling, TakingOver> Slot<Sock, Service, Handling, TakingOver>
where
    Sock: Socket,
    Service: service::Service<Sock>,
    Handling: Future<Output = Handled<Sock, Service>>,
    TakingOver: Future<Output = ()>,
{
    /// Serve the connection until a method call on it is handled and its reply written or deferred,
    /// one streamed or deferred reply is sent, or it's closed, and then give the slot back for the
    /// next turn.
    ///
    /// The method call is handled in the future that `handle_next` gives, and an upgraded
    /// connection is served by the one that `take_over` gives. Once the server is `stopped`, only
    /// the call in progress is handled, and its reply written as far as it goes without waiting for
    /// the client. Dropping the future loses nothing: the connection goes on from where it was in
    /// the next turn.
    async fn turn<HandleNextFn, TakeOverFn>(
        &mut self,
        stopped: bool,
        handle_next: HandleNextFn,
        take_over: TakeOverFn,
    ) -> &mut Self
    where
        HandleNextFn: Fn(Connection<Sock>, Service) -> Handling,
        TakeOverFn: Fn(Service::Upgrade, Upgraded<Sock>) -> TakingOver,
    {
        loop {
            match self {
                Slot::Reading { conn, .. } => {
                    // The slot stays `Reading`, holding no call, until a call is buffered. A
                    // `Handling` slot is busy, so if it waited for the client, a server that stops
                    // would wait for the next call, and handle it, rather than give the connection
                    // back between two calls.
                    if let Err(e) = conn.read_mut().fill().await {
                        debug!("Error reading from client {}: {:?}", conn.id(), e);
                        *self = Slot::Closed;

                        return self;
                    }
                    let Slot::Reading { conn, service } = mem::replace(self, Slot::Closed) else {
                        unreachable!("the slot was reading");
                    };
                    *self = Slot::Handling(Box::pin(handle_next(conn, service)));
                }
                Slot::Handling(handling) => {
                    let (conn, service, next) = handling.as_mut().await;
                    let Some(next) = next else {
                        *self = Slot::Closed;

                        return self;
                    };
                    *self = Slot::Writing {
                        conn,
                        service,
                        next,
                    };
                }
                Slot::Writing { conn, .. } => {
                    // Once stopped, a client that doesn't read can't hold up the server: what can't
                    // be written without waiting for it stays in the connection.
                    let written = if stopped {
                        poll_once(conn.flush()).await
                    } else {
                        Some(conn.flush().await)
                    };
                    if let Some(Err(e)) = written {
                        warn!("Error writing to client {}: {:?}", conn.id(), e);
                        *self = Slot::Closed;

                        return self;
                    }
                    let Slot::Writing {
                        conn,
                        service,
                        next,
                    } = mem::replace(self, Slot::Closed)
                    else {
                        unreachable!("the slot was writing");
                    };
                    match next {
                        NextStep::Receive => *self = Slot::Reading { conn, service },
                        NextStep::Stream(stream) if !stopped => {
                            *self = Slot::Streaming {
                                conn,
                                service,
                                stream,
                            };
                        }
                        // The socket is handed over only once the reply that confirms the upgrade
                        // was written in full, which it was unless the server stopped.
                        NextStep::Upgrade(state) if !stopped => {
                            let id = conn.id();
                            trace!("Client {} upgraded, handing over its socket", id);
                            let taking_over = Box::pin(take_over(state, Upgraded::new(conn)));
                            *self = Slot::Upgraded {
                                id,
                                taking_over,
                                _service: service,
                            };
                        }
                        // The call whose reply is deferred is in progress until the reply comes,
                        // even once the server is stopped.
                        NextStep::Defer(stream, deferred) => {
                            trace!("Client {} now waiting for a deferred reply", conn.id());
                            *self = Slot::Deferring {
                                conn,
                                service,
                                stream,
                                deferred,
                            };
                        }
                        NextStep::Upgrade(_) => debug!(
                            "Stopped before confirming the upgrade of client {}, closing it",
                            conn.id()
                        ),
                        NextStep::Stream(_) | NextStep::Close => (),
                    }

                    return self;
                }
                Slot::Streaming { conn, stream, .. } => {
                    let Some(item) = stream.next().await else {
                        trace!("Stream closed for client {}", conn.id());
                        let Slot::Streaming { conn, service, .. } =
                            mem::replace(self, Slot::Closed)
                        else {
                            unreachable!("the slot was streaming");
                        };
                        *self = Slot::Reading { conn, service };

                        continue;
                    };
                    #[cfg(feature = "std")]
                    let (item, fds) = item;
                    #[cfg(feature = "std")]
                    let enqueued = match item {
                        Ok(reply) => conn.enqueue(&reply, fds),
                        Err(error) => conn.enqueue(&error, fds),
                    };
                    #[cfg(not(feature = "std"))]
                    let enqueued = match item {
                        Ok(reply) => conn.enqueue(&reply),
                        Err(error) => conn.enqueue(&error),
                    };
                    if let Err(e) = enqueued {
                        warn!("Error writing to client {}: {:?}", conn.id(), e);
                        *self = Slot::Closed;

                        return self;
                    }
                    let Slot::Streaming {
                        conn,
                        service,
                        stream,
                    } = mem::replace(self, Slot::Closed)
                    else {
                        unreachable!("the slot was streaming");
                    };
                    *self = Slot::Writing {
                        conn,
                        service,
                        next: NextStep::Stream(stream),
                    };
                }
                Slot::Deferring { stream, .. } => {
                    let came = stream.next().await;
                    // Nothing more is taken from the stream once the reply came, so it's dropped
                    // with the rest of the slot, before the reply is written.
                    let Slot::Deferring {
                        mut conn,
                        service,
                        deferred,
                        ..
                    } = mem::replace(self, Slot::Closed)
                    else {
                        unreachable!("the slot was deferring");
                    };
                    let next = match enqueue_deferred(&mut conn, came, deferred) {
                        Ok(true) => NextStep::Receive,
                        Ok(false) => NextStep::Close,
                        Err(e) => {
                            warn!("Error writing to client {}: {:?}", conn.id(), e);

                            return self;
                        }
                    };
                    *self = Slot::Writing {
                        conn,
                        service,
                        next,
                    };
                }
                Slot::Upgraded {
                    id, taking_over, ..
                } => {
                    taking_over.as_mut().await;
                    trace!("Done serving upgraded client {}", id);
                    *self = Slot::Closed;

                    return self;
                }
                Slot::Closed => return self,
            }
        }
    }

    /// Whether the server, once stopped, still has to finish what the connection is at: a method
    /// call in progress, including one waiting for its deferred reply, or writing its reply.
    fn is_busy(&self) -> bool {
        matches!(
            self,
            Slot::Handling(_) | Slot::Writing { .. } | Slot::Deferring { .. }
        )
    }

    /// Whether the connection was upgraded to another protocol.
    fn is_upgraded(&self) -> bool {
        matches!(self, Slot::Upgraded { .. })
    }

    /// The connection and its service, if the connection waits for the next method call, as it
    /// does between two calls.
    fn into_reading(self) -> Option<(Connection<Sock>, Service)> {
        match self {
            Slot::Reading { conn, service } => Some((conn, service)),
            _ => None,
        }
    }
}

/// The connection that a method call came over, with the service that handled it, and what to do
/// next, unless the connection is to be closed.
type Handled<Sock, Service> = (
    Connection<Sock>,
    Service,
    Option<
        NextStep<
            <Service as service::Service<Sock>>::ReplyStream,
            <Service as service::Service<Sock>>::Upgrade,
        >,
    >,
);

/// Handle the next method call on `conn` with `service`, enqueuing its reply, if any.
async fn handle_next<Sock, Service>(
    mut conn: Connection<Sock>,
    mut service: Service,
) -> Handled<Sock, Service>
where
    Sock: Socket,
    Service: service::Service<Sock>,
{
    let id = conn.id();
    let conn_ptr: *mut Connection<Sock> = &mut conn;
    // SAFETY: The call borrows only the read buffer of `conn`, but its lifetime is that of a borrow
    // of all of `conn`, so it borrows through a pointer, as in `Server`'s loop, for `conn` to stay
    // usable while the call lives. The call points into the heap allocation of the buffer, which a
    // borrow of `conn` doesn't cover, and nothing writes to that allocation while the call lives:
    // `handle_call` reads nothing into the buffer (see its documentation), and `conn` isn't dropped
    // before the call is.
    let handling = match unsafe { &mut *conn_ptr }.receive_call().await {
        #[cfg(feature = "std")]
        Ok((call, fds)) => handle_call(&mut service, call, &mut conn, fds).await,
        #[cfg(not(feature = "std"))]
        Ok(call) => handle_call(&mut service, call, &mut conn).await,
        Err(e) => {
            debug!("Error reading from client {}: {:?}", id, e);

            return (conn, service, None);
        }
    };
    let next = match handling {
        Ok(next) => Some(next),
        Err(e) => {
            warn!("Error writing to client {}: {:?}", id, e);
            None
        }
    };

    (conn, service, next)
}

/// Let the other futures of the task, and the runtime, run before going on.
async fn yield_now() {
    let mut yielded = false;
    poll_fn(|cx| {
        if yielded {
            return Poll::Ready(());
        }
        yielded = true;
        cx.waker().wake_by_ref();

        Poll::Pending
    })
    .await
}

/// The output of `future`, if it completes as soon as it's polled.
async fn poll_once<Fut>(future: Fut) -> Option<Fut::Output>
where
    Fut: Future,
{
    let mut future = pin!(future);

    poll_fn(|cx| match future.as_mut().poll(cx) {
        Poll::Ready(output) => Poll::Ready(Some(output)),
        Poll::Pending => Poll::Ready(None),
    })
    .await
}

#[cfg(test)]
mod tests {
    use alloc::{
        collections::VecDeque, format, rc::Rc, string::String, sync::Arc, task::Wake, vec::Vec,
    };
    use core::{
        cell::{Cell, RefCell},
        pin::pin,
        sync::atomic::{AtomicUsize, Ordering},
        task::{Context, Poll, Waker},
    };

    use serde::Deserialize;

    use super::*;
    use crate::{
        Call, ReadyListener,
        connection::PeerInfo,
        server::{
            listener::Listener as _,
            service::{HandleResult, Infallible, MethodReply, ReplyStreamItem},
            tests::{
                Calls, Copying, DeferredTransfer, Deferring, Echo, Flag, ReplyGate, Sockets,
                Stopping, Transfer, Transferring, stop_waits_for_the_deferred_reply,
                stop_waits_for_the_deferred_transfer,
            },
        },
        test_utils::mock_socket::MockSocket,
        varlink_service,
    };

    #[test]
    fn slow_call_holds_up_no_other_connection() {
        // The `Wait` call on the first connection only completes once the `Open` call on the second
        // one is handled.
        let sockets = [
            b"{\"method\":\"org.example.Wait\"}\0",
            b"{\"method\":\"org.example.Open\"}\0",
        ]
        .map(|read| socket(&[read]));
        let gate = Rc::new(Gate::default());
        let made = Cell::new(0);
        let server = MultiServer::new(Sockets(Some(sockets.into())), |_| {
            made.set(made.get() + 1);

            Gated(gate.clone())
        });

        // The sockets never block, so the server only ever waits for the `Open` call.
        let mut run = pin!(server.run());
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            if let Poll::Ready(result) = run.as_mut().poll(&mut cx) {
                result.unwrap();
                assert_eq!(gate.passed.get(), 1);
                // Each connection had a service of its own.
                assert_eq!(made.get(), 2);

                return;
            }
        }
        panic!("the server didn't serve the second connection while the first one waited");
    }

    #[tokio::test]
    async fn stopped_server_gives_back_its_connections_with_their_services() {
        // The second call comes in the same read as the first, after which the server stops, so
        // it reads the second call but doesn't handle it.
        let reads: [&[u8]; 1] =
            [b"{\"method\":\"org.example.Count\"}\0{\"method\":\"org.example.Count\"}\0"];
        let calls = Rc::new(Calls::stopping_after(1));
        let server = MultiServer::new(
            Sockets(Some([socket(&reads)].into())),
            |_: &mut Connection<MockSocket>| Stopping(calls.clone()),
        );
        let stopped = server.run_until(calls.stop.raised()).await.unwrap();
        assert_eq!(calls.counted.get(), 1);
        let [(conn, service)] = <[_; 1]>::try_from(stopped.connections).unwrap();
        // The call under way got its reply before the server stopped.
        assert_eq!(
            conn.write().write_half().written_data(),
            b"{\"continues\":false}\0"
        );

        // Another server serves the connection on with its service, starting with the call that
        // the first one read, and makes no service for it.
        let make_service = |_: &mut Connection<MockSocket>| -> Stopping {
            panic!("a service was made for a connection that came with one")
        };
        MultiServer::new(Sockets(Some(VecDeque::new())), make_service)
            .with_connections([(conn, service)])
            .run()
            .await
            .unwrap();
        assert_eq!(calls.counted.get(), 2);
    }

    #[tokio::test]
    async fn make_service_is_called_with_each_accepted_connection() {
        // Each connection makes a call, and the second call stops the server.
        let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Count\"}\0"];
        let calls = Rc::new(Calls::stopping_after(2));
        let numbering = Numbering {
            ids: Vec::new(),
            calls: calls.clone(),
        };
        let server: MultiServer<Sockets, Numbering> = MultiServer::from_make_service(
            Sockets(Some([socket(&reads), socket(&reads)].into())),
            numbering,
        );
        let stopped = server.run_until(calls.stop.raised()).await.unwrap();

        // The stopped server gives back what made the services, which made one for each connection.
        // The first connection was closed after its call, and the second one is given back.
        let made = stopped.make_service.ids;
        assert_eq!(made.len(), 2);
        assert_ne!(made[0], made[1]);
        let [(conn, _)] = <[_; 1]>::try_from(stopped.connections).unwrap();
        assert_eq!(conn.id(), made[1]);
    }

    #[test]
    fn stop_waits_for_the_calls_in_progress() {
        // The `Wait` call raises the stop and then waits for the gate. The `Open` call comes in
        // the same read, so the server reads it but doesn't handle it.
        let reads: [&[u8]; 1] =
            [b"{\"method\":\"org.example.Wait\"}\0{\"method\":\"org.example.Open\"}\0"];
        let gate = Rc::new(Gate::default());
        let server = MultiServer::new(Sockets(Some([socket(&reads)].into())), |_| {
            Gated(gate.clone())
        });
        let mut run = pin!(server.run_until(gate.stop.raised()));
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            assert!(run.as_mut().poll(&mut cx).is_pending());
        }
        assert!(gate.stop.raised.get());

        gate.open.raise();
        let stopped = (0..100)
            .find_map(|_| match run.as_mut().poll(&mut cx) {
                Poll::Ready(stopped) => Some(stopped),
                Poll::Pending => None,
            })
            .expect("the server didn't stop once the call in progress completed");
        assert_eq!(gate.passed.get(), 1);
        let [(conn, _)] = <[_; 1]>::try_from(stopped.unwrap().connections).unwrap();
        assert_eq!(
            conn.write().write_half().written_data(),
            b"{\"continues\":false}\0"
        );
    }

    #[tokio::test]
    async fn no_call_is_handled_once_a_call_on_another_connection_stopped_the_server() {
        // Both connections are served from the first round on.
        let calls = Rc::new(Calls::stopping_after(1));
        let connections = [(); 2].map(|()| {
            let conn = Connection::new(socket(&[b"{\"method\":\"org.example.Count\"}\0"]));

            (conn, Stopping(calls.clone()))
        });
        let server = MultiServer::new(
            Sockets(Some(VecDeque::new())),
            |_: &mut Connection<MockSocket>| Stopping(calls.clone()),
        )
        .with_connections(connections);
        let stopped = server.run_until(calls.stop.raised()).await.unwrap();
        assert_eq!(calls.counted.get(), 1);
        // Both connections are given back, the second one with its call read but not handled.
        assert_eq!(stopped.connections.len(), 2);
    }

    #[tokio::test]
    async fn connections_take_turns() {
        // Each connection sends all its calls at once.
        let order = Rc::new(RefCell::new(Vec::new()));
        let connections = recording(&["A", "B"], &[3, 3], &order);
        MultiServer::new(Sockets(Some(VecDeque::new())), |_| Recording(order.clone()))
            .with_connections(connections)
            .run()
            .await
            .unwrap();

        // Each connection had one call handled in each turn, rather than all its calls at once.
        let order = order.borrow();
        assert_eq!(order.len(), 6);
        for turn in order.chunks(2) {
            assert!(
                turn.contains(&"A".into()) && turn.contains(&"B".into()),
                "{order:?}"
            );
        }
    }

    #[tokio::test]
    async fn connections_that_close_cost_the_others_no_turn() {
        // Each connection sends all its calls at once, some fewer than others, so that they close
        // while the others still have calls to handle.
        let counts = [5, 5, 2, 5, 1, 5];
        let names = ["A", "B", "C", "D", "E", "F"];
        let order = Rc::new(RefCell::new(Vec::new()));
        let connections = recording(&names, &counts, &order);
        MultiServer::new(Sockets(Some(VecDeque::new())), |_| Recording(order.clone()))
            .with_connections(connections)
            .run()
            .await
            .unwrap();

        // No connection had a call handled while another one that had calls left was two behind.
        let order = order.borrow();
        assert_eq!(order.len(), counts.iter().sum::<usize>());
        let mut handled = [0; 6];
        for name in order.iter() {
            let idx = names.iter().position(|n| n == name).unwrap();
            handled[idx] += 1;
            for (other, count) in counts.iter().enumerate() {
                if handled[other] < *count {
                    assert!(handled[idx] <= handled[other] + 1, "{order:?}");
                }
            }
        }
    }

    #[tokio::test]
    async fn listener_that_stays_ready_holds_up_no_connection() {
        // The listener has a connection to accept whenever it's asked, each with a call to
        // handle. The first call that the server handles stops it.
        let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Count\"}\0"];
        let sockets: VecDeque<_> = (0..100).map(|_| socket(&reads)).collect();
        let calls = Rc::new(Calls::stopping_after(1));
        let server = MultiServer::new(Sockets(Some(sockets)), |_: &mut Connection<MockSocket>| {
            Stopping(calls.clone())
        });
        let stopped = server.run_until(calls.stop.raised()).await.unwrap();
        assert_eq!(calls.counted.get(), 1);

        // The call was handled long before the listener ran out of connections, and the
        // connections that the server accepted meanwhile are given back.
        let Sockets(Some(left)) = stopped.listener else {
            panic!("the listener ran out of connections");
        };
        assert!(left.len() >= 95, "{} connections left", left.len());
        assert_eq!(stopped.connections.len(), 100 - left.len());
    }

    #[test]
    fn listener_with_a_backlog_lets_the_task_run_its_other_futures() {
        // The listener has a thousand connections to accept, which send nothing. The server yields
        // after each one that it accepts, rather than accept them all in one poll, which would keep
        // the other futures of its task, such as one that would stop it, from running meanwhile.
        let sockets: VecDeque<_> = (0..1000).map(|_| socket(&[])).collect();
        let server = MultiServer::new(Sockets(Some(sockets)), |_| Echo(Rc::new(Cell::new(0))));

        let mut run = pin!(server.run());
        let mut cx = Context::from_waker(Waker::noop());
        let mut polls = 1;
        while run.as_mut().poll(&mut cx).is_pending() {
            polls += 1;
        }
        assert!(
            polls > 1000,
            "the server accepted a thousand connections in {polls} polls"
        );
    }

    #[test]
    fn listener_failure_stops_the_server_once_the_calls_in_progress_complete() {
        // The listener fails once the `Wait` call on its connection waits for the gate.
        let gate = Rc::new(Gate::default());
        let listener = Failing {
            socket: Some(socket(&[b"{\"method\":\"org.example.Wait\"}\0"])),
            gate: gate.clone(),
        };
        let server = MultiServer::new(listener, |_| Gated(gate.clone()));
        let mut run = pin!(server.run());
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            assert!(run.as_mut().poll(&mut cx).is_pending());
        }
        assert!(gate.stop.raised.get());

        gate.open.raise();
        let result = (0..100)
            .find_map(|_| match run.as_mut().poll(&mut cx) {
                Poll::Ready(result) => Some(result),
                Poll::Pending => None,
            })
            .expect("the server didn't return once the call in progress completed");
        assert!(
            matches!(result, Err(crate::Error::SocketRead)),
            "{result:?}"
        );
        assert_eq!(gate.passed.get(), 1);
    }

    #[tokio::test]
    async fn server_stopped_at_once_accepts_nothing() {
        let calls = Rc::new(Calls::stopping_after(0));
        let server = MultiServer::new(
            Sockets(Some([socket(&[])].into())),
            |_: &mut Connection<MockSocket>| Stopping(calls.clone()),
        );
        let stopped = server.run_until(core::future::ready(())).await.unwrap();
        assert!(stopped.connections.is_empty());
        // The listener still has the connection that it didn't hand out.
        let mut listener = stopped.listener;
        assert!(listener.accept().await.unwrap().is_some());
    }

    #[tokio::test]
    async fn streamed_replies_take_turns_with_calls() {
        // The first connection asks for three replies and then makes a call, and the second one
        // makes four calls, all at once.
        let reads = [
            format!("{REPEAT}{}", record("A")),
            [record("B"), record("B"), record("B"), record("B")].concat(),
        ];
        let order = Rc::new(RefCell::new(Vec::new()));
        let connections: Vec<_> = reads
            .iter()
            .map(|read| {
                let conn = Connection::new(socket(&[read.as_bytes()]));

                (conn, Recording(order.clone()))
            })
            .collect();
        MultiServer::new(Sockets(Some(VecDeque::new())), |_| Recording(order.clone()))
            .with_connections(connections)
            .run()
            .await
            .unwrap();

        // The call that asked for the replies records nothing itself, and each of its replies is
        // sent in a turn of its own, along with a call of the second connection. The call after
        // them comes once they're all sent.
        let order = order.borrow();
        assert_eq!(*order, ["B", "A1", "B", "A2", "B", "A3", "B", "A"]);
    }

    #[test]
    fn upgraded_connections_are_served_while_handling_calls() {
        let start: &[&[u8]] = &[b"{\"method\":\"org.example.Start\",\"upgrade\":true}\0"];
        let finish: &[&[u8]] = &[b"{\"method\":\"org.example.Finish\"}\0"];
        let sockets = [start, finish].map(socket);
        let transfer = Rc::new(Transfer::default());
        let server = MultiServer::new(Sockets(Some(sockets.into())), |_| {
            Transferring(transfer.clone())
        });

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

    // As `Server`'s test of the same name, but each call is handled in a future of its own, which
    // holds the call while it waits, from one round to the next, as the other connections are
    // served. The `miri_core` CI job runs this under Miri too.
    #[test]
    fn replies_can_borrow_their_calls() {
        let reads: &[&[u8]] = &[
            b"{\"method\":\"org.example.Echo\",\"parameters\":{\"name\":\"AAAAAAAA\"}}\0",
            b"{\"method\":\"org.example.Echo\",\"parameters\":{\"name\":\"ZZZZZZZZ\"}}\0",
        ];
        let sockets = [reads, reads, reads].map(socket);
        let echoed = Rc::new(Cell::new(0));
        let server = MultiServer::new(Sockets(Some(sockets.into())), |_| Echo(echoed.clone()));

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

    #[test]
    fn call_that_isnt_one_closes_its_connection_alone() {
        // The first connection's first message isn't a call that the service knows, which closes
        // the connection before its second message, while the second connection is served on.
        let echo: &[u8] =
            b"{\"method\":\"org.example.Echo\",\"parameters\":{\"name\":\"AAAAAAAA\"}}\0";
        let unknown: &[u8] = b"{\"method\":\"org.example.Unknown\"}\0";
        let sockets = [&[unknown, echo][..], &[echo, echo][..]].map(socket);
        let echoed = Rc::new(Cell::new(0));
        let server = MultiServer::new(Sockets(Some(sockets.into())), |_| Echo(echoed.clone()));

        let mut run = pin!(server.run());
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            if let Poll::Ready(result) = run.as_mut().poll(&mut cx) {
                result.unwrap();
                assert_eq!(echoed.get(), 2);

                return;
            }
        }
        panic!("the server didn't serve the second connection");
    }

    #[tokio::test]
    async fn streaming_and_upgraded_connections_are_closed_on_stop() {
        let calls: [&[u8]; 2] = [
            b"{\"method\":\"org.example.Stream\",\"more\":true}\0",
            b"{\"method\":\"org.example.Upgrade\",\"upgrade\":true}\0",
        ];
        for call in calls {
            let counter = Rc::new(Calls::stopping_after(1));
            let server = MultiServer::new(
                Sockets(Some([socket(&[call])].into())),
                |_: &mut Connection<MockSocket>| Stopping(counter.clone()),
            );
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
        let calls = Rc::new(Calls::stopping_after(1));
        let server = MultiServer::new(
            Sockets(Some([socket(&reads).writing_in_chunks(4)].into())),
            |_: &mut Connection<MockSocket>| Stopping(calls.clone()),
        );
        let stopped = server.run_until(calls.stop.raised()).await.unwrap();
        let [(mut conn, _)] = <[_; 1]>::try_from(stopped.connections).unwrap();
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
        let calls = Rc::new(Calls::stopping_after(0));
        let server = MultiServer::new(
            Sockets(Some([socket(&reads).stalling_after(4)].into())),
            |_: &mut Connection<MockSocket>| Stopping(calls.clone()),
        );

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
        let calls = Rc::new(Calls::stopping_after(0));
        let connections = [(); 2].map(|()| {
            let mut conn = Connection::new(MockSocket::with_responses(&[]).writing_in_chunks(4));
            let reply = crate::Reply::<()>::new(None).set_continues(Some(false));
            #[cfg(feature = "std")]
            conn.enqueue(&reply, Vec::new()).unwrap();
            #[cfg(not(feature = "std"))]
            conn.enqueue(&reply).unwrap();

            (conn, Stopping(calls.clone()))
        });
        let make_service = |_: &mut Connection<MockSocket>| -> Stopping {
            panic!("the listener accepts no connection")
        };
        let server = MultiServer::new(Sockets(None), make_service).with_connections(connections);
        let stopped = server.run_until(core::future::ready(())).await.unwrap();

        // The server wrote as much of each reply as it could without waiting, and gave the
        // connections back with the rest.
        let mut connections = stopped.connections;
        assert_eq!(connections.len(), 2);
        for (conn, _) in &mut connections {
            assert_eq!(conn.write().write_half().written_data(), b"{\"co");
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
            let mut socket = socket(&reads);
            if chunked {
                socket = socket.writing_in_chunks(4);
            }
            let calls = Rc::new(Calls::stopping_after(1));
            let server = MultiServer::new(
                Sockets(Some([socket].into())),
                |_: &mut Connection<MockSocket>| Stopping(calls.clone()),
            );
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
    fn server_done_with_its_connections_waits_for_the_next() {
        // The only connection makes a call and closes, and the listener has no connection to
        // accept.
        let calls = Rc::new(Calls::stopping_after(0));
        let conn = Connection::new(socket(&[b"{\"method\":\"org.example.Count\"}\0"]));
        let make_service = |_: &mut Connection<MockSocket>| -> Stopping {
            panic!("the listener accepts no connection")
        };
        let server = MultiServer::new(Sockets(None), make_service)
            .with_connections([(conn, Stopping(calls.clone()))]);

        // The server wakes itself for each round that serves the connection, and once it's done
        // with it, waits for the listener without waking itself any more.
        let wakes = Arc::new(Wakes::default());
        let waker = Waker::from(wakes.clone());
        let mut cx = Context::from_waker(&waker);
        let mut run = pin!(server.run());
        for _ in 0..100 {
            assert!(run.as_mut().poll(&mut cx).is_pending());
            if wakes.0.swap(0, Ordering::Relaxed) == 0 {
                assert_eq!(calls.counted.get(), 1);

                return;
            }
        }
        panic!("the server kept waking itself");
    }

    #[test]
    fn upgraded_connections_are_served_while_the_calls_in_progress_finish() {
        // The `Finish` call stops the server as it waits for the transfer over the connection that
        // the `Start` call upgraded, which completes only as the server serves that connection.
        let start: &[&[u8]] = &[b"{\"method\":\"org.example.Start\",\"upgrade\":true}\0"];
        let finish: &[&[u8]] = &[b"{\"method\":\"org.example.Finish\"}\0"];
        let transfer = Rc::new(Transfer::default());
        let connections = [start, finish].map(|reads| {
            (
                Connection::new(socket(reads)),
                Transferring(transfer.clone()),
            )
        });
        let make_service = |_: &mut Connection<MockSocket>| -> Transferring {
            panic!("the listener accepts no connection")
        };
        let server = MultiServer::new(Sockets(None), make_service).with_connections(connections);

        // The sockets never block, so the server only ever waits for the transfer and for the
        // `Finish` call, which waits for the transfer in turn.
        let mut run = pin!(server.run_until(transfer.go.raised()));
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            if let Poll::Ready(stopped) = run.as_mut().poll(&mut cx) {
                assert!(transfer.done.raised.get());
                // The connection of the `Finish` call is given back, and the upgraded one closed.
                assert_eq!(stopped.unwrap().connections.len(), 1);

                return;
            }
        }
        panic!("the server stopped serving the upgraded connection that a call waited for");
    }

    #[test]
    fn stop_waits_for_no_upgraded_connection() {
        // The `Upgrade` call upgrades its connection, which is then kept for good, and the `Wait`
        // call raises the stop as it waits for the gate.
        let upgrade: &[&[u8]] = &[b"{\"method\":\"org.example.Upgrade\",\"upgrade\":true}\0"];
        let wait: &[&[u8]] = &[b"{\"method\":\"org.example.Wait\"}\0"];
        let gate = Rc::new(Gate::default());
        let connections =
            [upgrade, wait].map(|reads| (Connection::new(socket(reads)), Gated(gate.clone())));
        let make_service = |_: &mut Connection<MockSocket>| -> Gated {
            panic!("the listener accepts no connection")
        };
        let server = MultiServer::new(Sockets(None), make_service).with_connections(connections);
        let mut run = pin!(server.run_until(gate.stop.raised()));
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            assert!(run.as_mut().poll(&mut cx).is_pending());
        }
        assert!(gate.stop.raised.get());

        // The server stops once the call in progress completes, without waiting for the upgraded
        // connection.
        gate.open.raise();
        let stopped = (0..100)
            .find_map(|_| match run.as_mut().poll(&mut cx) {
                Poll::Ready(stopped) => Some(stopped),
                Poll::Pending => None,
            })
            .expect("the server waited for the upgraded connection");
        assert_eq!(gate.passed.get(), 1);
        // The connection of the `Wait` call is given back, and the upgraded one closed.
        assert_eq!(stopped.unwrap().connections.len(), 1);
    }

    #[test]
    fn deferred_reply_comes_while_another_call_waits_for_it() {
        // The call on the second connection opens the gate that the deferred reply to the call on
        // the first one waits for, and then waits for that reply to come.
        let sockets = [
            &b"{\"method\":\"org.example.Defer\"}\0"[..],
            b"{\"method\":\"org.example.OpenAndWait\"}\0",
        ]
        .map(|read| socket(&[read]));
        let gate = Rc::new(ReplyGate::default());
        let server = MultiServer::new(Sockets(Some(sockets.into())), |_| Deferring(gate.clone()));

        // The server stops once the reply comes, and gives both connections back with their
        // replies written, as it kept the one that came meanwhile.
        let mut run = pin!(server.run_until(gate.replying.raised()));
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            if let Poll::Ready(stopped) = run.as_mut().poll(&mut cx) {
                let connections = stopped.unwrap().connections;
                assert_eq!(connections.len(), 2);
                for (conn, _) in &connections {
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
            let gate = Rc::new(ReplyGate::default());
            gate.open.raise();
            let server = MultiServer::new(Sockets(Some([socket(&[call])].into())), |_| {
                Deferring(gate.clone())
            });
            let stopped = server.run_until(gate.replying.raised()).await.unwrap();
            assert_eq!(gate.replied.get(), 1);
            let [(conn, _)] = <[_; 1]>::try_from(stopped.connections).unwrap();
            assert_eq!(
                conn.write().write_half().written_data(),
                written,
                "{:?}",
                core::str::from_utf8(call)
            );
        }
    }

    #[tokio::test]
    async fn connection_without_deferred_reply_is_closed_unless_its_call_is_one_way() {
        for (call, oneway) in [
            (&b"{\"method\":\"org.example.Never\"}\0"[..], false),
            (
                b"{\"method\":\"org.example.Never\",\"oneway\":true}\0",
                true,
            ),
        ] {
            let read = [call, b"{\"method\":\"org.example.Open\"}\0"].concat();
            let gate = Rc::new(ReplyGate::default());
            MultiServer::new(Sockets(Some([socket(&[&read])].into())), |_| {
                Deferring(gate.clone())
            })
            .run()
            .await
            .unwrap();
            // The client of a one-way call waits for no reply, so the call after it is handled,
            // while the connection of any other call is closed.
            assert_eq!(gate.open.raised.get(), oneway);
        }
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
            let socket = Copying::new(socket(&[&read]), log.clone());
            let gate = Rc::new(ReplyGate::default());
            gate.open.raise();
            MultiServer::new(ReadyListener::new(socket), |_| Deferring(gate.clone()))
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
            let read: &[u8] = b"{\"method\":\"org.example.Defer\",\"upgrade\":true}\0";
            let log = Rc::new(RefCell::new(Vec::new()));
            let socket = Copying::new(socket(&[read]).writing_in_chunks(4), log.clone());
            let gate = Rc::new(ReplyGate::default());
            let stop = Flag::default();
            let server = MultiServer::new(ReadyListener::new(socket), |_| Deferring(gate.clone()));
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
    fn stop_waits_for_deferred_replies() {
        // The call defers its reply at once, or only once the server has stopped, while it's
        // handled.
        for (call, later) in [
            (&b"{\"method\":\"org.example.Defer\"}\0"[..], false),
            (b"{\"method\":\"org.example.DeferLater\"}\0", true),
        ] {
            let socket =
                socket(&[call, b"{\"method\":\"org.example.Open\"}\0"]).writing_in_chunks(4);
            let gate = Rc::new(ReplyGate::default());
            let stop = Flag::default();
            let server =
                MultiServer::new(Sockets(Some([socket].into())), |_| Deferring(gate.clone()));
            let run = async {
                let stopped = server.run_until(stop.raised()).await.unwrap();
                let [(conn, _)] = <[_; 1]>::try_from(stopped.connections).unwrap();

                conn
            };
            stop_waits_for_the_deferred_reply(run, &gate, &stop, later);
        }
    }

    #[test]
    fn stop_waits_for_every_deferred_reply() {
        // The replies all come at once, after the stop. The first one confirms the upgrade that its
        // call asked for, which closes its connection, and the server goes on waiting for the
        // others, and goes on after it's done with the connection of one of them.
        let sockets = [
            &b"{\"method\":\"org.example.Defer\",\"upgrade\":true}\0"[..],
            b"{\"method\":\"org.example.Defer\"}\0",
            b"{\"method\":\"org.example.Defer\"}\0",
        ]
        .map(|read| socket(&[read]));
        let gate = Rc::new(ReplyGate::default());
        let stop = Flag::default();
        let server = MultiServer::new(Sockets(Some(sockets.into())), |_| Deferring(gate.clone()));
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
        for (conn, _) in &connections {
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
        let transfer = Rc::new(Transfer::default());
        let release = Rc::new(Flag::default());
        let connections = [start, finish].map(|reads| {
            (
                Connection::new(socket(reads)),
                DeferredTransfer(transfer.clone(), release.clone()),
            )
        });
        let make_service = |_: &mut Connection<MockSocket>| -> DeferredTransfer {
            panic!("the listener accepts no connection")
        };
        let server = MultiServer::new(Sockets(None), make_service).with_connections(connections);
        let stop = Flag::default();
        stop_waits_for_the_deferred_transfer(
            server.run_until(stop.raised()),
            &transfer,
            &release,
            &stop,
            |stopped| stopped.unwrap().connections.len(),
        );
    }

    // A call for three replies, each of which records `A` and its number.
    const REPEAT: &str = "{\"method\":\"org.example.Repeat\",\"parameters\":{\"name\":\"A\",\
                          \"count\":3},\"more\":true}\0";

    // Connections with as many `Record` calls as `counts` says, with the names of `names`, each
    // with a service that records them in `order`.
    fn recording(
        names: &[&str],
        counts: &[usize],
        order: &Rc<RefCell<Vec<String>>>,
    ) -> Vec<(Connection<MockSocket>, Recording)> {
        names
            .iter()
            .zip(counts)
            .map(|(name, count)| {
                let conn = Connection::new(socket(&[record(name).repeat(*count).as_bytes()]));

                (conn, Recording(order.clone()))
            })
            .collect()
    }

    // A `Record` call with `name`.
    fn record(name: &str) -> String {
        format!("{{\"method\":\"org.example.Record\",\"parameters\":{{\"name\":\"{name}\"}}}}\0")
    }

    fn socket(reads: &[&[u8]]) -> MockSocket {
        MockSocket::with_reads(
            reads,
            #[cfg(feature = "std")]
            Vec::new(),
        )
    }

    // Counts how many times it's woken.
    #[derive(Debug, Default)]
    struct Wakes(AtomicUsize);

    impl Wake for Wakes {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    // Hands out its socket, and then fails once the gate's stop is raised.
    #[derive(Debug)]
    struct Failing {
        socket: Option<MockSocket>,
        gate: Rc<Gate>,
    }

    impl listener::Listener for Failing {
        type Socket = MockSocket;

        async fn accept(&mut self) -> crate::Result<Option<Connection<MockSocket>>> {
            if let Some(socket) = self.socket.take() {
                return Ok(Some(Connection::new(socket)));
            }
            self.gate.stop.raised().await;

            Err(crate::Error::SocketRead)
        }
    }

    // Makes a `Stopping` service for each connection, and keeps the ID of each connection.
    #[derive(Debug)]
    struct Numbering {
        ids: Vec<usize>,
        calls: Rc<Calls>,
    }

    impl MakeService<MockSocket> for Numbering {
        type Service = Stopping;

        fn make_service(&mut self, conn: &mut Connection<MockSocket>) -> Stopping {
            self.ids.push(conn.id());

            Stopping(self.calls.clone())
        }
    }

    // Records the names that `Record` calls give it, in the order of the calls, and the name that a
    // `Repeat` call gives it with the number of each reply that it streams, as the reply is sent.
    #[derive(Debug)]
    struct Recording(Rc<RefCell<Vec<String>>>);

    #[derive(Debug, Deserialize)]
    #[serde(tag = "method", content = "parameters")]
    enum RecordMethod {
        #[serde(rename = "org.example.Record")]
        Record { name: String },
        #[serde(rename = "org.example.Repeat")]
        Repeat { name: String, count: usize },
    }

    impl service::Service<MockSocket> for Recording {
        type MethodCall<'de> = RecordMethod;
        type ReplyParams<'ser>
            = ()
        where
            Self: 'ser;
        type ReplyStreamParams = ();
        type ReplyStreamError = Infallible;
        type ReplyStream = Repeats;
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
        ) -> HandleResult<(), Self::ReplyStream, varlink_service::Error<'ser>> {
            let reply = match method.method() {
                RecordMethod::Record { name } => {
                    self.0.borrow_mut().push(name.clone());

                    MethodReply::Single(None)
                }
                RecordMethod::Repeat { name, count } => MethodReply::Multi(Repeats {
                    name: name.clone(),
                    sent: 0,
                    count: *count,
                    order: self.0.clone(),
                }),
            };

            #[cfg(feature = "std")]
            return (reply, Vec::new());
            #[cfg(not(feature = "std"))]
            return reply;
        }
    }

    // The replies to a `Repeat` call, each of which records the name of the call with its number.
    #[derive(Debug)]
    struct Repeats {
        name: String,
        sent: usize,
        count: usize,
        order: Rc<RefCell<Vec<String>>>,
    }

    impl futures_util::Stream for Repeats {
        type Item = ReplyStreamItem<(), Infallible>;

        fn poll_next(
            mut self: core::pin::Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Self::Item>> {
            if self.sent == self.count {
                return Poll::Ready(None);
            }
            self.sent += 1;
            let entry = format!("{}{}", self.name, self.sent);
            self.order.borrow_mut().push(entry);
            let reply = Ok(crate::Reply::new(None).set_continues(Some(self.sent < self.count)));

            #[cfg(feature = "std")]
            return Poll::Ready(Some((reply, Vec::new())));
            #[cfg(not(feature = "std"))]
            return Poll::Ready(Some(reply));
        }
    }

    // A gate that `Wait` calls wait for, which `Open` calls open.
    #[derive(Debug, Default)]
    struct Gate {
        open: Flag,
        // Raised by `Wait` calls as they start to wait.
        stop: Flag,
        // The `Wait` calls that passed the gate.
        passed: Cell<usize>,
    }

    #[derive(Debug)]
    struct Gated(Rc<Gate>);

    #[derive(Debug, Deserialize)]
    #[serde(tag = "method")]
    enum GateMethod {
        #[serde(rename = "org.example.Wait")]
        Wait,
        #[serde(rename = "org.example.Open")]
        Open,
        #[serde(rename = "org.example.Upgrade")]
        Upgrade,
    }

    impl service::Service<MockSocket> for Gated {
        type MethodCall<'de> = GateMethod;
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
        type Upgrade = Kept;

        async fn handle<'ser>(
            &'ser mut self,
            method: &'ser Call<Self::MethodCall<'_>>,
            _peer_info: PeerInfo<'_, MockSocket>,
            #[cfg(feature = "std")] _fds: Vec<std::os::fd::OwnedFd>,
        ) -> HandleResult<(), Self::ReplyStream, varlink_service::Error<'ser>, Kept> {
            let gate = &self.0;
            let reply = match method.method() {
                GateMethod::Wait => {
                    gate.stop.raise();
                    gate.open.raised().await;
                    gate.passed.set(gate.passed.get() + 1);

                    MethodReply::Single(None)
                }
                GateMethod::Open => {
                    gate.open.raise();

                    MethodReply::Single(None)
                }
                GateMethod::Upgrade => MethodReply::Upgrade(None, Kept),
            };

            #[cfg(feature = "std")]
            return (reply, Vec::new());
            #[cfg(not(feature = "std"))]
            return reply;
        }
    }

    // Takes over an upgraded connection and keeps it, for good.
    #[derive(Debug)]
    struct Kept;

    impl service::TakeOver<MockSocket> for Kept {
        async fn take_over(self, socket: Upgraded<MockSocket>) {
            let _socket = socket;
            core::future::pending().await
        }
    }
}
