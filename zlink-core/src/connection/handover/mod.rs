//! The hand-over of a connection to another process: [`Handover`].
//!
//! The record of a hand-over, which [`zoter::Save`] makes and [`zoter::Restore`] reads, is a JSON
//! object of zlink's own, such as:
//!
//! ```json
//! {
//!     "version": 1,
//!     "unreceived": "eyJtZXRob2QiOiJhIn0AeyJtZXRob2Q=",
//!     "unreceivedFds": [{ "pos": 3, "count": 1 }],
//!     "receivedCredentials": { "pid": 4242, "uid": 1000, "gid": 100 },
//!     "unwritten": "eyJwYXJhbWV0ZXJzIjp7fX0A",
//!     "unwrittenFds": [{ "offset": 0, "len": 18, "count": 1 }],
//!     "numUnreadFds": 2,
//!     "unansweredCalls": [true, false],
//!     "service": { "calls": 3 }
//! }
//! ```
//!
//! * `version`: the version of the record's format, `VERSION`. zlink refuses a record of a later
//!   version of the format, and ignores the fields that it doesn't know, so that adding fields
//!   needs no new version of the format.
//! * `unreceived`: what was read off the socket and not received, in base64, as it needn't be text:
//!   it can end in the middle of a message, or be anything that a client sent.
//! * `unreceivedFds`: the lists of file descriptors that came with what was read, in the order of
//!   the bytes that they came with, each the position of its byte in what was read and its count of
//!   file descriptors.
//! * `receivedCredentials`: the credentials that came with the latest read, or `null` where none
//!   came: the IDs of the process, where it's known, of its user and of its group.
//! * `unwritten`: what was enqueued and not written, in base64.
//! * `unwrittenFds`: the lists of file descriptors that go with what was enqueued, in the order of
//!   their messages, each the position of its message in what was enqueued, the length of the
//!   message and its count of file descriptors.
//! * `numUnreadFds`: how many file descriptors were sent that the peer may not have read yet. The
//!   records of zlink 0.11.1 and earlier don't have it.
//! * `unansweredCalls`: a boolean for each call that the connection made and that still has replies
//!   to be received, in the order of the calls: `false` if the connection knows that the call
//!   didn't set `more`, so that no reply to it may continue, and `true` otherwise. It's absent from
//!   the records of zlink 0.10.2 and earlier, which didn't keep track of these calls.
//! * `service`: what the service of the connection saved, as JSON, where a server handed the
//!   connection over along with its service (see `MultiStopped::hand_over`), and absent otherwise.
//!   A `null` is what the service saved, as for one whose state is `None`, rather than nothing. It
//!   has no file descriptors.
//!
//! The file descriptors of the record are the socket's, then those of the lists of what was read,
//! and then those of the lists of what was enqueued, each in their order.

use alloc::{
    borrow::{Cow, ToOwned},
    boxed::Box,
    collections::VecDeque,
    vec::Vec,
};
use core::{iter, sync::atomic::Ordering};
use std::{
    io,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::Arc,
};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;

use super::{
    Connection, Gid, NEXT_ID, PassedCredentials, Pid, ReadConnection, Uid, WriteConnection,
    read_connection::PendingFds,
    socket::{IntoStd, Socket},
    write_connection::MessageFds,
};
use crate::{Fd, unix_utils};

impl<S> Connection<S>
where
    S: Socket,
{
    /// Hand the connection over, for another process to go on with it from where it is, such as
    /// the next instance of a service that restarts.
    ///
    /// The [`Handover`] holds the socket of the connection, its halves joined back into it and
    /// given up whole (see [`Socket::join`] and [`IntoStd`]), what was read off it but not
    /// received, such as the method calls that a server read but didn't handle, and what was
    /// enqueued but not written, along with the file descriptors of both, and the credentials that
    /// came with the latest read, which are those of what was read but not received. It also tells
    /// of the calls that the connection made and whose replies weren't all received. The other
    /// process goes on with it through [`Connection::take_over`]. The credentials of the peer, and
    /// those to send, are left behind, for the other process to fetch or to set anew.
    ///
    /// It fails with [`crate::Error::ProtocolViolation`] once the connection has received a message
    /// that broke the protocol (see [`ReadConnection`]), as the other process would receive what
    /// came after it otherwise, and as [`Socket::join`] and [`IntoStd::into_std`] do.
    pub fn hand_over(self) -> crate::Result<Handover>
    where
        S: IntoStd,
    {
        self.read.fail_if_broken()?;
        let (mut read, write) = self.split();
        let unanswered_calls = (read.num_answered_calls..)
            .map_while(|index| write.calls.more(index))
            .collect();
        let received_credentials = read.take_received_credentials();
        #[cfg(feature = "server")]
        let num_unread_fds = write.num_unread_fds;
        #[cfg(not(feature = "server"))]
        let num_unread_fds = 0;
        let (read, unreceived, unreceived_fds) = read.into_unreceived();
        let (write, unwritten, unwritten_fds) = write.into_unwritten();
        let socket = S::join(read, write)?.into_std()?;

        Ok(Handover {
            socket,
            unreceived,
            unreceived_fds,
            received_credentials,
            unwritten,
            unwritten_fds,
            num_unread_fds,
            unanswered_calls,
            service: None,
        })
    }

    /// The connection that `handover` handed over, which goes on from where it was: what was read
    /// but not received is received first, and what was enqueued but not written goes ahead of
    /// what is sent next, or flushed. The replies to the calls made before the hand-over that
    /// weren't received yet can still be received, and [`Connection::call_method`] discards them
    /// otherwise, as it does those to any earlier call.
    ///
    /// zlink 0.10.2 and earlier didn't hand these calls over, so a connection that comes from there
    /// takes the replies to them for those to later calls. Unless all of the replies were received
    /// before the hand-over, open a new connection in place of such a one.
    ///
    /// The connection receives no file descriptors, whatever the one that was handed over was set
    /// to. Where it's used directly, set it to receive them (see
    /// [`ReadConnection::set_receive_fds`]) before it receives messages that come with some, those
    /// that were read but not received included, as their file descriptors are closed otherwise.
    /// `Server::take_over` and `MultiServer::take_over` set each connection that they take over to
    /// receive them if its service does (see `Service::RECEIVES_FDS`).
    ///
    /// The socket becomes an `S` through its `TryFrom` impl, as those of the runtime crates make
    /// one on the runtime of the calling thread: tokio's panics outside of a runtime.
    pub fn take_over(handover: Handover) -> crate::Result<Self>
    where
        S: TryFrom<UnixStream, Error = crate::Error>,
    {
        let Handover {
            socket,
            unreceived,
            unreceived_fds,
            received_credentials,
            unwritten,
            unwritten_fds,
            num_unread_fds,
            unanswered_calls,
            service: _,
        } = handover;
        // A server needs them to limit what each user can take up.
        #[cfg(feature = "server")]
        let credentials = unix_utils::get_peer_credentials(&socket).ok().map(Arc::new);
        #[cfg(not(feature = "server"))]
        let credentials = None;
        let (read, write) = S::try_from(socket)?.split();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let read = ReadConnection::with_unreceived(
            read,
            id,
            unreceived,
            unreceived_fds,
            received_credentials,
        );
        let mut write = WriteConnection::with_unwritten(write, id, unwritten, unwritten_fds);
        #[cfg(feature = "server")]
        {
            write.num_unread_fds = num_unread_fds;
        }
        // Only a server counts them.
        #[cfg(not(feature = "server"))]
        let _ = num_unread_fds;
        for more in unanswered_calls {
            write.calls.add(more);
        }

        Ok(Self {
            read,
            write,
            credentials,
        })
    }
}

/// A connection handed over to another process (see [`Connection::hand_over`]), such as the next
/// instance of a service that restarts, which goes on with it from where it was (see
/// [`Connection::take_over`]).
///
/// It goes to the other process as a record of bytes and file descriptors, through the
/// [`Save`](zoter::Save) and [`Restore`](zoter::Restore) traits of zoter 0.3, as an item that
/// [`zoter::Store::hand_over`] stores. A server gives its connections back between method calls as
/// it stops, for that (see `Server::run_until`), or hands them over itself, along with the state
/// of its services (see `Stopped::hand_over` and `MultiStopped::hand_over`). The record is a JSON
/// object of zlink's own, which later versions of zlink read too, and which zlink refuses where its
/// format is of a later version.
#[derive(Debug)]
pub struct Handover {
    /// The socket of the connection.
    socket: UnixStream,
    /// What was read off the socket but not received.
    unreceived: Vec<u8>,
    /// The file descriptors that came with `unreceived`, positioned in it.
    unreceived_fds: VecDeque<PendingFds>,
    /// The credentials that came with the latest read, those of `unreceived`.
    received_credentials: Option<Arc<PassedCredentials>>,
    /// What was enqueued to be written to the socket but not written.
    unwritten: Vec<u8>,
    /// The file descriptors of the messages of `unwritten`, positioned in it.
    unwritten_fds: VecDeque<MessageFds>,
    /// How many file descriptors were sent that the peer may not have read yet.
    num_unread_fds: usize,
    /// A boolean for each call that the connection made and that still has replies to be received,
    /// in the order of the calls: `false` if the connection knows that the call didn't set `more`,
    /// so that no reply to it may continue, and `true` otherwise.
    unanswered_calls: Vec<bool>,
    /// What the service of the connection saved, as JSON, where a server hands the connection over
    /// along with its service.
    service: Option<Box<RawValue>>,
}

#[cfg(feature = "server")]
impl Handover {
    /// The hand-over, along with `service`, what the service of the connection saved.
    pub(crate) fn with_service(self, service: Box<RawValue>) -> Self {
        Self {
            service: Some(service),
            ..self
        }
    }

    /// What the service of the connection saved, if it was handed over along with its service,
    /// taken out of the hand-over.
    pub(crate) fn take_service(&mut self) -> Option<Box<RawValue>> {
        self.service.take()
    }
}

impl Handover {
    /// The record of the hand-over.
    fn record(&self) -> Record<'_> {
        let unreceived_fds = self.unreceived_fds.iter().map(|pending| UnreceivedFds {
            pos: pending.pos,
            count: pending.fds.len(),
        });
        let unwritten_fds = self.unwritten_fds.iter().map(|msg| UnwrittenFds {
            offset: msg.offset,
            len: msg.len,
            count: msg.fds.len(),
        });
        let received_credentials = self
            .received_credentials
            .as_deref()
            .map(|creds| Credentials {
                pid: creds.process_id().map(Pid::as_raw),
                uid: creds.unix_user_id().as_raw(),
                gid: creds.unix_primary_group_id().as_raw(),
            });

        Record {
            version: VERSION,
            unreceived: Cow::Borrowed(&self.unreceived),
            unreceived_fds: unreceived_fds.collect(),
            received_credentials,
            unwritten: Cow::Borrowed(&self.unwritten),
            unwritten_fds: unwritten_fds.collect(),
            num_unread_fds: self.num_unread_fds,
            unanswered_calls: Cow::Borrowed(&self.unanswered_calls),
            service: self.service.as_deref(),
        }
    }
}

/// The record of the hand-over, and its file descriptors.
impl zoter::Save for Handover {
    fn saved_len(&self) -> Option<usize> {
        let mut len = Len(0);
        // Writing the record fails only where its writer does, which counting never does.
        serde_json::to_writer(&mut len, &self.record()).ok()?;

        Some(len.0)
    }

    /// Write the record of the hand-over into `dest`, which is [`Save::saved_len`] bytes long.
    ///
    /// It fails with [`zoter::Error::Io`] of [`io::ErrorKind::InvalidInput`] for a `dest` of
    /// another length.
    ///
    /// [`Save::saved_len`]: zoter::Save::saved_len
    fn save(&self, dest: &mut [u8]) -> zoter::Result<()> {
        let mut rest = &mut *dest;
        // Writing the record fails only where `rest` runs out.
        let written = serde_json::to_writer(&mut rest, &self.record());
        if written.is_err() || !rest.is_empty() {
            return Err(zoter::Error::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the memory is not as long as the record",
            )));
        }

        Ok(())
    }

    /// The file descriptors of the hand-over: that of the socket, then those that came with what
    /// was read, and then those of what was enqueued, in their order.
    fn fds(&self) -> Vec<BorrowedFd<'_>> {
        let unreceived = self.unreceived_fds.iter().flat_map(|pending| &pending.fds);
        let unwritten = self.unwritten_fds.iter().flat_map(|msg| &msg.fds);

        iter::once(self.socket.as_fd())
            .chain(unreceived.map(AsFd::as_fd))
            .chain(unwritten.map(AsFd::as_fd))
            .collect()
    }
}

/// The hand-over that [`zoter::Save`] saved, out of its record and its file descriptors.
impl zoter::Restore for Handover {
    type Error = crate::Error;

    /// Restore the hand-over that `record` and `fds` are of.
    ///
    /// It fails with [`crate::Error::Io`], of [`io::ErrorKind::InvalidData`] for a record that
    /// isn't of a hand-over, for file descriptors that don't match it, or whose first one isn't a
    /// Unix domain stream socket, and of [`io::ErrorKind::Unsupported`] for a record that a later
    /// version of zlink made, which this one can't read.
    fn restore(record: &[u8], fds: Vec<OwnedFd>) -> crate::Result<Self> {
        parse(record, fds).map_err(Into::into)
    }
}

/// The hand-over that `record` and `fds` are of.
fn parse(record: &[u8], fds: Vec<OwnedFd>) -> io::Result<Handover> {
    // The version comes first, as a record of a later one needn't read as one of this version.
    let Version { version } = serde_json::from_slice(record).map_err(|_| malformed())?;
    if version > VERSION {
        return Err(unsupported());
    }
    let Record {
        version,
        unreceived,
        unreceived_fds: unreceived_lists,
        received_credentials,
        unwritten,
        unwritten_fds: unwritten_lists,
        num_unread_fds,
        unanswered_calls,
        service,
    } = serde_json::from_slice(record).map_err(|_| malformed())?;
    // No version of the format came before the first.
    if version < VERSION {
        return Err(malformed());
    }
    let received_credentials = received_credentials.map(Credentials::passed).transpose()?;

    let mut fds = fds.into_iter();
    let socket = fds.next().ok_or_else(malformed)?;
    if !unix_utils::is_unix_stream(&socket) {
        return Err(malformed());
    }
    let mut take_fds = |count: usize| -> io::Result<Vec<OwnedFd>> {
        let taken: Vec<_> = fds.by_ref().take(count).collect();
        if taken.len() != count {
            return Err(malformed());
        }

        Ok(taken)
    };

    let mut unreceived_fds = VecDeque::with_capacity(unreceived_lists.len());
    for UnreceivedFds { pos, count } in unreceived_lists {
        // Each list came with a byte of its own, so they come in the order of their bytes.
        let after_last = unreceived_fds
            .back()
            .is_none_or(|last: &PendingFds| pos > last.pos);
        if pos >= unreceived.len() || !after_last {
            return Err(malformed());
        }
        unreceived_fds.push_back(PendingFds {
            pos,
            fds: take_fds(count)?,
        });
    }
    let mut unwritten_fds = VecDeque::with_capacity(unwritten_lists.len());
    for UnwrittenFds { offset, len, count } in unwritten_lists {
        // Each list goes with a message of its own, one after the other.
        let end = unwritten_fds
            .back()
            .map_or(0, |last: &MessageFds| last.offset + last.len);
        let fits = offset
            .checked_add(len)
            .is_some_and(|msg_end| msg_end <= unwritten.len());
        if offset < end || len == 0 || !fits {
            return Err(malformed());
        }
        unwritten_fds.push_back(MessageFds {
            fds: take_fds(count)?.into_iter().map(Fd::from).collect(),
            offset,
            len,
        });
    }
    if fds.next().is_some() {
        return Err(malformed());
    }

    Ok(Handover {
        socket: UnixStream::from(socket),
        unreceived: unreceived.into_owned(),
        unreceived_fds,
        received_credentials,
        unwritten: unwritten.into_owned(),
        unwritten_fds,
        num_unread_fds,
        unanswered_calls: unanswered_calls.into_owned(),
        service: service.map(ToOwned::to_owned),
    })
}

/// The record of a hand-over, which the module's documentation tells of.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record<'h> {
    version: u32,
    #[serde(with = "in_base64")]
    unreceived: Cow<'h, [u8]>,
    unreceived_fds: Vec<UnreceivedFds>,
    received_credentials: Option<Credentials>,
    #[serde(with = "in_base64")]
    unwritten: Cow<'h, [u8]>,
    unwritten_fds: Vec<UnwrittenFds>,
    #[serde(default)]
    num_unread_fds: usize,
    #[serde(default)]
    unanswered_calls: Cow<'h, [bool]>,
    #[serde(
        default,
        borrow,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    service: Option<&'h RawValue>,
}

/// The version of the format of a record, which is read before the rest of the record.
#[derive(Deserialize)]
struct Version {
    version: u32,
}

/// A list of file descriptors that came with what was read, in a record.
#[derive(Serialize, Deserialize)]
struct UnreceivedFds {
    /// The position of the byte that the list came with, in what was read.
    pos: usize,
    /// The count of the file descriptors of the list.
    count: usize,
}

/// A list of file descriptors that go with a message that was enqueued, in a record.
#[derive(Serialize, Deserialize)]
struct UnwrittenFds {
    /// The position of the message, in what was enqueued.
    offset: usize,
    /// The length of the message.
    len: usize,
    /// The count of the file descriptors of the list.
    count: usize,
}

/// The credentials that came with the latest read, in a record.
#[derive(Serialize, Deserialize)]
struct Credentials {
    /// The ID of the process, where it's known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    /// The ID of its user.
    uid: u32,
    /// The ID of its group.
    gid: u32,
}

impl Credentials {
    /// The credentials, which name a user and a group, and the process where it's known.
    fn passed(self) -> io::Result<Arc<PassedCredentials>> {
        // -1 names no user or group.
        if self.uid == u32::MAX || self.gid == u32::MAX {
            return Err(malformed());
        }
        // Nor does any process have an ID of 0, or one that a `pid_t` can't hold, which `Pid`
        // refuses.
        let pid = self
            .pid
            .map(|pid| Pid::from_raw(pid).ok_or_else(malformed))
            .transpose()?;
        let creds = PassedCredentials::new(Uid::from_raw(self.uid), Gid::from_raw(self.gid), pid);

        Ok(Arc::new(creds))
    }
}

/// A field of a record that's present, whatever its JSON: `null` included, which a service saves
/// whose state is `None` or `()`, and which `Option` would take for none. A field that's absent is
/// none, through `#[serde(default)]`.
fn present<'de, D>(deserializer: D) -> Result<Option<&'de RawValue>, D::Error>
where
    D: Deserializer<'de>,
{
    <&RawValue>::deserialize(deserializer).map(Some)
}

/// Bytes of a record, which needn't be text, as a JSON string of their base64.
mod in_base64 {
    use alloc::borrow::Cow;

    use base64::{Engine, display::Base64Display, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    use zcheapstr::CheapStr;

    pub(super) fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_str(&Base64Display::new(bytes, &STANDARD))
    }

    pub(super) fn deserialize<'de, 'b, D>(deserializer: D) -> Result<Cow<'b, [u8]>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let base64 = CheapStr::deserialize(deserializer)?;

        STANDARD
            .decode(&*base64)
            .map(Cow::Owned)
            .map_err(D::Error::custom)
    }
}

/// What counts the bytes written to it, and keeps none of them.
struct Len(usize);

impl io::Write for Len {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 += buf.len();

        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The error of a record, or file descriptors, that aren't of a hand-over.
fn malformed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "not the record of a hand-over of a connection and its file descriptors",
    )
}

/// The error of a record that a later version of zlink made.
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "the record of a hand-over of a connection that a later version of zlink made",
    )
}

/// The version of the record's format: zlink refuses a record of a later version of the format,
/// which it can't read.
const VERSION: u32 = 1;

#[cfg(test)]
mod tests;
