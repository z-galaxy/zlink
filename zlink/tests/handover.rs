//! A service hands its connections over to its next instance, through the file descriptor store of
//! zoter's fake service manager, and the next instance goes on with them, as a service does that
//! restarts under systemd: a client that stays connected throughout gets the replies to its calls
//! from both instances, those that it sent as the first one stopped included, along with their
//! file descriptors. It runs on whichever runtime the features enable, tokio first, as the other
//! tests do. The calls read but not received go over with the credentials that came with them, a
//! reply that the first instance interrupted as it stopped is finished by the next one, and a
//! connection on a local zruntime runtime goes on on one too. The connection of a client goes over
//! as well, along with the calls that still have replies to come, and with the credentials of the
//! replies that it read ahead. The servers hand their connections over themselves, along with the
//! state of their services, and of what makes those of a `MultiServer`, which the next instance
//! resumes from, and close the connections whose state it can't read.

#![cfg(all(feature = "handover", feature = "service", target_os = "linux"))]

use std::{
    cell::{Cell, RefCell},
    future::poll_fn,
    io::{self, Read, Write},
    num::NonZeroU64,
    os::{fd::OwnedFd, unix::net::UnixStream as StdUnixStream},
    rc::Rc,
    task::{Poll, Waker},
    time::Duration,
};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;
use zlink::{
    Call, Connection, MakeService, MultiServer, ReadyListener, Server, Service, Stopped, Unsaved,
    connection::{Handover, Pid, Socket},
    introspect::{self, CustomType},
    service::Resume,
};
use zoter::{
    Restore, Restored, Save, Store,
    testing::{self, Manager},
};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix::{Stream, bind, connect};
#[cfg(feature = "tokio")]
use zlink::tokio::unix::{Stream, bind, connect};
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix::{bind, connect};
// The shared flavour of zruntime's, as a std socket becomes a stream of either.
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
type Stream = zlink::zruntime::unix::Stream;

#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn connections_go_on_in_the_next_instance() {
    let manager = Manager::new().unwrap();
    let (server_end, client_end) = StdUnixStream::pair().unwrap();
    let mut client = Connection::new(Stream::try_from(client_end).unwrap());

    // The first instance stops once it answered the first of two calls that the client sends at
    // once, the second with a file descriptor, which the first instance may read but not handle.
    let stop = Rc::new(Flag::default());
    let listener = ReadyListener::new(Stream::try_from(server_end).unwrap());
    let server = Server::new(listener, CounterService(Counter::new(0, stop.clone())));
    let (read, mut write) = StdUnixStream::pair().unwrap();
    write.write_all(b"passed").unwrap();
    drop(write);
    let calls = async {
        client.enqueue_call(&Call::new(Methods::Count)).unwrap();
        let read_call = Call::new(Methods::Read);
        client
            .write_mut()
            .enqueue_call(&read_call, vec![read.into()])
            .unwrap();
        client.flush().await.unwrap();

        received_count(&mut client).await
    };
    let (stopped, count) = tokio::join!(server.run_until(stop.raised()), calls);
    assert_eq!(count, 1);
    let Stopped {
        listener,
        service,
        connections,
        ..
    } = stopped.unwrap();

    // It hands its count and its connection over to the next instance through the store.
    let first = store(&manager);
    let handovers: Vec<Handover> = connections
        .into_iter()
        .map(|conn| conn.hand_over().unwrap())
        .collect();
    let items = (0..).zip(&handovers);
    let state = service.0.count.get().to_le_bytes();
    let stored = first.hand_over(&state[..], items).unwrap();
    assert_eq!(stored.items(), 1);
    drop(handovers);

    // The next instance takes over from it, and answers the second call, with its file
    // descriptor, before the client's next call.
    let mut passed = manager.passed().unwrap();
    let mut restored = store(&manager).take_over(&mut passed).unwrap().unwrap();
    let count = u32::from_le_bytes(restored.state().try_into().unwrap());
    let connections: Vec<Connection<Stream>> = restored
        .take_items()
        .map(|item| Connection::take_over(item.restore::<Handover>().unwrap()).unwrap())
        .collect();
    let stop = Rc::new(Flag::default());
    let server = Server::new(listener, CounterService(Counter::new(count, stop.clone())))
        .with_connections(connections);
    let calls = async {
        let (reply, _) = client.receive_reply::<Text, CounterError>().await.unwrap();
        let text = reply.unwrap().into_parameters().unwrap().text;
        client
            .send_call(&Call::new(Methods::Count), Vec::new())
            .await
            .unwrap();
        let count = received_count(&mut client).await;
        stop.raise();

        (text, count)
    };
    let (stopped, (text, count)) = tokio::join!(server.run_until(stop.raised()), calls);
    assert_eq!(text, "passed");
    assert_eq!(count, 2);
    assert_eq!(stopped.unwrap().connections.len(), 1);
}

/// The credentials that came with calls read but not received go over with them: the call that the
/// next instance receives off what the first one read has those of its sender, as it would without
/// the hand-over.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn credentials_of_calls_read_but_not_received_go_over() {
    let (server_end, client_end) = StdUnixStream::pair().unwrap();
    let mut client = Connection::new(Stream::try_from(client_end).unwrap());
    let mut server = Connection::new(Stream::try_from(server_end).unwrap());
    // Two calls at once, which the server reads at once.
    client.enqueue_call(&Call::new(Methods::Count)).unwrap();
    client.enqueue_call(&Call::new(Methods::Count)).unwrap();
    client.flush().await.unwrap();
    server.receive_call::<Methods>().await.unwrap();
    let creds = server.read().received_credentials().unwrap();
    let sender = (creds.process_id(), creds.unix_user_id());

    // The connection goes over through its record, which the next instance takes it over from.
    let (record, fds) = saved(&server.hand_over().unwrap());
    let handover = Handover::restore(&record, fds).unwrap();
    let mut server = Connection::<Stream>::take_over(handover).unwrap();
    server.receive_call::<Methods>().await.unwrap();
    let creds = server.read().received_credentials().unwrap();
    assert_eq!((creds.process_id(), creds.unix_user_id()), sender);
}

/// The credentials that came with the replies that a client read ahead, while its call waited for
/// room in the socket, go over with them, even if the client received none of them.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn credentials_of_replies_read_ahead_go_over() {
    let (mut service, mut client_end) = StdUnixStream::pair().unwrap();
    // The service never reads, so the call of the client finds no room in the socket.
    client_end.set_nonblocking(true).unwrap();
    let error = io::copy(&mut io::repeat(0), &mut client_end).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    let mut client = Connection::new(Stream::try_from(client_end).unwrap());
    service
        .write_all(b"{\"parameters\":{\"count\":1}}\0")
        .unwrap();
    let call = Call::new(Methods::Count);
    let sent = timeout(Duration::from_millis(100), client.send_call(&call, [])).await;
    assert!(sent.is_err());

    let (record, fds) = saved(&client.hand_over().unwrap());
    let json: serde_json::Value = serde_json::from_slice(&record).unwrap();
    assert_ne!(json["unreceived"], "");
    let handover = Handover::restore(&record, fds).unwrap();
    let mut client = Connection::<Stream>::take_over(handover).unwrap();
    assert!(client.received_credentials().is_none());
    assert_eq!(received_count(&mut client).await, 1);
    let creds = client.received_credentials().unwrap();
    assert_eq!(creds.process_id(), Pid::from_raw(std::process::id()));
}

/// The calls that a client made go over with its connection: the replies to them that are still to
/// come can be received after the hand-over, or are discarded otherwise, and the calls made after
/// it get their own.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn calls_with_replies_to_come_go_over() {
    // The first call sets `more` and gets two replies, and each call after it gets one.
    let replies: String = (1..=9)
        .map(|count| {
            let continues = count == 1;

            format!("{{\"parameters\":{{\"count\":{count}}},\"continues\":{continues}}}\0")
        })
        .collect();
    let more = Call::new(Methods::Count).set_more(true);
    let call = Call::new(Methods::Count);

    // Of the four replies to the first three calls, some are received before the hand-over, some
    // after it, and the rest not at all.
    for num_received in 0..=4 {
        for num_before in 0..=num_received {
            let (mut service, client_end) = StdUnixStream::pair().unwrap();
            service.write_all(replies.as_bytes()).unwrap();
            let mut client = Connection::new(Stream::try_from(client_end).unwrap());
            for earlier in [&more, &call, &call] {
                client.send_call(earlier, []).await.unwrap();
            }
            for count in 1..=num_before {
                assert_eq!(received_count(&mut client).await, count);
            }

            let (record, fds) = saved(&client.hand_over().unwrap());
            let handover = Handover::restore(&record, fds).unwrap();
            let mut client = Connection::<Stream>::take_over(handover).unwrap();
            for count in num_before + 1..=num_received {
                assert_eq!(received_count(&mut client).await, count);
            }

            client.send_call(&call, []).await.unwrap();
            let reply = client.call_method::<_, Count, CounterError>(&call, []);
            let (reply, _) = reply.await.unwrap();
            assert_eq!(reply.unwrap().into_parameters().unwrap().count, 6);
            client.send_call(&call, []).await.unwrap();
            let chain = client.chain_call(&call, []).unwrap();
            let chain = chain.append(&call, []).unwrap();
            let replies = chain.send::<Count, CounterError>().await.unwrap();
            let counts: Vec<_> = replies
                .map(|reply| reply.unwrap().0.unwrap().into_parameters().unwrap().count)
                .collect()
                .await;
            assert_eq!(counts, [8, 9]);
        }
    }
}

/// Which of the calls set `more` goes over too: a reply that continues to one that didn't breaks
/// the connection after the hand-over, as it would have before it.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn a_continuing_reply_breaks_the_connection_after_the_hand_over() {
    let (mut service, client_end) = StdUnixStream::pair().unwrap();
    let mut client = Connection::new(Stream::try_from(client_end).unwrap());
    let call = Call::new(Methods::Count);
    client.send_call(&call, []).await.unwrap();
    for reply in [
        r#"{"parameters":{"count":1},"continues":true}"#,
        r#"{"parameters":{"count":2}}"#,
        r#"{"parameters":{"count":3}}"#,
    ] {
        service.write_all(format!("{reply}\0").as_bytes()).unwrap();
    }

    let (record, fds) = saved(&client.hand_over().unwrap());
    let handover = Handover::restore(&record, fds).unwrap();
    let mut client = Connection::<Stream>::take_over(handover).unwrap();
    let result = client
        .call_method::<_, Count, CounterError>(&call, [])
        .await;
    assert!(
        matches!(result, Err(zlink::Error::ProtocolViolation)),
        "{result:?}"
    );
}

/// A connection that received a message that broke the protocol doesn't go over, as the next
/// instance would receive what came after it.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn a_connection_that_broke_the_protocol_doesnt_go_over() {
    let (mut peer, conn_end) = StdUnixStream::pair().unwrap();
    let mut conn = Connection::new(Stream::try_from(conn_end).unwrap());
    // A reply with a member that no vendor added, and a valid one, which the connection reads at
    // once.
    peer.write_all(b"{\"parameters\":{\"count\":1},\"extra\":1}\0{\"parameters\":{\"count\":2}}\0")
        .unwrap();
    let result = conn.receive_reply::<Count, CounterError>().await;
    assert!(matches!(result, Err(zlink::Error::Json(_))), "{result:?}");

    let result = conn.hand_over();
    assert!(
        matches!(result, Err(zlink::Error::ProtocolViolation)),
        "{result:?}"
    );
}

/// A reply larger than the socket buffer, to a client that doesn't read it, is interrupted as the
/// first instance stops, and the next instance writes the rest of it once the client reads: the
/// client gets the reply, and its file descriptor, exactly once.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn a_reply_cut_off_by_the_stop_goes_on_in_the_next_instance() {
    let (server_end, client_end) = StdUnixStream::pair().unwrap();
    let mut client = Connection::new(Stream::try_from(client_end).unwrap());
    // The reply comes with a file descriptor, which a receive that can't tell its call gets only
    // from a connection that receives them.
    client.read_mut().set_receive_fds(true);
    client
        .send_call(&Call::new(Methods::Large), Vec::new())
        .await
        .unwrap();

    // The call raises the stop, so the first instance stops while it waits for the client to read
    // the reply, rather than waiting forever, and hands the connection over with the unwritten part
    // of the reply.
    let stop = Rc::new(Flag::default());
    let listener = ReadyListener::new(Stream::try_from(server_end).unwrap());
    let server = Server::new(listener, CounterService(Counter::new(0, stop.clone())));
    let stopped = timeout(Duration::from_secs(10), server.run_until(stop.raised()));
    let Stopped {
        listener,
        service,
        connections,
        ..
    } = stopped.await.expect("the server didn't stop").unwrap();
    let [conn] = <[_; 1]>::try_from(connections).unwrap();
    let (record, fds) = saved(&conn.hand_over().unwrap());
    let json: serde_json::Value = serde_json::from_slice(&record).unwrap();
    // The file descriptor went with the first bytes of the reply, and the rest of it is unwritten.
    assert_ne!(json["unwritten"], "");
    assert_eq!(json["unwrittenFds"], serde_json::json!([]));

    let conn = Connection::<Stream>::take_over(Handover::restore(&record, fds).unwrap()).unwrap();
    let stop = Rc::new(Flag::default());
    let server = Server::new(
        listener,
        CounterService(Counter::new(service.0.count.get(), stop.clone())),
    )
    .with_connections([conn]);
    let calls = async {
        let (reply, fds) = client.receive_reply::<Text, CounterError>().await.unwrap();
        let text = reply.unwrap().into_parameters().unwrap().text;
        // The reply to the next call comes next.
        client
            .send_call(&Call::new(Methods::Count), Vec::new())
            .await
            .unwrap();
        let count = received_count(&mut client).await;

        (text, fds, count)
    };
    let (stopped, (text, fds, count)) = tokio::join!(server.run_until(stop.raised()), calls);
    stopped.unwrap();
    assert!(text == large_text(), "a text of {} bytes", text.len());
    let [fd] = <[_; 1]>::try_from(fds).unwrap();
    let mut passed = String::new();
    StdUnixStream::from(fd).read_to_string(&mut passed).unwrap();
    assert_eq!(passed, "passed");
    assert_eq!(count, 1);
}

/// A server hands its connections over along with the state of its service, which the service of
/// the next instance resumes from: the count goes on.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn a_service_goes_on_in_the_next_instance() {
    let manager = Manager::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (server_end, client_end) = StdUnixStream::pair().unwrap();
    let mut client = Connection::new(Stream::try_from(client_end).unwrap());

    // The first instance stops once it answered the first call.
    let stop = Rc::new(Flag::default());
    let listener = ReadyListener::new(Stream::try_from(server_end).unwrap());
    let server = Server::new(listener, CounterService(Counter::new(0, stop.clone())));
    let calls = async {
        client
            .send_call(&Call::new(Methods::Count), Vec::new())
            .await
            .unwrap();

        received_count(&mut client).await
    };
    let (stopped, count) = tokio::join!(server.run_until(stop.raised()), calls);
    assert_eq!(count, 1);
    let stored = stopped.unwrap().hand_over(store(&manager)).unwrap();
    assert_eq!(stored.items(), 1);

    let stop = Rc::new(Flag::default());
    let service = CounterService(Counter::new(0, stop.clone()));
    let server = Server::new(bind(dir.path().join("next")).unwrap(), service)
        .take_over(taken_over(&manager));
    let calls = async {
        client
            .send_call(&Call::new(Methods::Count), Vec::new())
            .await
            .unwrap();
        let count = received_count(&mut client).await;
        stop.raise();

        count
    };
    let (stopped, count) = tokio::join!(server.run_until(stop.raised()), calls);
    assert_eq!(count, 2);
    assert_eq!(stopped.unwrap().connections.len(), 1);
}

/// A server whose service can't read the state that the previous instance handed over, such as one
/// of a format of the program's own, starts afresh, and closes the connections that were handed
/// over.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn connections_are_closed_if_their_service_cant_resume() {
    let manager = Manager::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (server_end, client_end) = StdUnixStream::pair().unwrap();
    let mut client = Connection::new(Stream::try_from(client_end).unwrap());
    // The hand-over ends with its scope, so that only the store keeps the socket open.
    {
        let server_end = Connection::new(Stream::try_from(server_end).unwrap());
        let handover = server_end.hand_over().unwrap();
        store(&manager)
            .hand_over(&b"count: 1"[..], [(0, &handover)])
            .unwrap();
    }

    let stop = Rc::new(Flag::default());
    let service = CounterService(Counter::new(0, stop.clone()));
    let server = Server::new(bind(dir.path().join("next")).unwrap(), service)
        .take_over(taken_over(&manager));
    assert!(closed(&mut client).await);
    let stopped = server.run_until(async {}).await.unwrap();
    assert!(stopped.connections.is_empty());
    assert_eq!(stopped.service.0.count.get(), 0);
}

/// The services of the connections of a `MultiServer` go on in the next instance from where they
/// were: each counts the calls on its connection, and all of them the calls on every connection,
/// in the state that they share, which what makes them saves once they saved theirs and are gone,
/// and resumes from before it makes any of them. A call that the first instance read but didn't
/// handle is answered by the next one, from the state that it took over.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn sessions_go_on_in_the_next_instance() {
    let manager = Manager::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first");

    // The first instance stops once it answered three calls: two of the first client, and the
    // first of two that the second client sends at once.
    let shared = Shared::stopping_at(3);
    let server = MultiServer::from_make_service(bind(&path).unwrap(), sessions(&shared));
    let calls = async {
        let mut first = connect(&path).await.unwrap();
        assert_eq!(count(&mut first).await, Calls { calls: 1, total: 1 });
        assert_eq!(count(&mut first).await, Calls { calls: 2, total: 2 });
        let mut second = connect(&path).await.unwrap();
        second
            .enqueue_call(&Call::new(SessionMethods::Count))
            .unwrap();
        second
            .enqueue_call(&Call::new(SessionMethods::Count))
            .unwrap();
        second.flush().await.unwrap();
        assert_eq!(
            received_calls(&mut second).await,
            Calls { calls: 1, total: 3 }
        );

        (first, second)
    };
    let (stopped, (mut first, mut second)) =
        tokio::join!(server.run_until(shared.stop.raised()), calls);
    let stopped = stopped.unwrap();
    let stored = stopped.hand_over(store(&manager)).unwrap();
    assert_eq!(stored.items(), 2);
    assert_eq!(shared.live_as_saved.get(), Some(0));

    let shared = Shared::stopping_at(5);
    let server =
        MultiServer::from_make_service(bind(dir.path().join("next")).unwrap(), sessions(&shared))
            .take_over(taken_over(&manager));
    assert_eq!(shared.made_as_resumed.get(), Some(0));
    assert_eq!(shared.made.get(), 2);
    let calls = async {
        assert_eq!(
            received_calls(&mut second).await,
            Calls { calls: 2, total: 4 }
        );
        assert_eq!(count(&mut first).await, Calls { calls: 3, total: 5 });
    };
    let (stopped, ()) = tokio::join!(server.run_until(shared.stop.raised()), calls);
    assert_eq!(stopped.unwrap().connections.len(), 2);
}

/// A connection whose service saved a state that the next instance can't read is closed, and the
/// others go on. The next version of the sessions here saves no count for a session that had no
/// call, and can't read the 0 that the previous version saved for one.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn a_session_that_cant_resume_is_closed_alone() {
    let manager = Manager::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first");

    // The idle client connects first, so that it's accepted before the call of the other one
    // stops the first instance.
    let shared = Shared::stopping_at(1);
    let server = MultiServer::from_make_service(bind(&path).unwrap(), sessions(&shared));
    let calls = async {
        let idle = connect(&path).await.unwrap();
        let mut calling = connect(&path).await.unwrap();
        assert_eq!(count(&mut calling).await, Calls { calls: 1, total: 1 });

        (idle, calling)
    };
    let (stopped, (mut idle, mut calling)) =
        tokio::join!(server.run_until(shared.stop.raised()), calls);
    let stopped = stopped.unwrap();
    let stored = stopped.hand_over(store(&manager)).unwrap();
    assert_eq!(stored.items(), 2);

    let shared = Shared::stopping_at(2);
    let server = MultiServer::from_make_service(
        bind(dir.path().join("next")).unwrap(),
        non_zero_sessions(&shared),
    )
    .take_over(taken_over(&manager));
    let calls = async {
        assert!(closed(&mut idle).await);
        assert_eq!(count(&mut calling).await, Calls { calls: 2, total: 2 });
    };
    let (stopped, ()) = tokio::join!(server.run_until(shared.stop.raised()), calls);
    assert_eq!(stopped.unwrap().connections.len(), 1);
}

/// A `null` that a service saved is a state like any other, rather than none: the service of the
/// next instance resumes from it, or the connection is closed if it can't read it, as here. The
/// previous version of the sessions here saves no count, `null`, for a session that had no call,
/// which the next one, which counts in a plain number, can't read.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn a_session_saved_as_null_is_closed_if_null_cant_be_read() {
    let manager = Manager::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first");

    // The idle client connects first, so that it's accepted before the call of the other one
    // stops the first instance.
    let shared = Shared::stopping_at(1);
    let server = MultiServer::from_make_service(bind(&path).unwrap(), non_zero_sessions(&shared));
    let calls = async {
        let idle = connect(&path).await.unwrap();
        let mut calling = connect(&path).await.unwrap();
        assert_eq!(count(&mut calling).await, Calls { calls: 1, total: 1 });

        (idle, calling)
    };
    let (stopped, (mut idle, mut calling)) =
        tokio::join!(server.run_until(shared.stop.raised()), calls);
    let stopped = stopped.unwrap();
    let stored = stopped.hand_over(store(&manager)).unwrap();
    assert_eq!(stored.items(), 2);

    let shared = Shared::stopping_at(2);
    let server =
        MultiServer::from_make_service(bind(dir.path().join("next")).unwrap(), sessions(&shared))
            .take_over(taken_over(&manager));
    let calls = async {
        assert!(closed(&mut idle).await);
        assert_eq!(count(&mut calling).await, Calls { calls: 2, total: 2 });
    };
    let (stopped, ()) = tokio::join!(server.run_until(shared.stop.raised()), calls);
    assert_eq!(stopped.unwrap().connections.len(), 1);
}

/// The connections that a program handed over itself, without the state of their services, as
/// [`Connection::hand_over`] does, get services that start afresh, and what makes them doesn't
/// resume from the empty state that the program handed over.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn sessions_handed_over_without_their_state_start_afresh() {
    let manager = Manager::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first");

    let shared = Shared::stopping_at(1);
    let server = MultiServer::from_make_service(bind(&path).unwrap(), sessions(&shared));
    let calls = async {
        let mut client = connect(&path).await.unwrap();
        assert_eq!(count(&mut client).await, Calls { calls: 1, total: 1 });

        client
    };
    let (stopped, mut client) = tokio::join!(server.run_until(shared.stop.raised()), calls);
    // The hand-overs end with their scope, so that only the store keeps the sockets open.
    {
        let handovers: Vec<Handover> = stopped
            .unwrap()
            .connections
            .into_iter()
            .map(|(conn, _)| conn.hand_over().unwrap())
            .collect();
        store(&manager)
            .hand_over(&[][..], (0..).zip(&handovers))
            .unwrap();
    }

    let shared = Shared::stopping_at(1);
    let server =
        MultiServer::from_make_service(bind(dir.path().join("next")).unwrap(), sessions(&shared))
            .take_over(taken_over(&manager));
    assert_eq!(shared.made_as_resumed.get(), None);
    let calls = async { count(&mut client).await };
    let (stopped, calls) = tokio::join!(server.run_until(shared.stop.raised()), calls);
    assert_eq!(calls, Calls { calls: 1, total: 1 });
    assert_eq!(stopped.unwrap().connections.len(), 1);
}

/// A `MultiServer` that can't read the state that its services share, which what made them in the
/// previous instance handed over, doesn't resume from it, and closes all the connections that were
/// handed over, as their services depend on it. Here, the previous instance, of another version of
/// the program, handed nothing over of what the sessions share (`null`), and the next one can't
/// read that as the count of the calls on all the connections.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn sessions_are_closed_if_their_shared_state_cant_be_read() {
    let manager = Manager::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first");

    let shared = Shared::stopping_at(1);
    let server = MultiServer::from_make_service(bind(&path).unwrap(), Unsaved(sessions(&shared)));
    let calls = async {
        let mut client = connect(&path).await.unwrap();
        assert_eq!(count(&mut client).await, Calls { calls: 1, total: 1 });

        client
    };
    let (stopped, mut client) = tokio::join!(server.run_until(shared.stop.raised()), calls);
    let stored = stopped.unwrap().hand_over(store(&manager)).unwrap();
    assert_eq!(stored.items(), 1);

    let shared = Shared::stopping_at(1);
    let server =
        MultiServer::from_make_service(bind(dir.path().join("next")).unwrap(), sessions(&shared))
            .take_over(taken_over(&manager));
    assert_eq!(shared.made_as_resumed.get(), None);
    assert!(closed(&mut client).await);
    let stopped = server.run_until(async {}).await.unwrap();
    assert!(stopped.connections.is_empty());
}

/// A closure that makes the sessions, wrapped in `Unsaved`, hands nothing over: the sessions go on
/// in the next instance from their own state, while what they share starts afresh.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn sessions_of_a_maker_that_hands_nothing_over_go_on() {
    let manager = Manager::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first");

    let shared = Shared::stopping_at(2);
    let make_service = {
        let shared = shared.clone();
        Unsaved(move |_: &mut _| SessionService(Session::new(shared.clone())))
    };
    let server = MultiServer::from_make_service(bind(&path).unwrap(), make_service);
    let calls = async {
        let mut client = connect(&path).await.unwrap();
        assert_eq!(count(&mut client).await, Calls { calls: 1, total: 1 });
        assert_eq!(count(&mut client).await, Calls { calls: 2, total: 2 });

        client
    };
    let (stopped, mut client) = tokio::join!(server.run_until(shared.stop.raised()), calls);
    let stored = stopped.unwrap().hand_over(store(&manager)).unwrap();
    assert_eq!(stored.items(), 1);

    let shared = Shared::stopping_at(1);
    let make_service = {
        let shared = shared.clone();
        Unsaved(move |_: &mut _| SessionService(Session::new(shared.clone())))
    };
    let server =
        MultiServer::from_make_service(bind(dir.path().join("next")).unwrap(), make_service)
            .take_over(taken_over(&manager));
    let calls = async { count(&mut client).await };
    let (stopped, calls) = tokio::join!(server.run_until(shared.stop.raised()), calls);
    assert_eq!(calls, Calls { calls: 3, total: 1 });
    assert_eq!(stopped.unwrap().connections.len(), 1);
}

/// What's wrapped in `Unsaved` can't read the state that what made the sessions in the previous
/// instance handed over, as all that it reads is `null`, its own state, `()`, in JSON: all the
/// connections that were handed over are closed, as they are the other way around (see
/// `sessions_are_closed_if_their_shared_state_cant_be_read`).
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn sessions_are_closed_if_a_maker_that_hands_nothing_over_takes_a_state_over() {
    let manager = Manager::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first");

    let shared = Shared::stopping_at(1);
    let server = MultiServer::from_make_service(bind(&path).unwrap(), sessions(&shared));
    let calls = async {
        let mut client = connect(&path).await.unwrap();
        assert_eq!(count(&mut client).await, Calls { calls: 1, total: 1 });

        client
    };
    let (stopped, mut client) = tokio::join!(server.run_until(shared.stop.raised()), calls);
    let stored = stopped.unwrap().hand_over(store(&manager)).unwrap();
    assert_eq!(stored.items(), 1);

    let shared = Shared::stopping_at(1);
    let server = MultiServer::from_make_service(
        bind(dir.path().join("next")).unwrap(),
        Unsaved(sessions(&shared)),
    )
    .take_over(taken_over(&manager));
    assert!(closed(&mut client).await);
    let stopped = server.run_until(async {}).await.unwrap();
    assert!(stopped.connections.is_empty());
}

/// What makes the sessions, where it replaces `Unsaved` in the next version of the program, reads
/// the `null` that `Unsaved` handed over with an `Option` as its state, as no count of the calls on
/// all the connections: the sessions go on in the next instance from their own state, while what
/// they share starts afresh.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn sessions_go_on_if_a_maker_that_replaces_unsaved_reads_its_null() {
    let manager = Manager::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first");

    let shared = Shared::stopping_at(2);
    let server = MultiServer::from_make_service(bind(&path).unwrap(), Unsaved(sessions(&shared)));
    let calls = async {
        let mut client = connect(&path).await.unwrap();
        assert_eq!(count(&mut client).await, Calls { calls: 1, total: 1 });
        assert_eq!(count(&mut client).await, Calls { calls: 2, total: 2 });

        client
    };
    let (stopped, mut client) = tokio::join!(server.run_until(shared.stop.raised()), calls);
    let stored = stopped.unwrap().hand_over(store(&manager)).unwrap();
    assert_eq!(stored.items(), 1);

    let shared = Shared::stopping_at(1);
    let server = MultiServer::from_make_service(
        bind(dir.path().join("next")).unwrap(),
        AfterUnsaved(sessions(&shared)),
    )
    .take_over(taken_over(&manager));
    assert_eq!(shared.made_as_resumed.get(), None);
    let calls = async { count(&mut client).await };
    let (stopped, calls) = tokio::join!(server.run_until(shared.stop.raised()), calls);
    assert_eq!(calls, Calls { calls: 3, total: 1 });
    assert_eq!(stopped.unwrap().connections.len(), 1);
}

/// A `MultiServer` sets each connection that it takes over up before it makes the service of the
/// connection, as it does one that it accepts: the connection of a service that takes file
/// descriptors receives them by then.
#[test_log::test(tokio::test(flavor = "current_thread"))]
async fn sessions_taken_over_are_set_up_before_their_services_are_made() {
    let manager = Manager::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (server_end, _client_end) = StdUnixStream::pair().unwrap();
    // The hand-over ends with its scope, so that only the store keeps the socket open.
    {
        let conn = Connection::new(Stream::try_from(server_end).unwrap());
        let handovers = [conn.hand_over().unwrap()];
        store(&manager)
            .hand_over(&[][..], (0..).zip(&handovers))
            .unwrap();
    }

    let receives_fds = Rc::new(Cell::new(None));
    let make_service = {
        let receives_fds = receives_fds.clone();
        Unsaved(move |conn: &mut Connection<Stream>| {
            receives_fds.set(Some(conn.read().receives_fds()));

            CounterService(Counter::new(0, Rc::default()))
        })
    };
    let _server =
        MultiServer::from_make_service(bind(dir.path().join("next")).unwrap(), make_service)
            .take_over(taken_over(&manager));
    assert_eq!(receives_fds.get(), Some(true));
}

/// A connection on a local zruntime runtime is taken over on the local runtime of the thread that
/// takes it over, where it goes on.
#[cfg(feature = "zruntime")]
#[test]
fn a_connection_on_a_local_runtime_goes_on() {
    type LocalStream = zlink::zruntime::unix::Stream<zruntime::Local>;

    zruntime::LocalRuntime::new().unwrap().block_on(async {
        let (server_end, client_end) = StdUnixStream::pair().unwrap();
        let mut client = Connection::new(LocalStream::try_from(client_end).unwrap());
        let server = Connection::new(LocalStream::try_from(server_end).unwrap());
        client
            .send_call(&Call::new(Methods::Count), Vec::new())
            .await
            .unwrap();

        let handover = server.hand_over().unwrap();
        let mut server = Connection::<LocalStream>::take_over(handover).unwrap();
        let (call, _) = server.receive_call::<Methods>().await.unwrap();
        assert!(matches!(call.method(), Methods::Count));
    });
}

/// The count that the next reply on `client` gives.
async fn received_count(client: &mut Connection<Stream>) -> u32 {
    let (reply, _) = client.receive_reply::<Count, CounterError>().await.unwrap();

    reply.unwrap().into_parameters().unwrap().count
}

/// What the reply to a call of `count` on `client` counts.
async fn count(client: &mut Connection<Stream>) -> Calls {
    client
        .send_call(&Call::new(SessionMethods::Count), Vec::new())
        .await
        .unwrap();

    received_calls(client).await
}

/// What the next reply on `client` counts.
async fn received_calls(client: &mut Connection<Stream>) -> Calls {
    let (reply, _) = client.receive_reply::<Calls, CounterError>().await.unwrap();

    reply.unwrap().into_parameters().unwrap()
}

/// Whether the service closed the connection of `client`, rather than reply.
async fn closed(client: &mut Connection<Stream>) -> bool {
    let received = client.receive_reply::<Calls, CounterError>();

    timeout(Duration::from_secs(10), received)
        .await
        .expect("the connection wasn't closed")
        .is_err()
}

/// What the next instance takes over from the previous one, out of the store of `manager`.
fn taken_over(manager: &Manager) -> Option<Restored> {
    let mut passed = manager.passed().unwrap();

    store(manager).take_over(&mut passed).unwrap()
}

/// The record of `handover`, and duplicates of its file descriptors, as zoter saves them.
fn saved(handover: &Handover) -> (Vec<u8>, Vec<OwnedFd>) {
    let mut record = vec![0; handover.saved_len().unwrap()];
    handover.save(&mut record).unwrap();
    let fds = handover
        .fds()
        .iter()
        .map(|fd| fd.try_clone_to_owned().unwrap())
        .collect();

    (record, fds)
}

/// A text larger than the buffer of a socket.
fn large_text() -> String {
    "x".repeat(4 << 20)
}

/// A store of the manager, under the key that the instances hand over under.
fn store(manager: &Manager) -> Store {
    testing::store(manager.notify_socket(), "counter", manager.store_max()).unwrap()
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "method")]
enum Methods {
    #[serde(rename = "org.example.counter.Count")]
    Count,
    #[serde(rename = "org.example.counter.Read")]
    Read,
    #[serde(rename = "org.example.counter.Large")]
    Large,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, introspect::Type)]
struct Count {
    count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, CustomType)]
struct Text {
    text: String,
}

#[derive(Debug, Clone, PartialEq, zlink::ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.example.counter")]
enum CounterError {
    NoFd,
}

/// The service of the `Counter` interface.
#[derive(zlink::Service)]
#[zlink(
    vendor = "zlink tests",
    product = "counter",
    version = "1",
    url = "https://example.invalid/"
)]
struct CounterService(Counter);

/// Counts the calls to `count`, reads the contents of the file descriptor passed to `read`, and
/// answers `large` with a large text and a file descriptor. It raises `stop` as it answers its
/// first call to `count`, and calls to `large`.
struct Counter {
    count: Cell<u32>,
    stop: Rc<Flag>,
}

impl Counter {
    fn new(count: u32, stop: Rc<Flag>) -> Self {
        Self {
            count: Cell::new(count),
            stop,
        }
    }
}

#[zlink::interface(interface = "org.example.counter")]
impl Counter {
    async fn count(&self) -> Count {
        let count = self.count.get() + 1;
        self.count.set(count);
        if count == 1 {
            self.stop.raise();
        }

        Count { count }
    }

    async fn read(&self, #[zlink(fds)] fds: Vec<OwnedFd>) -> Result<Text, CounterError> {
        let fd = fds.into_iter().next().ok_or(CounterError::NoFd)?;
        let mut text = String::new();
        StdUnixStream::from(fd).read_to_string(&mut text).unwrap();

        Ok(Text { text })
    }

    /// A text larger than the buffer of a socket, with a file descriptor to read `passed` from.
    #[zlink(return_fds)]
    async fn large(&self) -> (Text, Vec<OwnedFd>) {
        self.stop.raise();
        let (read, mut write) = StdUnixStream::pair().unwrap();
        write.write_all(b"passed").unwrap();

        (Text { text: large_text() }, vec![read.into()])
    }
}

/// The count of a counter goes over to the next instance of the program.
impl Resume for CounterService {
    type State = u32;

    fn save(self) -> u32 {
        self.0.count.get()
    }

    fn resume(&mut self, count: u32) {
        self.0.count.set(count);
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "method")]
enum SessionMethods {
    #[serde(rename = "org.example.session.Count")]
    Count,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, CustomType)]
struct Calls {
    /// The calls on the connection.
    calls: u64,
    /// The calls on all the connections.
    total: u64,
}

/// The service of each connection of a `MultiServer`, which saves the calls on its connection.
#[derive(zlink::Service)]
struct SessionService(Session);

impl Resume for SessionService {
    type State = u64;

    fn save(self) -> u64 {
        self.0.calls
    }

    fn resume(&mut self, calls: u64) {
        self.0.calls = calls;
    }
}

/// The service of each connection of another version, which saves no count, `null`, for a session
/// that had no call, and can't read the 0 that `SessionService` saves for one.
#[derive(zlink::Service)]
struct NonZeroSessionService(Session);

impl Resume for NonZeroSessionService {
    type State = Option<NonZeroU64>;

    fn save(self) -> Option<NonZeroU64> {
        NonZeroU64::new(self.0.calls)
    }

    fn resume(&mut self, calls: Option<NonZeroU64>) {
        self.0.calls = calls.map_or(0, NonZeroU64::get);
    }
}

/// What makes a `SessionService` for each connection, with `shared`.
fn sessions(shared: &Rc<Shared>) -> Sessions<SessionService> {
    Sessions {
        shared: shared.clone(),
        service: SessionService,
    }
}

/// What makes a `NonZeroSessionService` for each connection, with `shared`.
fn non_zero_sessions(shared: &Rc<Shared>) -> Sessions<NonZeroSessionService> {
    Sessions {
        shared: shared.clone(),
        service: NonZeroSessionService,
    }
}

/// What makes the service of each connection of a `MultiServer`, with what the sessions share, in
/// which it counts the sessions that it made, and which it hands over: the calls on all the
/// connections.
struct Sessions<Svc> {
    shared: Rc<Shared>,
    service: fn(Session) -> Svc,
}

impl<Sock, Svc> MakeService<Sock> for Sessions<Svc>
where
    Sock: Socket,
    Svc: Service<Sock>,
{
    type Service = Svc;

    fn make_service(&mut self, _: &mut Connection<Sock>) -> Svc {
        self.shared.made.set(self.shared.made.get() + 1);

        (self.service)(Session::new(self.shared.clone()))
    }
}

impl<Svc> Resume for Sessions<Svc> {
    type State = u64;

    fn save(self) -> u64 {
        let shared = &self.shared;
        shared.live_as_saved.set(Some(shared.live.get()));

        shared.total.get()
    }

    fn resume(&mut self, total: u64) {
        let shared = &self.shared;
        shared.made_as_resumed.set(Some(shared.made.get()));
        shared.total.set(total);
    }
}

/// What makes the services as what it wraps does, in a version of the program that follows one
/// where `Unsaved` wrapped what made them: it reads the `null` that `Unsaved` handed over as no
/// state.
struct AfterUnsaved<Make>(Make);

impl<Sock, Make> MakeService<Sock> for AfterUnsaved<Make>
where
    Sock: Socket,
    Make: MakeService<Sock>,
{
    type Service = Make::Service;

    fn make_service(&mut self, conn: &mut Connection<Sock>) -> Make::Service {
        self.0.make_service(conn)
    }
}

impl<Make> Resume for AfterUnsaved<Make>
where
    Make: Resume,
{
    type State = Option<Make::State>;

    fn save(self) -> Option<Make::State> {
        Some(self.0.save())
    }

    fn resume(&mut self, state: Option<Make::State>) {
        if let Some(state) = state {
            self.0.resume(state);
        }
    }
}

/// Counts the calls on its connection, and on all the connections in what the sessions share.
struct Session {
    calls: u64,
    shared: Rc<Shared>,
}

impl Session {
    fn new(shared: Rc<Shared>) -> Self {
        shared.live.set(shared.live.get() + 1);

        Self { calls: 0, shared }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.live.set(self.shared.live.get() - 1);
    }
}

#[zlink::interface(interface = "org.example.session")]
impl Session {
    async fn count(&mut self) -> Calls {
        self.calls += 1;
        let total = self.shared.total.get() + 1;
        self.shared.total.set(total);
        if total == self.shared.stop_at {
            self.shared.stop.raise();
        }

        Calls {
            calls: self.calls,
            total,
        }
    }
}

/// What the sessions of all the connections share.
struct Shared {
    /// The calls on all the connections.
    total: Cell<u64>,
    /// Raised once the calls on all the connections come to `stop_at`.
    stop: Flag,
    stop_at: u64,
    /// The sessions that `Sessions` made.
    made: Cell<usize>,
    /// The sessions that `Sessions` had made as it resumed, if it did.
    made_as_resumed: Cell<Option<usize>>,
    /// The sessions that are alive.
    live: Cell<usize>,
    /// The sessions that were alive as `Sessions` saved, if it did.
    live_as_saved: Cell<Option<usize>>,
}

impl Shared {
    fn stopping_at(stop_at: u64) -> Rc<Self> {
        Rc::new(Self {
            total: Cell::new(0),
            stop: Flag::default(),
            stop_at,
            made: Cell::new(0),
            made_as_resumed: Cell::new(None),
            live: Cell::new(0),
            live_as_saved: Cell::new(None),
        })
    }
}

/// A flag that futures can wait to be raised.
#[derive(Debug, Default)]
struct Flag {
    raised: Cell<bool>,
    waker: RefCell<Option<Waker>>,
}

impl Flag {
    fn raise(&self) {
        self.raised.set(true);
        if let Some(waker) = self.waker.take() {
            waker.wake();
        }
    }

    async fn raised(&self) {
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
