//! A server that serves each connection with a service of its own.

use alloc::{boxed::Box, vec::Vec};
use core::{
    fmt,
    future::{Future, poll_fn},
    mem,
    pin::{Pin, pin},
    task::Poll,
};

use super::{
    NextStep, Replies, SetUp, enqueue_item, listener,
    service::{self, TakeOver, Upgraded},
    yield_now,
};
use crate::{
    Connection,
    connection::{Held, Limits, Socket},
};

/// A server that serves each connection with a service of its own.
///
/// [`Server`] serves all its connections with one service, which handles one method call at a time
/// so that its methods can take `&mut self` without any locks. A method that takes a while to reply
/// therefore holds up the method calls of all the other clients as well. This server makes a
/// service for each connection that it serves instead, through a [`MakeService`], such as a
/// closure that it calls with the connection, and serves the connections concurrently: while the
/// method handling a call on one connection waits, such as for a timer or for I/O, the calls on the
/// other connections are handled and replied to. The calls on each connection are still handled one
/// after the other, as Varlink requires, and its methods still take `&mut self` without any locks,
/// as nothing else reaches the service of a connection. Each service is dropped along with its
/// connection, once the server finds the connection closed.
///
/// The connections take turns: in each round, each connection has at most one method call handled,
/// or one reply of a stream sent, and at most one connection is accepted, so that neither a client
/// that keeps sending calls nor clients that keep connecting can hold up the others.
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
/// With the `handover` feature, what makes the services hands the state that they share over to
/// the next instance of the program, along with the connections, where it's a type of your own
/// that implements `service::Resume` (see `MultiServer::take_over`).
///
/// [`Server`]: super::Server
/// [`Rc`]: alloc::rc::Rc
/// [`Cell`]: core::cell::Cell
/// [`RefCell`]: core::cell::RefCell
pub struct MultiServer<Listener, Make>
where
    Listener: listener::Listener,
    Make: MakeService<Listener::Socket>,
{
    listener: Listener,
    pub(super) make_service: Make,
    /// The connections to serve along with those that the listener accepts, with their services.
    pub(super) connections: Vec<(Connection<Listener::Socket>, Make::Service)>,
}

impl<Listener, Make> MultiServer<Listener, Make>
where
    Listener: listener::Listener,
    Make: MakeService<Listener::Socket>,
{
    /// Create a new server that serves the connections from `listener`, each with the service that
    /// the closure `make_service` makes for it.
    ///
    /// The server calls `make_service` with each connection as it accepts it, but not with those
    /// that it closes because it has no room for them (see [`MultiServer::run`]). A service that
    /// needs to know more of the peer at the other end, such as its credentials, can find it out in
    /// its methods, which are given a [`PeerInfo`], and keep it. [`MultiServer::from_make_service`]
    /// takes anything else that makes the services.
    ///
    /// A closure that's bound to a variable before it's passed needs the type of its argument, as
    /// in `|_conn: &mut _| ...`, for the compiler to infer that it takes a reference of any
    /// lifetime. Without it, the compiler finds no `run` or `run_until` method on the server.
    ///
    /// As it runs, the server has its listener and the connections that it serves take file
    /// descriptors only if the services receive them (see `Service::RECEIVES_FDS`, `std` only),
    /// and sets each connection up so before it makes the service of the connection.
    ///
    /// [`PeerInfo`]: crate::connection::PeerInfo
    pub fn new(listener: Listener, make_service: Make) -> Self
    where
        Make: FnMut(&mut Connection<Listener::Socket>) -> Make::Service,
    {
        Self::from_make_service(listener, make_service)
    }

    /// Create a new server that serves the connections from `listener`, each with the service that
    /// `make_service` makes for it.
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
    /// The server limits the file descriptors and the memory that its clients take up (see
    /// [`Server::run`]). It makes no service for a connection that it has no room for. The
    /// connection of a client that leaves during a method call counts until the method returns.
    ///
    /// If the listener fails with an error that ends the servers (see [`Listener::accept`]), the
    /// server stops serving its connections as it does once the future given to
    /// [`MultiServer::run_until`] completes. It then drops the connections and returns the error.
    ///
    /// # Caveats
    ///
    /// As for [`Server::run`], the returned future can't be treated as `Send`.
    ///
    /// [`Listener::accept`]: listener::Listener::accept
    /// [`Server::run`]: super::Server::run
    pub async fn run(self) -> crate::Result<()> {
        self.run_until(core::future::pending()).await?;

        Ok(())
    }

    /// Run the server until `stop` completes, and then stop it gracefully.
    ///
    /// The server serves its connections as [`MultiServer::run`] does until `stop` completes. It
    /// then stops accepting connections, and stops serving each connection as [`Server::run_until`]
    /// does, which handles the method call in progress on it first. Once it has stopped serving all
    /// of them, the server returns its listener, `make_service` and the connections that it served,
    /// each with its service (see [`MultiStopped`]). Serving them again continues from where the
    /// server stopped (see [`MultiServer::with_connections`]), and dropping them shuts it down. As
    /// with [`Server::run_until`], the connections whose replies still stream, and those that were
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
    pub async fn run_until<Stop>(self, stop: Stop) -> crate::Result<MultiStopped<Listener, Make>>
    where
        Stop: Future<Output = ()>,
    {
        self.serve(Limits::new(), stop).await
    }

    /// Run the server until `stop` completes (see [`MultiServer::run_until`]). `limits` apply to
    /// all of its connections.
    async fn serve<Stop>(
        self,
        mut limits: Limits,
        stop: Stop,
    ) -> crate::Result<MultiStopped<Listener, Make>>
    where
        Stop: Future<Output = ()>,
    {
        let Self {
            mut listener,
            mut make_service,
            connections,
        } = self;
        let mut stop = pin!(stop);
        Make::Service::set_up_listener(&listener);
        // Each connection that comes with the server first writes what it still has to write, such
        // as the rest of a reply that a server that stopped interrupted.
        let mut slots: Vec<Slot<Listener::Socket, Make::Service, _, _>> = connections
            .into_iter()
            .map(|(mut conn, service)| {
                Make::Service::take_in(&mut conn);
                // The server serves these even if they go over the limits.
                conn.set_usage(limits.new_usage(conn.peer_user()));

                Slot::Writing {
                    conn,
                    service,
                    next: NextStep::Receive,
                }
            })
            .collect();
        let mut stopped = false;
        let mut listener_closed = false;
        // The connection that the next round starts with. Some runtimes let a task do only so much
        // I/O before it yields, so a round may not get to all the connections.
        let mut next_turn = 0;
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
                let mut accept = pin!(
                    (!stopped && !listener_closed)
                        .then(|| listener::next_connection(&mut listener))
                );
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
                    let start = next_turn % turns.len().max(1);
                    // Even if no turn completes, the first connections may use up the I/O that the
                    // runtime allows for in this round, so the next round starts one connection
                    // further.
                    next_turn = start + 1;
                    for i in (start..turns.len()).chain(0..start) {
                        let (_, turn) = &mut turns[i];
                        let Some(serving) = turn else {
                            continue;
                        };
                        // A method call on the connection polled before this one may have
                        // completed `stop`, after which no call is to be handled.
                        if i != start && !stopped && stop.as_mut().poll(cx).is_ready() {
                            return Poll::Ready(true);
                        }
                        let Poll::Ready(slot) = serving.as_mut().poll(cx) else {
                            continue;
                        };
                        turned = true;
                        next_turn = i + 1;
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

            // The clients that left make room for the one that the round accepted.
            slots.retain(|slot| !matches!(slot, Slot::Closed));
            // What the round accepted is taken care of whether `stop` cut it short or not.
            match accepted {
                Some(Ok(Some(mut conn))) => {
                    let mut usage = limits.new_usage(conn.peer_user());
                    if usage.add_connection() {
                        conn.set_usage(usage);
                        Make::Service::take_in(&mut conn);
                        let service = make_service.make_service(&mut conn);
                        slots.push(Slot::Reading { conn, service });
                    } else {
                        debug!(
                            "There's no room for client {}. Closing its connection",
                            conn.id()
                        );
                    }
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

/// What makes the services of the connections that a [`MultiServer`] accepts, or takes over.
///
/// The server calls [`MakeService::make_service`] with each connection that it accepts and has room
/// for (see [`MultiServer::run`]), and serves the connection with the service that it returns until
/// the connection is closed or the server stops. A server that takes over the connections of the
/// previous instance of the program (see `MultiServer::take_over`) has it resume first, from the
/// state that it saved in the previous instance (see `service::Resume`), and then calls it with
/// each of those connections too, before the service resumes from the state that the previous
/// instance saved for it. What it counts or registers of the connections, in the state that it
/// shares with the services, it counts or registers anew for those.
///
/// It's implemented for the closures and functions that take the connection and return its service,
/// which [`MultiServer::new`] takes. A type of your own that implements it, which
/// [`MultiServer::from_make_service`] takes, can hold what the services are made from, and gives
/// the server a type that can be named. A closure that has nothing to hand over goes through
/// [`Unsaved`].
pub trait MakeService<Sock>
where
    Sock: Socket,
{
    /// The service of a connection.
    type Service: service::Service<Sock>;

    /// Make the service of `conn`, a connection that the server just accepted, or took over.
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

/// What makes the services of a [`MultiServer`], such as a closure, with no state of its own to
/// hand over to the next instance of the program.
///
/// With the `handover` feature, on Linux, a `MultiServer` hands its connections over along with
/// the state of what makes their services, which holds what they share (see
/// `MultiServer::take_over`), and which a closure can't give. That of what's wrapped in this is
/// `()`: the next instance makes the services with whatever it holds anew, such as what a closure
/// captures, while each still goes on from the state of the service that served its connection.
/// [`MultiServer::from_make_service`] takes it, with a closure that has the type of its argument,
/// as in `Unsaved(|_conn: &mut _| ...)`.
///
/// `()` is `null` in JSON, which is all that it reads. Where what makes the services changes
/// between versions of the program, from `Unsaved` to a type of your own or the other way around,
/// the next instance closes all the connections handed over if what makes its services can't read
/// the state that the previous one handed over. A type of your own that replaces `Unsaved` reads
/// that `null` with an `Option` as its `State`, as `None`.
pub struct Unsaved<Make>(pub Make);

impl<Sock, Make> MakeService<Sock> for Unsaved<Make>
where
    Sock: Socket,
    Make: MakeService<Sock>,
{
    type Service = Make::Service;

    fn make_service(&mut self, conn: &mut Connection<Sock>) -> Self::Service {
        self.0.make_service(conn)
    }
}

impl<Make> fmt::Debug for Unsaved<Make> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Unsaved").finish_non_exhaustive()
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
        stream: Replies<Service::ReplyStream>,
    },
    /// Upgraded to another protocol, and served by the future that took the connection over. The
    /// service is dropped once the future completes, as it is with the connection otherwise. The
    /// same goes for what the server has to keep until the connection ends.
    Upgraded {
        id: usize,
        taking_over: Pin<Box<TakingOver>>,
        _service: Service,
        _held: Held,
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
    /// Serve the connection until a method call on it is handled and its reply written, one reply
    /// of a stream is sent, or it's closed, and then give the slot back for the next turn.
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
                    if let Err(e) = conn.read_mut().wait_for_call().await {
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
                    let writing = conn.flush_to_client();
                    // Once stopped, a client that doesn't read can't hold up the server: what can't
                    // be written without waiting for it stays in the connection.
                    let written = if stopped {
                        poll_once(writing).await
                    } else {
                        Some(writing.await)
                    };
                    if let Some(Err(e)) = written {
                        debug!("Error writing to client {}: {:?}", conn.id(), e);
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
                            let (socket, held) = Upgraded::new(conn);
                            *self = Slot::Upgraded {
                                id,
                                taking_over: Box::pin(take_over(state, socket)),
                                _service: service,
                                _held: held,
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
                    let Some(item) = stream.next_for(conn).await else {
                        trace!("Stream closed for client {}", conn.id());
                        let Slot::Streaming { conn, service, .. } =
                            mem::replace(self, Slot::Closed)
                        else {
                            unreachable!("the slot was streaming");
                        };
                        *self = Slot::Reading { conn, service };

                        continue;
                    };
                    let Ok(item) = item else {
                        *self = Slot::Closed;

                        return self;
                    };
                    if enqueue_item(conn, item).is_err() {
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
    /// call in progress, or writing its reply.
    fn is_busy(&self) -> bool {
        matches!(self, Slot::Handling(_) | Slot::Writing { .. })
    }

    /// Whether the connection was upgraded to another protocol.
    fn is_upgraded(&self) -> bool {
        matches!(self, Slot::Upgraded { .. })
    }

    /// The connection and its service, if the connection waits for the next method call, as it
    /// does between two calls. The limits of the server don't apply to it any more.
    fn into_reading(self) -> Option<(Connection<Sock>, Service)> {
        match self {
            Slot::Reading { mut conn, service } => {
                conn.take_usage();

                Some((conn, service))
            }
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
    let next = super::handle_next(&mut conn, &mut service).await;

    (conn, service, next)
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
    use alloc::{collections::VecDeque, format, rc::Rc, string::String, sync::Arc, vec::Vec};
    use core::{
        cell::{Cell, RefCell},
        pin::pin,
        sync::atomic::Ordering,
        task::{Context, Poll, Waker},
    };

    #[cfg(all(feature = "std", any(target_os = "linux", target_os = "android")))]
    use futures_util::FutureExt;
    use serde::Deserialize;

    use super::*;
    #[cfg(all(feature = "std", any(target_os = "linux", target_os = "android")))]
    use crate::test_utils::polling::poll_while_woken;
    use crate::{
        Call,
        connection::PeerInfo,
        server::{
            listener::Listener as _,
            service::{HandleResult, Infallible, MethodReply, ReplyStreamItem},
            tests::{Calls, Echo, Flag, Sockets, Stopping, Transfer, Transferring, Wakes},
        },
        test_utils::mock_socket::MockSocket,
        varlink_service,
    };
    #[cfg(feature = "std")]
    use crate::{
        connection::SMALL_BUFFER_SIZE,
        server::tests::{
            FailingAtFirst, Users, getting_a_large_reply, getting_fds, making_large_calls,
            never_reading, sending_fds,
        },
        test_utils::fds::file,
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
        let [(mut conn, service)] = <[_; 1]>::try_from(stopped.connections).unwrap();
        // The call under way got its reply before the server stopped.
        assert_eq!(conn.write().write_half().written_data(), b"{}\0");
        // The limits of the server don't apply to the connection any more.
        assert!(conn.take_usage().is_none());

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
        // Each connection makes a call and stays open, and the second call stops the server.
        let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Count\"}\0"];
        let sockets = [(); 2].map(|()| socket(&reads).staying_open());
        let calls = Rc::new(Calls::stopping_after(2));
        let numbering = Numbering {
            ids: Vec::new(),
            calls: calls.clone(),
        };
        let server: MultiServer<Sockets, Numbering> =
            MultiServer::from_make_service(Sockets(Some(sockets.into())), numbering);
        let stopped = server.run_until(calls.stop.raised()).await.unwrap();

        // The stopped server gives back both connections, and what made the services, which made
        // one for each of them.
        let ids: Vec<_> = stopped
            .connections
            .iter()
            .map(|(conn, _)| conn.id())
            .collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        assert_eq!(stopped.make_service.ids, ids);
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
        assert_eq!(conn.write().write_half().written_data(), b"{}\0");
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

    #[cfg(feature = "std")]
    #[test]
    fn clients_that_leave_before_they_are_accepted_end_no_server() {
        let calls = Rc::new(Calls::stopping_after(1));
        let listener = FailingAtFirst::to_accept_a_thousand_clients();
        let server = MultiServer::new(listener, |_| Stopping(calls.clone()));

        let mut run = pin!(server.run());
        let mut cx = Context::from_waker(Waker::noop());
        let mut polls = 1;
        while run.as_mut().poll(&mut cx).is_pending() {
            polls += 1;
        }
        // The client that comes after them is served.
        assert_eq!(calls.counted.get(), 1);
        // The server yields after each of them, so that the other futures of its task can run.
        assert!(polls > 1000, "a thousand clients in {polls} polls");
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

    #[cfg(feature = "std")]
    #[test]
    fn clients_of_one_user_leave_room_for_those_of_others() {
        let calls = Rc::new(Calls::stopping_after(1));
        let server = MultiServer::new(
            Users::new(&[1, 1, 1, 1, 1, 1, 2, 2, 3]),
            |_: &mut Connection<MockSocket>| Stopping(calls.clone()),
        );
        // This has room for six connections.
        let limits = Limits::with_max_fds(16);
        let mut run = pin!(server.serve(limits, calls.stop.raised()));
        let mut cx = Context::from_waker(Waker::noop());
        let stopped = (0..1000)
            .find_map(|_| match run.as_mut().poll(&mut cx) {
                Poll::Ready(stopped) => Some(stopped.unwrap()),
                Poll::Pending => None,
            })
            .expect("the server refused the only client of the last user");
        let users: Vec<_> = stopped
            .connections
            .iter()
            .filter_map(|(conn, _)| conn.peer_user())
            .collect();
        assert_eq!(users, [1, 1, 1, 1, 2, 3]);
    }

    #[cfg(feature = "std")]
    #[tokio::test]
    async fn sockets_sent_before_an_upgrade_stay_open_on_their_way_on_macos() {
        let calls = Rc::new(Calls::stopping_after(0));
        let server = MultiServer::new(Sockets::of_an_upgrade_with_a_socket(), |_| {
            Stopping(calls.clone())
        });

        server.run_until(calls.took_over_a_socket()).await.unwrap();
        assert_eq!(Arc::strong_count(&calls.socket), 1);
    }

    #[cfg(feature = "std")]
    #[tokio::test]
    async fn fds_of_a_call_make_room_for_those_of_the_next_client() {
        let calls = Rc::new(Calls::stopping_after(0));
        // All of the calls are there at once.
        let connections = (0..3).map(|_| (sending_fds(), Stopping(calls.clone())));
        let server = MultiServer::new(
            Sockets(Some(VecDeque::new())),
            |_: &mut Connection<MockSocket>| Stopping(calls.clone()),
        )
        .with_connections(connections);
        // Besides the connections, this has room for the file descriptors of a single call.
        let limits = Limits::with_max_fds(16);
        server.serve(limits, core::future::pending()).await.unwrap();
        assert_eq!(calls.counted.get(), 3);
    }

    #[cfg(feature = "std")]
    #[test]
    fn large_calls_make_room_for_those_of_the_next_client() {
        let calls = Rc::new(Calls::stopping_after(3));
        let connections = making_large_calls().map(|conn| (conn, Stopping(calls.clone())));
        let server = MultiServer::new(Sockets(None), |_: &mut Connection<MockSocket>| {
            Stopping(calls.clone())
        })
        .with_connections(connections);
        // This has room for a single call.
        let limits = Limits::with_max_memory(8 * SMALL_BUFFER_SIZE);
        let mut run = pin!(server.serve(limits, calls.stop.raised()));
        let mut cx = Context::from_waker(Waker::noop());
        let stopped = (0..100).any(|_| run.as_mut().poll(&mut cx).is_ready());
        assert!(stopped, "the server handled {} calls", calls.handled.get());
    }

    #[cfg(feature = "std")]
    #[tokio::test]
    async fn replies_without_room_are_not_sent_even_in_part() {
        for method in ["Large", "StreamLarge"] {
            let calls = Rc::new(Calls::stopping_after(0));
            let (conn, num_written) = getting_a_large_reply(method);
            let server = MultiServer::new(
                Sockets(Some(VecDeque::new())),
                |_: &mut Connection<MockSocket>| Stopping(calls.clone()),
            )
            .with_connections([(conn, Stopping(calls.clone()))]);
            // This has no room for the reply.
            let limits = Limits::with_max_memory(SMALL_BUFFER_SIZE);
            server.serve(limits, core::future::pending()).await.unwrap();
            assert_eq!(num_written.load(Ordering::Relaxed), 0, "{method}");
        }
    }

    #[cfg(feature = "std")]
    #[tokio::test]
    async fn fds_that_clients_dont_read_take_the_room_of_connections() {
        let calls = Rc::new(Calls::stopping_after(3));
        let connections = (0..3).map(|_| (never_reading(), Stopping(calls.clone())));
        // The server accepts one of these before it handles the calls. It accepts the other one
        // once the replies wait.
        let further = (0..2).map(|_| MockSocket::with_responses(&[]).staying_open());
        let server = MultiServer::new(
            Sockets(Some(further.collect())),
            |_: &mut Connection<MockSocket>| Stopping(calls.clone()),
        )
        .with_connections(connections);
        // Besides three connections, this has room for the file descriptors of two replies.
        let limits = Limits::with_max_fds(16);
        let stopped = server.serve(limits, calls.stop.raised()).await.unwrap();
        assert_eq!(calls.handled.get(), 3);
        assert_eq!(stopped.connections.len(), 3);
    }

    #[cfg(feature = "std")]
    #[test]
    fn fds_of_replies_count_even_if_the_server_stopped() {
        // The calls wait for the gate, which opens once the server is stopped. Each of them gets
        // three files. The clients make no room for the replies.
        let gate = Rc::new(Gate::default());
        let connections = (0..3).map(|_| {
            let call = b"{\"method\":\"org.example.WaitForFiles\"}\0";
            let conn = Connection::new(socket(&[call]).stalling_after(0));

            (conn, Gated(gate.clone()))
        });
        let server = MultiServer::new(Sockets(None), |_: &mut Connection<MockSocket>| {
            Gated(gate.clone())
        })
        .with_connections(connections);
        // Besides three connections, this has room for the file descriptors of two replies.
        let limits = Limits::with_max_fds(16);
        let stop = Flag::default();
        let mut serving = pin!(server.serve(limits, stop.raised()));
        let mut cx = Context::from_waker(Waker::noop());
        for num_polls in 0..100 {
            if num_polls == 50 {
                stop.raise();
            }
            assert!(serving.as_mut().poll(&mut cx).is_pending());
        }

        gate.open.raise();
        let stopped = (0..100)
            .find_map(|_| match serving.as_mut().poll(&mut cx) {
                Poll::Ready(stopped) => Some(stopped),
                Poll::Pending => None,
            })
            .expect("the server waited for a client");
        assert_eq!(gate.passed.get(), 3);
        assert_eq!(stopped.unwrap().connections.len(), 2);
    }

    #[cfg(feature = "std")]
    #[test]
    fn clients_that_leave_fds_unread_hold_up_no_other() {
        // One client never reads the file descriptors that it gets, and the other one takes its
        // time. The third call that the services handle stops the server.
        for (method, num_streamed) in [("Files", 0), ("StreamFiles", 1)] {
            let calls = Rc::new(Calls::stopping_after(3));
            let connections = [
                getting_fds(method).never_read(),
                getting_fds("Files").read_late(),
            ]
            .map(|socket| (Connection::new(socket), Stopping(calls.clone())));
            let server = MultiServer::new(Sockets(None), |_: &mut Connection<MockSocket>| {
                Stopping(calls.clone())
            })
            .with_connections(connections);

            let mut run = pin!(server.run_until(calls.stop.raised()));
            let mut cx = Context::from_waker(Waker::noop());
            let stopped = (0..100)
                .find_map(|_| match run.as_mut().poll(&mut cx) {
                    Poll::Ready(stopped) => Some(stopped.unwrap()),
                    Poll::Pending => None,
                })
                .expect("the server waits for the client that doesn't read");
            // The third call is the second one of the client that reads. The other client gets no
            // further reply.
            let written: Vec<_> = stopped
                .connections
                .iter()
                .map(|(conn, _)| conn.write().write_half().written_data())
                .collect();
            assert!(written.contains(&&b"{}\0{}\0"[..]), "{written:?}");
            assert_eq!(written.len(), 2 - num_streamed);
            assert_eq!(calls.counted.get(), 1);
            assert_eq!(calls.streamed.get(), num_streamed);
        }
    }

    // Only Linux limits the file descriptors that are sent but not read yet.
    #[cfg(all(feature = "std", any(target_os = "linux", target_os = "android")))]
    #[test]
    fn calls_wait_until_clients_leave_room_for_the_fds_of_the_reply() {
        // Five clients make two calls each. They read their replies late, or never. In the latter
        // case, two replies take up more than a third of the limit.
        for (reads, num_handled) in [(true, 10), (false, 2)] {
            let calls = Rc::new(Calls::stopping_after(0));
            let connections = (0..5).map(|_| {
                let socket = getting_fds("Files");
                let conn = Connection::new(if reads {
                    socket.read_late()
                } else {
                    socket.never_read()
                });

                (conn, Stopping(calls.clone()))
            });
            let server = MultiServer::new(Sockets(None), |_: &mut Connection<MockSocket>| {
                Stopping(calls.clone())
            })
            .with_connections(connections);
            let limits = Limits::with_max_fds(16);
            let mut serving = pin!(server.serve(limits, calls.stop.raised()));
            assert!(poll_while_woken(serving.as_mut()).is_none());
            assert_eq!(calls.handled.get(), num_handled);

            // The server closed none of the connections.
            calls.stop.raise();
            let stopped = serving.now_or_never().expect("the server doesn't stop");
            assert_eq!(stopped.unwrap().connections.len(), 5);
        }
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

    #[tokio::test]
    async fn upgrade_answered_by_a_stream_closes_the_connection() {
        let reads: [&[u8]; 2] = [
            b"{\"method\":\"org.example.StreamAndStop\",\"upgrade\":true}\0",
            // Not handled, since the connection is closed.
            b"{\"method\":\"org.example.Count\"}\0",
        ];
        let calls = Rc::new(Calls::stopping_after(0));
        let server = MultiServer::new(
            Sockets(Some([socket(&reads)].into())),
            |_: &mut Connection<MockSocket>| Stopping(calls.clone()),
        );
        server.run().await.unwrap();

        assert_eq!(calls.handled.get(), 1);
        // The stream, which raises the stop with its first reply, gave none.
        assert!(!calls.stop.raised.get());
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

    #[test]
    fn call_with_an_invalid_parameter_keeps_its_connection() {
        // The first call gets an error, as its parameter is of the wrong type, and the connection
        // is served on.
        let echo: &[u8] =
            b"{\"method\":\"org.example.Echo\",\"parameters\":{\"name\":\"AAAAAAAA\"}}\0";
        let invalid: &[u8] = b"{\"method\":\"org.example.Echo\",\"parameters\":{\"name\":1}}\0";
        let sockets = [socket(&[invalid, echo])];
        let echoed = Rc::new(Cell::new(0));
        let server = MultiServer::new(Sockets(Some(sockets.into())), |_| Echo(echoed.clone()));

        let mut run = pin!(server.run());
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..100 {
            if let Poll::Ready(result) = run.as_mut().poll(&mut cx) {
                result.unwrap();
                assert_eq!(echoed.get(), 1);

                return;
            }
        }
        panic!("the server didn't serve the call after the invalid one");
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
        // The client reads 1 byte of the reply and makes room for more after a while, by which
        // time the stop that the call raised has completed.
        let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Count\"}\0"];
        let calls = Rc::new(Calls::stopping_after(1));
        let server = MultiServer::new(
            Sockets(Some([socket(&reads).writing_in_chunks(1)].into())),
            |_: &mut Connection<MockSocket>| Stopping(calls.clone()),
        );
        let stopped = server.run_until(calls.stop.raised()).await.unwrap();
        let [(mut conn, _)] = <[_; 1]>::try_from(stopped.connections).unwrap();
        assert_eq!(conn.write().write_half().written_data(), b"{");

        // The connection has the rest of the reply to write, which goes once.
        conn.flush().await.unwrap();
        assert_eq!(conn.write().write_half().written_data(), b"{}\0");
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
        // upgraded connection, or the client reads 1 byte of it and makes room for more after a
        // while, by which time the stop has completed, and the server closes the connection without
        // handing it over.
        for chunked in [false, true] {
            let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Upgrade\",\"upgrade\":true}\0"];
            let mut socket = socket(&reads);
            if chunked {
                socket = socket.writing_in_chunks(1);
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
        ) -> HandleResult<'ser, (), Self::ReplyStream, varlink_service::Error<'ser>> {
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
        // Raised by the calls that wait for the gate, as they start to wait.
        stop: Flag,
        // The calls that passed the gate.
        passed: Cell<usize>,
    }

    impl Gate {
        // Raise the stop, and wait for the gate to open.
        async fn pass(&self) {
            self.stop.raise();
            self.open.raised().await;
            self.passed.set(self.passed.get() + 1);
        }
    }

    #[derive(Debug)]
    struct Gated(Rc<Gate>);

    #[derive(Debug, Deserialize)]
    #[serde(tag = "method")]
    enum GateMethod {
        #[serde(rename = "org.example.Wait")]
        Wait,
        // As `Wait`, but the reply passes three files along.
        #[cfg(feature = "std")]
        #[serde(rename = "org.example.WaitForFiles")]
        WaitForFiles,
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
        ) -> HandleResult<'ser, (), Self::ReplyStream, varlink_service::Error<'ser>, Kept> {
            let gate = &self.0;
            let reply = match method.method() {
                GateMethod::Wait => {
                    gate.pass().await;

                    MethodReply::Single(None)
                }
                #[cfg(feature = "std")]
                GateMethod::WaitForFiles => {
                    gate.pass().await;
                    let files = (0..3).map(|_| file().into()).collect();

                    return (MethodReply::Single(None), files);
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
