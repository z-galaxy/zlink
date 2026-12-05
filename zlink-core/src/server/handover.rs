//! Handing the connections of a server over to the next instance of the program, along with the
//! state of their services, and taking them over from the previous instance.

use alloc::vec::Vec;
use std::os::unix::net::UnixStream;

use serde::{Serialize, de::DeserializeOwned};
use zoter::{Restored, Store, Stored};

use super::{Server, Stopped, listener};
use crate::{
    Connection,
    connection::{Handover, socket::IntoStd},
};

/// A service that goes on in the next instance of the program, from the state that it saved as the
/// program handed its connections over.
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
    /// The state of the service, which goes over to the next instance of the program as JSON.
    type State: Serialize + DeserializeOwned;

    /// The state of the service, which goes over to the next instance of the program, as the
    /// service goes.
    fn save(self) -> Self::State;

    /// Go on from `state`, which a service of the previous instance of the program saved.
    ///
    /// The service of a [`Server`] is the one that the server was made with.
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
