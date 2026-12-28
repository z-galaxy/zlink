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
use futures_util::{
    FutureExt, Stream,
    future::{MaybeDone, maybe_done},
};
use in_turn::poll_in_turn;
pub use multi::{MakeService, MultiServer, MultiStopped, Unsaved};
use replies::{Replies, Unfinished};
use serde::Serialize;
use service::{MethodReply, ReplyStreamItem, TakeOver, Upgraded};

use crate::{
    Connection, Reply,
    call::Incoming,
    connection::{Limits, Socket, Usage},
    varlink_service,
    yield_now::yield_now,
};

/// A server.
///
/// The server listens for incoming connections and handles method calls using a service. It handles
/// one method call at a time, so that the methods of the service can take `&mut self` without any
/// locks, and a method that takes a while to reply holds up the method calls on all the other
/// connections meanwhile. [`MultiServer`] serves each connection with a service of its own instead,
/// so that the connections are served concurrently.
///
/// A client that is slow to read its replies, or never reads them, only holds up its own
/// connection: the server goes on serving the others. Until the client has made room for a reply,
/// the server neither handles another call on its connection nor takes another reply from its
/// stream.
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
    /// handle: the server handles those first. Before anything else on a connection, it writes what
    /// the connection still has to write, such as the rest of a reply that a stopped server
    /// interrupted. It sets them up to take file descriptors as the service does, whatever they
    /// were set up for before.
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
    /// # Limit on file descriptors
    ///
    /// The server limits the number of file descriptors that its clients take up (`std` only).
    /// Otherwise, they could use up all those of the process. This is what counts:
    ///
    /// * Each connection counts as two: its socket, and the pidfd that comes with the credentials
    ///   of the client.
    /// * Each file descriptor that a client sends counts as one until the method that gets it
    ///   returns. If the method streams its replies, it counts until the stream ends. If the method
    ///   upgrades the connection to another protocol, it counts until that protocol ends.
    /// * Each file descriptor of a reply counts as one while it waits to be sent.
    /// * On macOS, each socket of a reply counts as one until the connection ends. The server has
    ///   to keep it open until then. Otherwise, the system could shut it down on its way to the
    ///   client.
    ///
    /// All clients together can take up three quarters of `RLIMIT_NOFILE`, the number of file
    /// descriptors that the process can have open. The server reads `RLIMIT_NOFILE` when it starts
    /// to run.
    ///
    /// The clients of one user can take up three quarters of what the clients of the other users
    /// leave. A single user can thus not shut the others out. The server knows the user of a client
    /// by the credentials that the connection has. The Unix domain socket listeners of the runtime
    /// crates fetch these (see [`Listener::accept`](crate::Listener::accept)). A client without
    /// known credentials only counts towards the limit for all clients. A user with several user
    /// IDs, such as subordinate ones, counts as several users.
    ///
    /// `RLIMIT_NOFILE` is usually 1024 on Linux. That makes 384 connections if the clients send no
    /// file descriptors, or 288 if all clients are of one user. On macOS, it's usually 256. That
    /// makes 96 connections, or 72. If your service has more clients at once, or gets many file
    /// descriptors from them, raise `RLIMIT_NOFILE` before you run the server.
    ///
    /// The server closes the connections that go over the limit. These are the connections of:
    ///
    /// * further clients, until others leave. The Varlink specification recommends that. The server
    ///   may also refuse a client right after another one left, because it may not know that yet.
    /// * clients that send more file descriptors than there's room for.
    /// * clients whose replies have file descriptors that wait to be sent, if there's no room for
    ///   these.
    /// * clients that get more sockets than there's room for. This only happens on macOS.
    ///
    /// The connections that you give to the server count too, but it serves all of them (see
    /// [`Server::with_connections`]).
    ///
    /// The limit doesn't count the file descriptors that:
    ///
    /// * your service opens for anything but a reply
    /// * your service receives over an upgraded connection
    /// * your service keeps once a method is done
    /// * other servers in the process take up
    ///
    /// If these use up the rest, the server fails to accept the next connection, and returns the
    /// error.
    ///
    /// # Limit on unread file descriptors
    ///
    /// Linux limits how many file descriptors the processes of a user can have sent that the
    /// receivers haven't read yet. That limit is `RLIMIT_NOFILE` too. Beyond it, replies with file
    /// descriptors fail, unless the service is privileged.
    ///
    /// To stay within it, the server also limits how many file descriptors of replies the clients
    /// leave unread (Linux and `std` only). This limit is as large as the one on the file
    /// descriptors that clients take up, and each user can have the same share of it. The server
    /// waits for clients to read, so that the replies stay within the limit:
    ///
    /// * After a reply with file descriptors, it waits until the client has read them. Only then
    ///   does it send the next reply of a stream, or handle the next call of that client.
    /// * While the clients of a user leave more than a third of the user's share unread, it handles
    ///   no further calls of that user. The streams of that user wait too.
    ///
    /// The server goes on to serve the other clients meanwhile. If there's no room for the file
    /// descriptors of a reply even so, it closes the connection. The clients of other users can
    /// cause that, because the server doesn't wait for them. If your service sends many file
    /// descriptors to several users at once, raise `RLIMIT_NOFILE` before you run the server.
    ///
    /// # Limits on memory
    ///
    /// A method call can take up 16 MiB at most. Services that use systemd's `sd-varlink` have the
    /// same limit. The server closes the connection of a client that sends a larger one.
    ///
    /// The server also limits the memory that the messages of its clients take up (`std` only).
    /// This is what counts:
    ///
    /// * Each method call of more than 64 KiB counts from when the server starts to receive it
    ///   until its method returns. It counts as the next power of two: one of 5 MiB counts as 8
    ///   MiB.
    /// * Each reply of more than 64 KiB counts until the server has written it.
    ///
    /// All clients together can take up 512 MiB. The clients of one user can take up three quarters
    /// of what the clients of the other users leave. The server closes the connections that go over
    /// the limit.
    ///
    /// The limit doesn't count the memory that your service takes up, such as for the parameters
    /// of a method call.
    ///
    /// # Panics
    ///
    /// On Linux with Tokio, the server panics at the first reply with file descriptors if the
    /// timers of the runtime aren't enabled. `#[tokio::main]` and
    /// [`tokio::runtime::Builder::enable_all`] enable them.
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
    /// [`tokio::runtime::Builder::enable_all`]: https://docs.rs/tokio/latest/tokio/runtime/struct.Builder.html#method.enable_all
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
    /// `stop` between method calls, so that the calls in progress are handled first, but waits for
    /// no client to make room for a reply, so that a client that doesn't read its replies can't
    /// block the shutdown. It then stops accepting connections and reading method calls, and
    /// returns its listener, its service and the connections that it served, each between two
    /// method calls (see [`Stopped`]). Dropping them shuts the server down, and serving them again
    /// continues from where it stopped, as another server does that is given the connections (see
    /// [`Server::with_connections`]): the method calls that the server read but didn't handle stay
    /// in their connections, and so does the unwritten part of an interrupted reply, which is
    /// written first. The connections whose replies still stream, and those that were upgraded to
    /// another protocol, are closed, as nothing generic can continue them.
    ///
    /// A write is interrupted whenever it has to wait for the client, as it does for a reply larger
    /// than the socket buffer, even if the client is reading. Dropping the connection then loses
    /// the rest of the reply, so flush the connections before dropping them (see
    /// [`Connection::flush`]): concurrently, as some clients may never read, and with a timeout of
    /// your choice.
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
        let limits = Limits::new();
        let mut connections =
            Self::serve(&mut listener, &mut service, connections, limits, stop).await?;
        for conn in &mut connections {
            // The limits are only for connections of this server.
            conn.take_usage();
        }

        Ok(Stopped {
            listener,
            service,
            connections,
        })
    }

    /// Serve `connections`, along with those that `listener` accepts, with `service`. `limits`
    /// apply to all of them.
    ///
    /// This ends once `stop` completes, or once the listener and all of the connections are closed.
    /// The output is the connections that are between two method calls by then.
    async fn serve<Stop>(
        listener: &mut Listener,
        service: &mut Service,
        connections: Vec<Connection<Listener::Socket>>,
        mut limits: Limits,
        stop: Stop,
    ) -> crate::Result<Vec<Connection<Listener::Socket>>>
    where
        Stop: Future<Output = ()>,
    {
        let stop = pin!(stop);
        let mut stop = stop.fuse();
        let mut stopped = false;
        // Whether the futures below are to give their connections back. They borrow it, so a `Cell`
        // would rule out that the future of the server is `Send`, which only a bug of the compiler
        // does as it is (see `Server::run`).
        let give_back = AtomicBool::new(false);
        // The futures that read the next method call on each connection, and hold it meanwhile.
        // Like the one that accepts the next connection, they're kept while the server handles the
        // calls on other connections, as a new one starts with a system call on the sockets of some
        // runtimes.
        let mut reads = Vec::with_capacity(connections.len());
        // The futures that write the replies that their clients have yet to make room for, and
        // serve the connections that were upgraded to another protocol, each holding its connection
        // meanwhile. The server polls them even while it handles a method call, so that such a
        // connection neither holds up the others nor waits for them.
        let mut background = Vec::with_capacity(connections.len());
        for mut conn in connections {
            Service::take_in(&mut conn);
            // The server serves these even if they go over the limits.
            conn.set_usage(limits.new_usage(conn.peer_user()));
            // What the connection still has to write goes before its next method call.
            let writing = write_rest(Box::new(conn), NextStep::Receive, &give_back);
            background.push(Box::pin(maybe_done(writing)));
        }
        let mut accepting = pin!(accept(listener));
        let mut listener_closed = false;
        // The connection that the server accepted last, and its counters. It stays here until
        // there's room for it. The server closes it if there's still no room once the others had
        // `turns_left` more turns.
        let mut accepted: Option<(Box<Connection<_>>, Usage)> = None;
        let mut turns_left = 0;
        // The futures that wait for the next reply of each stream, and hold its connection
        // meanwhile. They're kept as the reads are.
        let mut reply_streams = Vec::new();
        // The read and the reply stream to poll first, so that they take turns.
        let mut next_read = 0;
        let mut next_reply_stream = 0;
        // How many more reads can complete before what comes after them gets its turn.
        let mut reads_left = MAX_READS_IN_A_ROW;
        let mut num_turns = 0;

        while !stopped {
            if num_turns == MAX_TURNS_IN_A_ROW {
                num_turns = 0;
                yield_now().await;
            }
            num_turns += 1;
            // Take back the connections that the futures in the background are done with.
            background.retain_mut(|writing| {
                let Some(done) = writing.as_mut().take_output() else {
                    return true;
                };
                match done {
                    Some((conn, NextStep::Receive)) => {
                        reads.push(Box::pin(read_call(conn, &give_back)));
                    }
                    Some((conn, NextStep::Stream(replies))) => {
                        reply_streams.push(Box::pin(next_reply(replies, conn)));
                    }
                    Some((_, NextStep::Upgrade(_) | NextStep::Close)) | None => (),
                }

                false
            });
            if let Some((mut conn, mut usage)) = accepted.take() {
                if usage.add_connection() {
                    conn.set_usage(usage);
                    reads.push(Box::pin(read_call(conn, &give_back)));
                } else if turns_left == 0 {
                    debug!(
                        "There's no room for client {}. Closing its connection",
                        conn.id()
                    );
                } else {
                    turns_left -= 1;
                    accepted = Some((conn, usage));
                }
            }
            if listener_closed
                && reads.is_empty()
                && reply_streams.is_empty()
                && background.is_empty()
            {
                break;
            }

            // The server accepts no other connection while it has no room for the last one.
            let is_full = accepted.is_some();
            let accepting_next = poll_fn(|cx| {
                if is_full {
                    return Poll::Pending;
                }

                accepting.as_mut().poll(cx)
            });
            let reading = poll_fn(|cx| {
                if reads_left == 0 {
                    // What comes after the reads gets its turn, even if more of them are ready. If
                    // it has nothing to do, the wake-up has the server go on with them at once.
                    reads_left = MAX_READS_IN_A_ROW;
                    cx.waker().wake_by_ref();

                    return Poll::Pending;
                }

                poll_in_turn(&mut reads, next_read, |read| read.as_mut().poll(cx))
            });
            let replying = poll_fn(|cx| {
                poll_in_turn(&mut reply_streams, next_reply_stream, |reply| {
                    reply.as_mut().poll(cx)
                })
            });
            let idling = poll_fn(|_| {
                if is_full {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            });

            futures_util::select_biased! {
                // 0. Drive the futures in the background. They take in nothing more, so they can
                // come before the stop, and have to: a connection whose upgrade was just confirmed
                // is taken over even if the server stops then.
                () = poll_fn(|cx| poll_background(&mut background, cx)).fuse() => (),
                // 1. Stop, which comes before the rest so that nothing more is taken once it's time
                // to.
                () = stop => stopped = true,
                // 2. Accept a new connection.
                (listener, conn) = accepting_next.fuse() => {
                    match conn? {
                        Some(mut conn) => {
                            Service::take_in(&mut conn);
                            let usage = limits.new_usage(conn.peer_user());
                            accepted = Some((Box::new(conn), usage));
                            // That's one more than the reads get in a row, so that the reply
                            // streams get one too.
                            turns_left = MAX_READS_IN_A_ROW + 1;
                        }
                        None => listener_closed = true,
                    }
                    accepting.set(accept(listener));
                    // The other futures of the task get their turn too, even if the listener always
                    // has a connection to accept.
                    yield_now().await;
                }
                // 3. Handle the method calls read from the connections.
                (idx, (mut conn, read)) = reading.fuse() => {
                    next_read = idx + 1;
                    reads_left -= 1;
                    let next = match read {
                        Ok(()) => {
                            let handling = handle_next(&mut conn, service);
                            with_background(handling, &mut background).await
                        }
                        Err(e) => {
                            debug!("Error reading from client {}: {:?}", conn.id(), e);
                            None
                        }
                    };

                    // Most replies go at once, and the server then reads the next call. Before any
                    // other step, only `write_rest` flushes, as another flush may have to wait.
                    let written = match next {
                        Some(NextStep::Receive) => conn.flush_to_client().now_or_never(),
                        _ => None,
                    };
                    match (written, next) {
                        (Some(Ok(())), _) => {
                            reads[idx].set(read_call(conn, &give_back));
                            continue;
                        }
                        (Some(Err(e)), _) => {
                            debug!("Error writing to client {}: {:?}", conn.id(), e);
                        }
                        // What the connection has left to write goes before its next step.
                        (None, Some(next)) => {
                            let writing = write_rest(conn, next, &give_back);
                            background.push(Box::pin(maybe_done(writing)));
                        }
                        (None, None) => (),
                    }
                    // The server reads no more calls from the connection, for now or for good.
                    let _read = reads.swap_remove(idx);
                }
                // 4. Read replies from the reply streams and send them off.
                (idx, (replies, mut conn, item)) = replying.fuse() => {
                    next_reply_stream = idx + 1;
                    // The reads and the replies alternate as long as there are both.
                    reads_left = 1;
                    let id = conn.id();

                    match item {
                        Some(Ok(item)) => {
                            let sending = async {
                                enqueue_item(&mut conn, item)?;

                                conn.flush_to_client().await
                            };
                            match sending.now_or_never() {
                                Some(Ok(())) => {
                                    reply_streams[idx].set(next_reply(replies, conn));
                                    continue;
                                }
                                Some(Err(e)) => {
                                    debug!("Error writing to client {}: {:?}", id, e);
                                }
                                // The next reply waits until the client has made room for this
                                // one, and has read its file descriptors.
                                None => {
                                    let next = NextStep::Stream(replies);
                                    let writing = write_rest(conn, next, &give_back);
                                    background.push(Box::pin(maybe_done(writing)));
                                }
                            }
                        }
                        // This closes the connection.
                        Some(Err(Unfinished)) => (),
                        None => {
                            trace!("Stream closed for client {}", id);
                            reads.push(Box::pin(read_call(conn, &give_back)));
                        }
                    }
                    let _reply = reply_streams.swap_remove(idx);
                }
                // 5. Nothing else is ready, except perhaps reads that sit out this poll. So the
                // server closes the connection that it has no room for without waiting any longer.
                () = idling.fuse() => turns_left = 0,
            }
        }
        let served = reads.len() + reply_streams.len() + background.len();
        // None of the futures waits for anything any more.
        give_back.store(true, Ordering::Relaxed);
        let mut connections = Vec::with_capacity(reads.len());
        for read in reads {
            let (conn, _) = read.await;
            connections.push(*conn);
        }
        for mut writing in background {
            writing.as_mut().await;
            if let Some(Some((conn, NextStep::Receive))) = writing.as_mut().take_output() {
                connections.push(*conn);
            }
        }
        if stopped {
            debug!(
                "Stopping the server, giving back {} connections and closing {} that stream \
                 replies or were upgraded",
                connections.len(),
                served - connections.len(),
            );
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

/// How many reads, most of which give a method call, a server handles in a row before the rest of
/// its work, such as sending the next reply of a stream, gets its turn.
///
/// While streams have replies ready, the rest gets its turn after each read. Otherwise, it waits
/// for up to this many reads, as polling all the streams takes time too.
///
/// The number is odd because tokio and zruntime let a task do only 128 I/O operations before it
/// yields. With a number that divides 128, such as 32, the turn could always come just when the
/// task has no operations left.
const MAX_READS_IN_A_ROW: usize = 31;

/// How many turns a server takes in a row before it lets the other tasks of its runtime run.
///
/// A few busy clients are enough for the server to always have another turn to take. Tokio and
/// zruntime make a task yield once it did 128 I/O operations, but not all runtimes do. Besides,
/// Tokio and zruntime don't count what the servers write through `WriteHalf::try_write`.
const MAX_TURNS_IN_A_ROW: usize = 128;

/// Accept the next connection from `listener`, which comes back along with it.
///
/// This first yields three times, each of which lets the server serve one of the others, so that
/// clients that keep connecting can't hold them up. Once wouldn't be enough, as the server also has
/// to read from each connection that it accepted, if only to find out that the client closed it.
async fn accept<Listener>(
    listener: &mut Listener,
) -> (
    &mut Listener,
    crate::Result<Option<Connection<Listener::Socket>>>,
)
where
    Listener: listener::Listener,
{
    for _ in 0..3 {
        yield_now().await;
    }
    let conn = listener::next_connection(listener).await;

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
    let read = unless_given_back(pin!(conn.read_mut().wait_for_call()), give_back).await;

    (conn, read.unwrap_or(Ok(())))
}

/// Wait for the next reply to send over `conn` (see [`Replies::next_for`]), and give it back along
/// with `replies` and `conn`.
async fn next_reply<St, Params, Error, Sock>(
    mut replies: Replies<St>,
    mut conn: Box<Connection<Sock>>,
) -> (
    Replies<St>,
    Box<Connection<Sock>>,
    Option<Result<ReplyStreamItem<Params, Error>, Unfinished>>,
)
where
    St: Stream<Item = ReplyStreamItem<Params, Error>> + Unpin,
    Sock: Socket,
{
    let reply = replies.next_for(&mut conn).await;

    (replies, conn, reply)
}

/// Write what `conn` has left to write, however long its client takes to make room for it, and
/// then, if that confirmed an upgrade, serve the upgraded connection until that's done.
///
/// One future does both, as the server may be handling a method call that waits for the upgraded
/// connection by the time that the whole reply is written.
///
/// The output is `conn`, along with the `next` step for the server to take with it, or `None` if
/// the server is done with it. Once `give_back` is set, the future is done as soon as it's polled,
/// and gives `conn` back with whatever is still to be written, unless it was upgraded.
async fn write_rest<Sock, St, Upgrade>(
    mut conn: Box<Connection<Sock>>,
    next: NextStep<St, Upgrade>,
    give_back: &AtomicBool,
) -> Option<(Box<Connection<Sock>>, NextStep<St, Upgrade>)>
where
    Sock: Socket,
    Upgrade: TakeOver<Sock>,
{
    let id = conn.id();
    let flushed = unless_given_back(pin!(conn.flush_to_client()), give_back).await;

    match (flushed, next) {
        (Some(Err(e)), _) => {
            debug!("Error writing to client {}: {:?}", id, e);

            None
        }
        // The socket is handed over only once the reply that confirms the upgrade was written in
        // full.
        (Some(Ok(())), NextStep::Upgrade(state)) => {
            trace!("Client {} upgraded, handing over its socket", id);
            let (socket, _held) = Upgraded::new(*conn);
            let serving = pin!(state.take_over(socket));
            unless_given_back(serving, give_back).await;
            trace!("Done serving upgraded client {}", id);

            None
        }
        (None, NextStep::Upgrade(_)) => {
            debug!(
                "Stopped before confirming the upgrade of client {}, closing it",
                id
            );

            None
        }
        (_, next) => Some((conn, next)),
    }
}

/// The output of `future`, unless `give_back` is set by the time that it's polled.
fn unless_given_back<Fut>(
    mut future: Pin<&mut Fut>,
    give_back: &AtomicBool,
) -> impl Future<Output = Option<Fut::Output>>
where
    Fut: Future,
{
    poll_fn(move |cx| {
        if give_back.load(Ordering::Relaxed) {
            return Poll::Ready(None);
        }

        future.as_mut().poll(cx).map(Some)
    })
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
    // Nothing borrows the call any more, not even the stream that its method may have returned.
    conn.read_mut().shrink_buffer();
    if !matches!(handled, Ok(NextStep::Stream(_) | NextStep::Upgrade(_))) {
        // The service is done with the call and with the file descriptors that came with it.
        conn.read_mut().count_fds();
    }

    handled
        .inspect_err(|e| warn!("Error enqueuing the reply to client {}: {:?}", id, e))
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

            let replies = Replies::new(s, call.more(), conn.another_usage());

            return Ok(NextStep::Stream(replies));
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
///
/// This logs its errors. The caller has to close the connection then.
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

    let enqueued = match item {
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
    };

    enqueued.inspect_err(|e| warn!("Error enqueuing a reply to client {}: {:?}", conn.id(), e))
}

/// Drive `future` to completion, along with the futures in the `background`.
///
/// The server serves all its connections from a single task, so those would otherwise make no
/// progress while it awaits a method call, even one that waits for one of them in turn, e.g. for a
/// transfer over an upgraded connection to complete.
async fn with_background<Fut, Writing>(
    future: Fut,
    background: &mut [Pin<Box<MaybeDone<Writing>>>],
) -> Fut::Output
where
    Fut: Future,
    Writing: Future,
{
    let mut future = pin!(future);

    poll_fn(|cx| {
        if let Poll::Ready(output) = future.as_mut().poll(cx) {
            return Poll::Ready(output);
        }

        let _ = poll_background(background, cx);

        Poll::Pending
    })
    .await
}

/// Poll all the futures in the `background`.
///
/// The output is [`Poll::Ready`] if any of them is done.
fn poll_background<Writing>(
    background: &mut [Pin<Box<MaybeDone<Writing>>>],
    cx: &mut Context<'_>,
) -> Poll<()>
where
    Writing: Future,
{
    let mut polled = Poll::Pending;
    for writing in background {
        if writing.as_mut().poll(cx).is_ready() {
            polled = Poll::Ready(());
        }
    }

    polled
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
