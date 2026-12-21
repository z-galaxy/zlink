//! Handing the connections of a server over to the next instance of the program, along with the
//! state of their services, and taking them over from the previous instance.

use alloc::vec::Vec;
use std::os::unix::net::UnixStream;

use serde::{Serialize, de::DeserializeOwned};
use zoter::{Restored, RestoredItem, Store, Stored};

use super::{MakeService, MultiServer, MultiStopped, Server, SetUp, Stopped, Unsaved, listener};
use crate::{
    Connection,
    connection::{
        Handover,
        socket::{IntoStd, Socket},
    },
};

/// A service, or what makes the services of a [`MultiServer`], that goes on in the next instance of
/// the program, from the state that it saved as the program handed its connections over.
///
/// A program that restarts under systemd can hand its connections over to its next instance, which
/// goes on with them from where they were (see [`Connection::hand_over`]), but the services that
/// served them don't go along: the next instance has services of its own. A service that implements
/// this trait goes on all the same: [`Resume::save`] gives its state, which goes over along with
/// the connections, and [`Resume::resume`] has the service of the next instance go on from it. The
/// servers do the rest:
///
/// * [`Stopped::hand_over`] hands the connections of a [`Server`] over, along with the state of its
///   service, and [`Server::take_over`] has the service of the next instance resume from it.
/// * [`MultiStopped::hand_over`] hands each connection of a [`MultiServer`] over along with the
///   state of its service, and the state of what makes the services ([`MakeService`]), which holds
///   what they share, as the state of the hand-over. [`MultiServer::take_over`] has what makes the
///   services of the next instance resume from it first, and then makes the service of each
///   connection that it takes over, as it makes that of a connection that it accepts, and has it
///   resume from the state of the service that served the connection in the previous instance. What
///   makes the services, if it has nothing of its own to hand over, such as a closure, goes through
///   [`Unsaved`].
///
/// The state goes over as JSON, which the next instance reads as its own `State`, so its format is
/// yours to evolve: a version of the program reads what the previous one saved as long as its
/// `State` reads that JSON, as a struct does whose added fields have defaults
/// (`#[serde(default)]`). A state that the next instance can't read doesn't resume: the connections
/// that depend on it are closed, so that their clients reconnect to a service that starts afresh,
/// rather than go on with one that lost what it knew of them. To have them go on regardless, use a
/// `State` that reads any JSON, such as `serde_json::Value`, and make the best of what it holds in
/// [`Resume::resume`].
///
/// # Example
///
/// A service that counts the calls on its connection goes on counting in the next instance:
///
/// ```
/// use zlink_core::service::Resume;
///
/// struct CounterService {
///     calls: u64,
/// }
///
/// impl Resume for CounterService {
///     type State = u64;
///
///     fn save(self) -> u64 {
///         self.calls
///     }
///
///     fn resume(&mut self, calls: u64) {
///         self.calls = calls;
///     }
/// }
/// ```
pub trait Resume {
    /// The state, which goes over to the next instance of the program as JSON.
    type State: Serialize + DeserializeOwned;

    /// The state that goes over to the next instance of the program, as the server hands its
    /// connections over.
    ///
    /// What makes the services of a [`MultiServer`] saves its state last, once the services saved
    /// theirs and were dropped.
    fn save(self) -> Self::State;

    /// Go on from `state`, which the previous instance of the program saved.
    ///
    /// The service of a [`Server`] is the one that the server was made with. What makes the
    /// services of a [`MultiServer`] is the one that the server was made with too, which resumes
    /// before it makes any service, and the service of a connection is the one that it then made
    /// for the connection, as for one that the listener accepts.
    fn resume(&mut self, state: Self::State);
}

impl<Listener, Service> Stopped<Listener, Service>
where
    Listener: listener::Listener,
    Listener::Socket: IntoStd,
    Service: Resume,
{
    /// Hand the connections over to the next instance of the program, along with the state of the
    /// service, through `store`, and return what was stored.
    ///
    /// The state of the service ([`Resume::save`]) is the state of the hand-over, and each
    /// connection is an item of it, which goes on from where it was (see
    /// [`Connection::hand_over`]). [`Server::take_over`] takes them over in the next instance. The
    /// listener is dropped, as systemd keeps the socket of socket activation for the next instance.
    ///
    /// It fails with [`crate::Error::Json`] if the state of the service can't be serialized as
    /// JSON, and as [`Connection::hand_over`] fails, for a connection that can't be handed over:
    /// nothing is stored then, and the connections are closed. It fails with
    /// [`crate::Error::Handover`] if [`Store::hand_over`] fails, which may leave part of the
    /// hand-over in the store, with the sockets of some of the connections: their clients aren't
    /// disconnected until the next instance removes that part, as [`Store::take_over`] does.
    pub fn hand_over(self, store: Store) -> crate::Result<Stored> {
        let state = serde_json::to_vec(&self.service.save())?;
        let handovers = self
            .connections
            .into_iter()
            .map(Connection::hand_over)
            .collect::<crate::Result<Vec<_>>>()?;

        Ok(store.hand_over(state, (0..).zip(&handovers))?)
    }
}

impl<Listener, Service> Server<Listener, Service>
where
    Listener: listener::Listener,
    Listener::Socket: TryFrom<UnixStream, Error = crate::Error>,
    Service: Resume,
{
    /// Take over from the previous instance of the program what [`Stopped::hand_over`] handed
    /// over: the service resumes from the state that the service of the previous instance saved
    /// ([`Resume::resume`]), and the server serves the connections that were handed over too, along
    /// with those that the listener accepts, from where they were (see
    /// [`Server::with_connections`]).
    ///
    /// `restored` is what [`Store::take_over`] gives, which is `None` where nothing was handed
    /// over: the server is left as it is then. A hand-over with an empty state, as a program stores
    /// that hands its connections over itself, with no state, leaves the service as it is.
    ///
    /// Taking over doesn't fail, as systemd was told that the service started by then, and a
    /// program that failed would leave its clients with no service at all. What can't be taken
    /// over is closed instead, and logged as a warning. If the state of the service can't be read,
    /// as one that a later version of the program saved may not be, the service starts afresh and
    /// all the connections are closed, as their clients would otherwise go on with a service that
    /// lost what it knew of them. A connection that can't be taken over is closed alone (see
    /// [`Connection::take_over`]).
    ///
    /// The connections become sockets on the runtime of the calling thread, as with
    /// [`Connection::take_over`]: tokio's panic outside of a runtime.
    pub fn take_over(mut self, restored: Option<Restored>) -> Self {
        let Some(mut restored) = restored else {
            return self;
        };
        match read_state(restored.state()) {
            Ok(Some(state)) => self.service.resume(state),
            Ok(None) => (),
            Err(e) => {
                let closed = restored.take_items().count();
                warn!(
                    "Closed the {} connections handed over, as the state of their service can't \
                     be read: {:?}",
                    closed, e
                );

                return self;
            }
        }
        for item in restored.take_items() {
            let id = item.id;
            match item.restore::<Handover>().and_then(Connection::take_over) {
                Ok(conn) => self.connections.push(conn),
                Err(e) => warn!(
                    "Closing connection {} of the hand-over, which can't be taken over: {:?}",
                    id, e
                ),
            }
        }

        self
    }
}

impl<Listener, Make> MultiStopped<Listener, Make>
where
    Listener: listener::Listener,
    Listener::Socket: IntoStd,
    Make: MakeService<Listener::Socket> + Resume,
    Make::Service: Resume,
{
    /// Hand each connection over to the next instance of the program, along with the state of its
    /// service, and the state of what makes the services, through `store`, and return what was
    /// stored.
    ///
    /// Each connection is an item of the hand-over, which goes on from where it was (see
    /// [`Connection::hand_over`]), and which carries the state of its service ([`Resume::save`]),
    /// so that no ids are needed to pair them. The state of `make_service`, which holds what the
    /// services share (see [`MultiServer`]), is the state of the hand-over, which it saves last,
    /// once each service saved its own and was dropped, so that it saves what they share as they
    /// left it. [`MultiServer::take_over`] takes them over in the next instance, the other way
    /// around: what makes the services resumes first. The listener is dropped, as systemd keeps
    /// the socket of socket activation for the next instance.
    ///
    /// It fails with [`crate::Error::Json`] if the state of a service, or that of `make_service`,
    /// can't be serialized as JSON, and as [`Connection::hand_over`] fails, for a connection that
    /// can't be handed over: nothing is stored then, and the connections are closed. It fails with
    /// [`crate::Error::Handover`] if [`Store::hand_over`] fails, which may leave part of the
    /// hand-over in the store, with the sockets of some of the connections: their clients aren't
    /// disconnected until the next instance removes that part, as [`Store::take_over`] does.
    pub fn hand_over(self, store: Store) -> crate::Result<Stored> {
        let handovers = self
            .connections
            .into_iter()
            .map(|(conn, service)| {
                // The state is serialized once, here, rather than each time the record of the
                // hand-over is.
                let saved = serde_json::value::to_raw_value(&service.save())?;

                Ok(conn.hand_over()?.with_service(saved))
            })
            .collect::<crate::Result<Vec<_>>>()?;
        let state = serde_json::to_vec(&self.make_service.save())?;

        Ok(store.hand_over(state, (0..).zip(&handovers))?)
    }
}

impl<Listener, Make> MultiServer<Listener, Make>
where
    Listener: listener::Listener,
    Listener::Socket: TryFrom<UnixStream, Error = crate::Error>,
    Make: MakeService<Listener::Socket> + Resume,
    Make::Service: Resume,
{
    /// Take over from the previous instance of the program what [`MultiStopped::hand_over`] handed
    /// over: `make_service` resumes from the state that the one of the previous instance saved, and
    /// the server serves each connection that was handed over too, along with those that the
    /// listener accepts, from where it was, with a service that resumes from the state of the
    /// service that served it in the previous instance (see [`MultiServer::with_connections`]).
    ///
    /// `restored` is what [`Store::take_over`] gives, which is `None` where nothing was handed
    /// over: the server is left as it is then. Otherwise, `make_service` resumes first, from the
    /// state of the hand-over ([`Resume::resume`]), as it and the services may depend on that
    /// state. Each connection then gets its service from `make_service`, as a connection does that
    /// the listener accepts, which resumes from the state of the service that served the
    /// connection. A hand-over with an empty state, as a program stores that hands its connections
    /// over itself, with no state, leaves `make_service` as it is, and a connection that was handed
    /// over without the state of its service, as such a program hands them over, keeps the service
    /// that `make_service` makes for it.
    ///
    /// So `make_service` makes the service of each connection taken over, as it makes that of one
    /// that the listener accepts, with the connection set up the same way (see
    /// [`MultiServer::new`]), after it resumed and before the service resumes. What it counts
    /// or registers of the connections, in the state that it shares with the services, it counts
    /// or registers anew for those taken over: leave that out of the state that it saves, lest they
    /// count twice.
    ///
    /// Taking over doesn't fail, as systemd was told that the service started by then, and a
    /// program that failed would leave its clients with no service at all. What can't be taken
    /// over is closed instead, and logged as a warning. If the state of the hand-over can't be
    /// read as the state of `make_service`, as one that another version of the program saved may
    /// not be, `make_service` doesn't resume and all the connections are closed, as their services
    /// depend on it. If the state of the service of a connection can't be read, that connection is
    /// closed alone, and so is one that can't be taken over (see [`Connection::take_over`]).
    ///
    /// The connections become sockets on the runtime of the calling thread, as with
    /// [`Connection::take_over`]: tokio's panic outside of a runtime.
    pub fn take_over(mut self, restored: Option<Restored>) -> Self {
        let Some(mut restored) = restored else {
            return self;
        };
        match read_state(restored.state()) {
            Ok(Some(state)) => self.make_service.resume(state),
            Ok(None) => (),
            Err(e) => {
                let closed = restored.take_items().count();
                warn!(
                    "Closed the {} connections handed over, as the state that their services share \
                     can't be read: {:?}",
                    closed, e
                );

                return self;
            }
        }
        for item in restored.take_items() {
            let id = item.id;
            match taken_over(item) {
                Ok((mut conn, state)) => {
                    Make::Service::take_in(&mut conn);
                    let mut service = self.make_service.make_service(&mut conn);
                    if let Some(state) = state {
                        service.resume(state);
                    }
                    self.connections.push((conn, service));
                }
                Err(e) => warn!(
                    "Closing connection {} of the hand-over, which can't be taken over: {:?}",
                    id, e
                ),
            }
        }

        self
    }
}

/// What's wrapped in `Unsaved` hands nothing over: its state is `()`, which is `null` in JSON.
impl<Make> Resume for Unsaved<Make> {
    type State = ();

    fn save(self) {}

    fn resume(&mut self, (): ()) {}
}

/// The state of the hand-over, out of its record, or `None` where the record is empty, as it is
/// where the previous instance handed its connections over itself, with no state.
fn read_state<State>(record: &[u8]) -> crate::Result<Option<State>>
where
    State: DeserializeOwned,
{
    if record.is_empty() {
        return Ok(None);
    }

    Ok(Some(serde_json::from_slice(record)?))
}

/// The connection of `item`, taken over, with the state of its service, if it was handed over
/// along with its service.
fn taken_over<Sock, State>(
    item: RestoredItem<'_>,
) -> crate::Result<(Connection<Sock>, Option<State>)>
where
    Sock: Socket + TryFrom<UnixStream, Error = crate::Error>,
    State: DeserializeOwned,
{
    let mut handover = item.restore::<Handover>()?;
    // The state is read first, so that a connection whose service can't resume is closed before
    // it's taken over.
    let state = handover
        .take_service()
        .map(|saved| serde_json::from_str(saved.get()))
        .transpose()?;

    Ok((Connection::take_over(handover)?, state))
}
