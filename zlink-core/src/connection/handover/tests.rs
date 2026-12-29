use core::{
    future::Future,
    mem,
    net::Ipv4Addr,
    pin::pin,
    task::{Context, Waker},
};
use std::{
    io::{PipeReader, Read, Write},
    net::TcpListener,
    os::unix::net::{UnixDatagram, UnixStream},
};

use serde::Deserialize;
use serde_json::{Value, json};
use zoter::{Restore, Save};

use super::*;
use crate::{
    Error,
    connection::socket::Socket,
    test_utils::mock_socket::{MockSocket, MockWriteHalf},
};

/// A hand-over comes back from its record and its file descriptors as it was: the socket, what
/// was read and enqueued, the file descriptors that go with them, each where it was, the
/// credentials that came with the latest read, and the calls with replies to come.
#[test]
fn record_round_trip() {
    let (socket, mut peer) = UnixStream::pair().unwrap();
    let (read_a, write_a) = pipe();
    let (read_b, write_b) = pipe();
    let (read_c, write_c) = pipe();
    let (read_d, write_d) = pipe();
    let handover = Handover {
        socket,
        unreceived: b"{\"method\":\"a\"}\0{\"method".to_vec(),
        unreceived_fds: [
            PendingFds {
                pos: 3,
                fds: vec![write_a],
            },
            PendingFds {
                pos: 22,
                fds: vec![write_b, write_c],
            },
        ]
        .into(),
        received_credentials: Some(Arc::new(PassedCredentials::new(
            Uid::from_raw(1000),
            Gid::from_raw(100),
            Pid::from_raw(4242),
        ))),
        unwritten: b"{\"parameters\":{}}\0{}\0".to_vec(),
        unwritten_fds: [MessageFds {
            fds: vec![write_d.into()],
            offset: 18,
            len: 3,
        }]
        .into(),
        num_unread_fds: 2,
        unanswered_calls: vec![true, false],
        service: None,
    };

    let mut restored = round_trip(&handover).unwrap();
    assert_eq!(restored.unreceived, handover.unreceived);
    assert_eq!(restored.unwritten, handover.unwritten);
    assert_eq!(restored.num_unread_fds, 2);
    assert_eq!(restored.unanswered_calls, handover.unanswered_calls);
    let creds = restored.received_credentials.as_deref().unwrap();
    assert_eq!(creds.unix_user_id().as_raw(), 1000);
    assert_eq!(creds.unix_primary_group_id().as_raw(), 100);
    assert_eq!(creds.process_id(), Pid::from_raw(4242));
    let positions: Vec<_> = restored
        .unreceived_fds
        .iter()
        .map(|pending| (pending.pos, pending.fds.len()))
        .collect();
    assert_eq!(positions, [(3, 1), (22, 2)]);
    let [msg] = <[_; 1]>::try_from(Vec::from(mem::take(&mut restored.unwritten_fds))).unwrap();
    assert_eq!((msg.offset, msg.len), (18, 3));
    // Each file descriptor is of the file that it was of.
    let restored_fds = restored
        .unreceived_fds
        .iter()
        .flat_map(|pending| &pending.fds)
        .map(AsFd::as_fd)
        .chain(msg.fds.iter().map(AsFd::as_fd));
    for (fd, read) in restored_fds.zip([read_a, read_b, read_c, read_d]) {
        check_pipe(fd, read);
    }
    // So is the socket.
    restored.socket.write_all(b"ping").unwrap();
    let mut buf = [0; 4];
    peer.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"ping");
}

/// The record is the JSON object that the module's documentation shows.
#[test]
fn record_is_json() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let handover = Handover {
        socket,
        unreceived: b"{\"method\":\"a\"}\0{\"method".to_vec(),
        unreceived_fds: [PendingFds {
            pos: 3,
            fds: vec![pipe().1],
        }]
        .into(),
        received_credentials: Some(Arc::new(PassedCredentials::new(
            Uid::from_raw(1000),
            Gid::from_raw(100),
            Pid::from_raw(4242),
        ))),
        unwritten: b"{\"parameters\":{}}\0".to_vec(),
        unwritten_fds: [MessageFds {
            fds: vec![pipe().1.into()],
            offset: 0,
            len: 18,
        }]
        .into(),
        num_unread_fds: 2,
        unanswered_calls: vec![true, false],
        service: None,
    };

    let record: Value = serde_json::from_slice(&record(&handover)).unwrap();
    assert_eq!(
        record,
        json!({
            "version": 1,
            "unreceived": "eyJtZXRob2QiOiJhIn0AeyJtZXRob2Q=",
            "unreceivedFds": [{ "pos": 3, "count": 1 }],
            "receivedCredentials": { "pid": 4242, "uid": 1000, "gid": 100 },
            "unwritten": "eyJwYXJhbWV0ZXJzIjp7fX0A",
            "unwrittenFds": [{ "offset": 0, "len": 18, "count": 1 }],
            "numUnreadFds": 2,
            "unansweredCalls": [true, false]
        })
    );
}

/// A hand-over of a connection with nothing left to receive or to write, and no replies to come.
#[test]
fn record_of_nothing_left() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let handover = Handover {
        socket,
        unreceived: Vec::new(),
        unreceived_fds: VecDeque::new(),
        received_credentials: None,
        unwritten: Vec::new(),
        unwritten_fds: VecDeque::new(),
        num_unread_fds: 0,
        unanswered_calls: Vec::new(),
        service: None,
    };
    let record: Value = serde_json::from_slice(&record(&handover)).unwrap();
    assert_eq!(
        record,
        json!({
            "version": 1,
            "unreceived": "",
            "unreceivedFds": [],
            "receivedCredentials": null,
            "unwritten": "",
            "unwrittenFds": [],
            "numUnreadFds": 0,
            "unansweredCalls": []
        })
    );
    assert_eq!(handover.fds().len(), 1);

    let restored = round_trip(&handover).unwrap();
    assert!(restored.unreceived.is_empty() && restored.unwritten.is_empty());
    assert!(restored.unanswered_calls.is_empty());
    assert!(restored.received_credentials.is_none());
}

/// The record of credentials without a process leaves its ID out, and they come back without one.
#[test]
fn record_of_credentials_without_a_process() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let handover = Handover {
        socket,
        unreceived: Vec::new(),
        unreceived_fds: VecDeque::new(),
        received_credentials: Some(Arc::new(PassedCredentials::new(
            Uid::from_raw(1000),
            Gid::from_raw(100),
            None,
        ))),
        unwritten: Vec::new(),
        unwritten_fds: VecDeque::new(),
        num_unread_fds: 0,
        unanswered_calls: Vec::new(),
        service: None,
    };
    let record: Value = serde_json::from_slice(&record(&handover)).unwrap();
    assert_eq!(
        record["receivedCredentials"],
        json!({ "uid": 1000, "gid": 100 })
    );

    let restored = round_trip(&handover).unwrap();
    let creds = restored.received_credentials.unwrap();
    assert_eq!(creds.process_id(), None);
    assert_eq!(creds.unix_user_id().as_raw(), 1000);
}

/// What the service of the connection saved goes in the record as JSON, and comes back as it was,
/// with no file descriptors of its own. So does a `null`, which a service saves whose state is
/// `None`: only a record without it has none.
#[test]
fn record_of_the_state_of_a_service() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let state = json!({ "calls": 3, "name": "a" });
    let handover = Handover {
        socket,
        unreceived: Vec::new(),
        unreceived_fds: VecDeque::new(),
        received_credentials: None,
        unwritten: Vec::new(),
        unwritten_fds: VecDeque::new(),
        num_unread_fds: 0,
        unanswered_calls: Vec::new(),
        service: Some(serde_json::value::to_raw_value(&state).unwrap()),
    };
    let record = record(&handover);
    let json: Value = serde_json::from_slice(&record).unwrap();
    assert_eq!(json["service"], state);
    assert_eq!(handover.fds().len(), 1);

    let restored = round_trip(&handover).unwrap();
    let service: Value = serde_json::from_str(restored.service.unwrap().get()).unwrap();
    assert_eq!(service, state);

    let null = edited(&record, |json| json["service"] = Value::Null);
    let restored = round_trip_of(&null, &handover).unwrap();
    assert_eq!(restored.service.unwrap().get(), "null");
    let without = edited(&record, |json| {
        json.as_object_mut().unwrap().remove("service");
    });
    let restored = round_trip_of(&without, &handover).unwrap();
    assert!(restored.service.is_none());

    let handover = Handover {
        service: Some(serde_json::value::to_raw_value(&None::<u64>).unwrap()),
        ..handover
    };
    let restored = round_trip(&handover).unwrap();
    assert_eq!(restored.service.unwrap().get(), "null");
}

/// A record that isn't of a hand-over, or whose file descriptors don't match it, is refused, as is
/// one that a later version of zlink made.
#[test]
fn refused_records() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let handover = Handover {
        socket,
        unreceived: b"{}\0".to_vec(),
        unreceived_fds: [PendingFds {
            pos: 0,
            fds: vec![pipe().1],
        }]
        .into(),
        received_credentials: None,
        unwritten: Vec::new(),
        unwritten_fds: VecDeque::new(),
        num_unread_fds: 0,
        unanswered_calls: vec![false],
        service: None,
    };
    let record = record(&handover);
    let fds = || -> Vec<OwnedFd> {
        handover
            .fds()
            .iter()
            .map(|fd| fd.try_clone_to_owned().unwrap())
            .collect()
    };
    let credentials = |pid: i64, uid: u32, gid: u32| {
        edited(&record, |json| {
            json["receivedCredentials"] = json!({ "pid": pid, "uid": uid, "gid": gid });
        })
    };

    let malformed = [
        // Not JSON.
        b"hand-over".to_vec(),
        // Not an object.
        b"[]".to_vec(),
        // Of no version.
        edited(&record, |json| {
            json.as_object_mut().unwrap().remove("version");
        }),
        // Of a version before the first.
        edited(&record, |json| json["version"] = 0.into()),
        // What was read, not in base64.
        edited(&record, |json| json["unreceived"] = "{}".into()),
        // A list of file descriptors that came with a byte past what was read.
        edited(&record, |json| json["unreceivedFds"][0]["pos"] = 3.into()),
        // More file descriptors in the list than there are.
        edited(&record, |json| json["unreceivedFds"][0]["count"] = 2.into()),
        // A list of file descriptors of a message past what was enqueued.
        edited(&record, |json| {
            json["unwrittenFds"] = json!([{ "offset": 0, "len": 1, "count": 0 }]);
        }),
        // The calls with replies to come, not as a list of booleans.
        edited(&record, |json| json["unansweredCalls"] = 1.into()),
        // Credentials of no process.
        credentials(0, 1000, 100),
        credentials(-1, 1000, 100),
        credentials(i64::from(i32::MAX) + 1, 1000, 100),
        // Credentials of no user.
        credentials(1, u32::MAX, 100),
        // Credentials of no group.
        credentials(1, 1000, u32::MAX),
        // Cut short.
        record[..record.len() - 1].to_vec(),
    ];
    for record in malformed {
        assert_eq!(
            kind(Handover::restore(&record, fds())),
            io::ErrorKind::InvalidData
        );
    }
    // Too many file descriptors for the record.
    let mut more = fds();
    more.push(pipe().1);
    assert_eq!(
        kind(Handover::restore(&record, more)),
        io::ErrorKind::InvalidData
    );
    // A first file descriptor that isn't a Unix domain stream socket: no socket, one of
    // datagrams, or a stream socket of another domain.
    let datagrams = UnixDatagram::unbound().unwrap();
    let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    for other in [pipe().1, datagrams.into(), tcp.into()] {
        let mut with_other = fds();
        with_other[0] = other;
        let refused = Handover::restore(&record, with_other);
        assert_eq!(kind(refused), io::ErrorKind::InvalidData);
    }

    // One of a later version.
    let later = edited(&record, |json| json["version"] = (VERSION + 1).into());
    assert_eq!(
        kind(Handover::restore(&later, fds())),
        io::ErrorKind::Unsupported
    );

    // A later version can add fields, which this one ignores.
    let longer = edited(&record, |json| json["later"] = true.into());
    let restored = Handover::restore(&longer, fds()).unwrap();
    assert_eq!(restored.unreceived, b"{}\0");
    // Versions up to 0.10.2 didn't keep track of the calls with replies to come, and those up to
    // 0.11.1 didn't count the file descriptors that weren't read yet.
    let shorter = edited(&record, |json| {
        let json = json.as_object_mut().unwrap();
        json.remove("unansweredCalls");
        json.remove("numUnreadFds");
    });
    let restored = Handover::restore(&shorter, fds()).unwrap();
    assert!(restored.unanswered_calls.is_empty());
    assert_eq!(restored.num_unread_fds, 0);
    // Credentials of a process, a user and a group come back.
    let restored = Handover::restore(&credentials(1, 0, 0), fds()).unwrap();
    let creds = restored.received_credentials.unwrap();
    assert_eq!(creds.process_id(), Pid::from_raw(1));
}

/// A record is only saved into memory of its length.
#[test]
fn record_saved_into_memory_of_its_length() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let handover = Handover {
        socket,
        unreceived: Vec::new(),
        unreceived_fds: VecDeque::new(),
        received_credentials: None,
        unwritten: Vec::new(),
        unwritten_fds: VecDeque::new(),
        num_unread_fds: 0,
        unanswered_calls: Vec::new(),
        service: None,
    };
    let len = handover.saved_len().unwrap();
    for len in [len - 1, len + 1] {
        let error = handover.save(&mut vec![0; len]).unwrap_err();
        assert_eq!(io::Error::from(error).kind(), io::ErrorKind::InvalidInput);
    }
}

/// The messages that a connection read but didn't receive come first in the connection that goes
/// on from it, along with their file descriptors, before what it reads.
#[tokio::test]
async fn unreceived_messages_come_first() {
    // Two whole calls and the start of a third, whose file descriptors came with the last byte of
    // the first read, and the end of the third.
    let reads: [&[u8]; 2] = [
        b"{\"method\":\"org.example.A\"}\0{\"method\":\"org.example.B\"}\0{\"method\":",
        b"\"org.example.C\"}\0",
    ];
    let (read_end, write_end) = pipe();
    let (read, _) = MockSocket::with_reads(&reads, vec![vec![write_end], Vec::new()]).split();
    let mut conn = ReadConnection::new(read, 0);
    conn.set_receive_fds(true);
    let (call, fds) = conn.receive_call::<Method>().await.unwrap();
    assert_eq!((call.method(), fds.len()), (&Method::A, 0));

    let (read, unreceived, fds) = conn.into_unreceived();
    assert_eq!(&unreceived[..10], b"{\"method\":");
    let mut conn = ReadConnection::with_unreceived(read, 1, unreceived, fds, None);
    conn.set_receive_fds(true);
    let (call, fds) = conn.receive_call::<Method>().await.unwrap();
    assert_eq!((call.method(), fds.len()), (&Method::B, 0));
    let (call, fds) = conn.receive_call::<Method>().await.unwrap();
    assert_eq!(call.method(), &Method::C);
    let [fd] = <[_; 1]>::try_from(fds).unwrap();
    check_pipe(fd.as_fd(), read_end);
}

/// What a connection enqueued but didn't write goes first in the connection that goes on from it,
/// along with the file descriptors of its messages.
#[tokio::test]
async fn unwritten_messages_go_first() {
    let (_, write) = MockSocket::with_responses(&[]).split();
    let mut conn = WriteConnection::new(write, 0);
    let (read_end, write_end) = pipe();
    conn.enqueue(&Method::A, vec![write_end.into()]).unwrap();
    conn.enqueue(&Method::B, Vec::new()).unwrap();

    let (_, unwritten, fds) = conn.into_unwritten();
    let mut conn = WriteConnection::with_unwritten(MockWriteHalf::new(), 1, unwritten, fds);
    conn.write(&Method::C, Vec::new()).await.unwrap();
    let write = conn.write_half();
    assert_eq!(
        write.written_data(),
        b"{\"method\":\"org.example.A\"}\0{\"method\":\"org.example.B\"}\0\
          {\"method\":\"org.example.C\"}\0"
    );
    let written = write.fds_written();
    let [fds] = written.as_slice() else {
        panic!("{written:?}");
    };
    let [fd] = fds.as_slice() else {
        panic!("{fds:?}");
    };
    check_pipe(fd.as_fd(), read_end);
}

/// What a flush wrote before it was dropped doesn't go again: the connection that goes on from it
/// writes the rest, along with the file descriptors that didn't go yet.
#[tokio::test]
async fn partly_written_messages_go_on_from_where_they_stopped() {
    let mut conn = WriteConnection::new(MockWriteHalf::new().writing_in_chunks(4), 0);
    let (read_a, write_a) = pipe();
    let (read_b, write_b) = pipe();
    conn.enqueue(&Method::A, vec![write_a.into()]).unwrap();
    conn.enqueue(&Method::B, vec![write_b.into()]).unwrap();
    // The first write takes 4 bytes of the first message, with its file descriptor, and the flush
    // is dropped as the second waits for room.
    let mut cx = Context::from_waker(Waker::noop());
    assert!(pin!(conn.flush()).poll(&mut cx).is_pending());

    let (write, unwritten, fds) = conn.into_unwritten();
    assert_eq!(write.written_data(), b"{\"me");
    check_written_fd(&write, read_a);
    assert_eq!(
        unwritten,
        b"thod\":\"org.example.A\"}\0{\"method\":\"org.example.B\"}\0"
    );
    let positions: Vec<_> = fds.iter().map(|msg| (msg.offset, msg.len)).collect();
    assert_eq!(positions, [(23, 27)]);

    let mut conn = WriteConnection::with_unwritten(MockWriteHalf::new(), 1, unwritten, fds);
    conn.flush().await.unwrap();
    let write = conn.write_half();
    assert_eq!(
        write.written_data(),
        b"thod\":\"org.example.A\"}\0{\"method\":\"org.example.B\"}\0"
    );
    assert_eq!(write.fd_positions(), [23]);
    check_written_fd(write, read_b);
}

/// A message of a record that comes with a list of no file descriptors is written as any other,
/// in as many writes as it takes, and so are the messages after it.
#[tokio::test]
async fn unwritten_messages_with_no_fds_go() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let (read_b, write_b) = pipe();
    let unwritten = b"{\"method\":\"org.example.A\"}\0{\"method\":\"org.example.B\"}\0";
    let handover = Handover {
        socket,
        unreceived: Vec::new(),
        unreceived_fds: VecDeque::new(),
        received_credentials: None,
        unwritten: unwritten.to_vec(),
        unwritten_fds: [
            MessageFds {
                fds: Vec::new(),
                offset: 0,
                len: 27,
            },
            MessageFds {
                fds: vec![write_b.into()],
                offset: 27,
                len: 27,
            },
        ]
        .into(),
        num_unread_fds: 0,
        unanswered_calls: Vec::new(),
        service: None,
    };
    let restored = round_trip(&handover).unwrap();

    let write = MockWriteHalf::new().writing_in_chunks(5);
    let mut conn =
        WriteConnection::with_unwritten(write, 1, restored.unwritten, restored.unwritten_fds);
    conn.flush().await.unwrap();
    let write = conn.write_half();
    assert_eq!(write.written_data(), unwritten);
    assert_eq!(write.fd_positions(), [27]);
    check_written_fd(write, read_b);
}

/// A connection has the credentials of its peer as soon as it's taken over. A server tells the user
/// of the client by them.
#[cfg(feature = "server")]
#[test]
fn taken_over_connections_have_the_credentials_of_their_peers() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let handover = Handover {
        socket,
        unreceived: Vec::new(),
        unreceived_fds: VecDeque::new(),
        received_credentials: None,
        unwritten: Vec::new(),
        unwritten_fds: VecDeque::new(),
        num_unread_fds: 0,
        unanswered_calls: Vec::new(),
        service: None,
    };
    let conn = Connection::<MockSocket>::take_over(handover).unwrap();
    // The peer is this process, which made the pair.
    let pid = conn.credentials.unwrap().process_id().unwrap();
    assert_eq!(pid.as_raw(), std::process::id());
}

/// The file descriptors that the client has yet to read go on counting with the next server, until
/// it finds out that the client read them.
#[cfg(feature = "server")]
#[tokio::test]
async fn unread_fds_count_after_a_hand_over() {
    use crate::connection::Limits;

    let (socket, _peer) = UnixStream::pair().unwrap();
    let handover = Handover {
        socket,
        unreceived: Vec::new(),
        unreceived_fds: VecDeque::new(),
        received_credentials: None,
        unwritten: b"{}\0".to_vec(),
        unwritten_fds: [MessageFds {
            fds: vec![pipe().1.into()],
            offset: 0,
            len: 3,
        }]
        .into(),
        num_unread_fds: 4,
        unanswered_calls: Vec::new(),
        service: None,
    };
    let mut conn = Connection::<MockSocket>::take_over(handover).unwrap();
    // This has room for 12.
    let mut limits = Limits::with_max_fds(16);
    conn.set_usage(limits.new_usage(None));
    assert_eq!(limits.room_for_unread_fds(), 7);
    conn.flush_to_client().await.unwrap();
    assert_eq!(limits.room_for_unread_fds(), 12);
}

#[cfg(feature = "server")]
impl TryFrom<UnixStream> for MockSocket {
    type Error = Error;

    fn try_from(_socket: UnixStream) -> crate::Result<Self> {
        Ok(Self::with_responses(&[]))
    }
}

#[derive(Debug, PartialEq, Deserialize, serde::Serialize)]
#[serde(tag = "method")]
enum Method {
    #[serde(rename = "org.example.A")]
    A,
    #[serde(rename = "org.example.B")]
    B,
    #[serde(rename = "org.example.C")]
    C,
}

/// `handover`, out of its record and duplicates of its file descriptors.
fn round_trip(handover: &Handover) -> crate::Result<Handover> {
    round_trip_of(&record(handover), handover)
}

/// The hand-over out of `record` and duplicates of the file descriptors of `handover`.
fn round_trip_of(record: &[u8], handover: &Handover) -> crate::Result<Handover> {
    let fds = handover
        .fds()
        .iter()
        .map(|fd| fd.try_clone_to_owned().unwrap())
        .collect();

    Handover::restore(record, fds)
}

/// The record of `handover`.
fn record(handover: &Handover) -> Vec<u8> {
    let mut record = vec![0; handover.saved_len().unwrap()];
    handover.save(&mut record).unwrap();

    record
}

/// `record`, with its JSON edited by `edit`.
fn edited(record: &[u8], edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut json = serde_json::from_slice(record).unwrap();
    edit(&mut json);

    serde_json::to_vec(&json).unwrap()
}

/// The kind of the error of a restore that failed.
fn kind(restored: crate::Result<Handover>) -> io::ErrorKind {
    match restored {
        Err(Error::Io(e)) => e.kind(),
        other => panic!("{other:?}"),
    }
}

/// `?` converts the error of a zoter result into `Error::Handover`, which keeps it as its source
/// and shows its message.
#[test]
fn zoter_error_converts() {
    use core::error::Error as _;

    fn fails() -> crate::Result<()> {
        Err(zoter::Error::NoManager)?;

        Ok(())
    }

    let error = fails().unwrap_err();
    assert!(
        matches!(error, Error::Handover(zoter::Error::NoManager)),
        "{error:?}"
    );
    let source = error.source().unwrap().downcast_ref::<zoter::Error>();
    assert!(
        matches!(source, Some(zoter::Error::NoManager)),
        "{source:?}"
    );
    assert!(
        error
            .to_string()
            .contains(&zoter::Error::NoManager.to_string())
    );
}

/// The two ends of a pipe, the write end as a file descriptor.
fn pipe() -> (PipeReader, OwnedFd) {
    let (read, write) = std::io::pipe().unwrap();

    (read, write.into())
}

/// Check that `write` wrote a single list of file descriptors, of the write end of the pipe that
/// `read` is the read end of.
fn check_written_fd(write: &MockWriteHalf, read: PipeReader) {
    let written = write.fds_written();
    let [fds] = written.as_slice() else {
        panic!("{written:?}");
    };
    let [fd] = fds.as_slice() else {
        panic!("{fds:?}");
    };
    check_pipe(fd.as_fd(), read);
}

/// Check that `fd` is of the write end of the pipe that `read` is the read end of.
fn check_pipe(fd: BorrowedFd<'_>, mut read: PipeReader) {
    let mut write = std::fs::File::from(fd.try_clone_to_owned().unwrap());
    write.write_all(b"x").unwrap();
    drop(write);
    let mut byte = [0];
    read.read_exact(&mut byte).unwrap();
    assert_eq!(&byte, b"x");
}
