use alloc::{collections::VecDeque, rc::Rc, sync::Arc, task::Wake};
use core::{
    cell::{Cell, RefCell},
    future::{Future, poll_fn},
    pin::{Pin, pin},
    sync::atomic::{AtomicUsize, Ordering},
    task::{Context, Poll, Waker},
};
#[cfg(feature = "std")]
use std::{io::ErrorKind, os::unix::net::UnixStream};

use serde::Deserialize;

use super::*;
#[cfg(all(feature = "std", any(target_os = "linux", target_os = "android")))]
use crate::test_utils::polling::poll_while_woken;
use crate::{
    Call, ReadyListener, Service,
    connection::{PeerInfo, socket::ReadHalf},
    service::{HandleResult, Infallible},
    test_utils::mock_socket::MockSocket,
};
#[cfg(feature = "std")]
use crate::{
    connection::{SMALL_BUFFER_SIZE, Uid},
    test_utils::fds::{fd, file},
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
    assert_eq!(write.written_data(), b"{}\0");
}

#[tokio::test]
async fn refused_upgrade_is_not_handed_over() {
    let reads: [&[u8]; 2] = [
        // An error reply refuses the upgrade.
        b"{\"method\":\"org.example.Refuse\",\"upgrade\":true}\0",
        // The connection is still served after the above. A call that doesn't ask for an
        // upgrade doesn't get one either, even if the service confirms one.
        b"{\"method\":\"org.example.Upgrade\"}\0",
    ];
    let state = serve(&reads, TestService).await;

    let state = state.borrow();
    assert_eq!(state.handled, 2);
    assert!(state.upgraded.is_empty());
}

#[test]
fn oneway_call_gets_no_replies_from_a_stream() {
    // The stream, whose replies never come, is dropped, so the next call is handled.
    let reads: [&[u8]; 1] = [
        b"{\"method\":\"org.example.Stream\",\"oneway\":true}\0{\"method\":\"org.example.Count\"}\0",
    ];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        Vec::new(),
    );
    let calls = Rc::new(Calls::stopping_after(0));
    let server = Server::new(ReadyListener::new(socket), Stopping(calls.clone()));

    // Nothing has to wait, so the server is done in as many polls as it takes, or never.
    let mut run = pin!(server.run());
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..100 {
        if let Poll::Ready(result) = run.as_mut().poll(&mut cx) {
            result.unwrap();
            assert_eq!(calls.handled.get(), 2);
            assert_eq!(calls.counted.get(), 1);

            return;
        }
    }
    panic!("the server didn't get to the call after the oneway one");
}

#[tokio::test]
async fn call_with_conflicting_flags_closes_the_connection() {
    // A call may set at most one of `oneway`, `more` and `upgrade`.
    let reads: [&[u8]; 2] = [
        b"{\"method\":\"org.example.Upgrade\",\"oneway\":true,\"upgrade\":true}\0",
        // Not handled, since the connection is closed.
        b"{\"method\":\"org.example.Upgrade\"}\0",
    ];
    let state = serve(&reads, TestService).await;

    let state = state.borrow();
    assert_eq!(state.handled, 0);
    assert!(state.upgraded.is_empty());
}

#[tokio::test]
async fn call_with_an_invalid_parameter_gets_an_error() {
    // The calls whose parameter is of the wrong type or missing get an error, but for the
    // oneway one, which gets no reply, and the one that asks for more replies gets the error
    // alone. The connection is served on.
    let reads: [&[u8]; 1] = [concat!(
        "{\"method\":\"org.example.Echo\",\"parameters\":{\"name\":1}}\0",
        "{\"method\":\"org.example.Echo\",\"oneway\":true}\0",
        "{\"method\":\"org.example.Echo\",\"more\":true}\0",
        "{\"method\":\"org.example.Echo\",\"parameters\":{\"name\":\"AAAAAAAA\"}}\0",
    )
    .as_bytes()];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        Vec::new(),
    );
    let echoed = Rc::new(Cell::new(0));
    let server = Server::new(ReadyListener::new(socket), Echo(echoed.clone()));
    let all_echoed = poll_fn(|cx| {
        if echoed.get() == 1 {
            return Poll::Ready(());
        }
        cx.waker().wake_by_ref();

        Poll::Pending
    });
    let stopped = server.run_until(all_echoed).await.unwrap();

    let [conn] = <[_; 1]>::try_from(stopped.connections).unwrap();
    let error = concat!(
        "{\"error\":\"org.varlink.service.InvalidParameter\",",
        "\"parameters\":{\"parameter\":\"name\"}}\0",
    );
    let reply = "{\"parameters\":{\"name\":\"AAAAAAAA\"}}\0";
    assert_eq!(
        core::str::from_utf8(conn.write().write_half().written_data()).unwrap(),
        [error, error, reply].concat(),
    );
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

#[tokio::test]
async fn upgrade_answered_by_a_stream_closes_the_connection() {
    let reads: [&[u8]; 2] = [
        b"{\"method\":\"org.example.StreamAndStop\",\"upgrade\":true}\0",
        // Not handled, since the connection is closed.
        b"{\"method\":\"org.example.Count\"}\0",
    ];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        Vec::new(),
    );
    let calls = Rc::new(Calls::stopping_after(0));
    let server = Server::new(ReadyListener::new(socket), Stopping(calls.clone()));
    server.run().await.unwrap();

    assert_eq!(calls.handled.get(), 1);
    // The stream, which raises the stop with its first reply, gave none.
    assert!(!calls.stop.raised.get());
}

#[test]
fn upgraded_connections_are_served_while_handling_calls() {
    // The server only ever waits for the transfer over the upgraded connection and for the
    // `Finish` call, which waits for the transfer in turn. If the client that upgrades its
    // connection reads the reply that confirms it a byte at a time, the server writes the rest of
    // it, and hands the connection over, while it handles the `Finish` call.
    for chunked in [false, true] {
        let start: &[&[u8]] = &[b"{\"method\":\"org.example.Start\",\"upgrade\":true}\0"];
        let finish: &[&[u8]] = &[b"{\"method\":\"org.example.Finish\"}\0"];
        let [mut start, finish] = [start, finish].map(|reads| {
            MockSocket::with_reads(
                reads,
                #[cfg(feature = "std")]
                Vec::new(),
            )
        });
        if chunked {
            start = start.writing_in_chunks(1);
        }
        let transfer = Rc::new(Transfer::default());
        let server = Server::new(
            Sockets(Some([start, finish].into())),
            Transferring(transfer.clone()),
        );

        let mut run = pin!(server.run());
        let mut cx = Context::from_waker(Waker::noop());
        let result = (0..100).find_map(|_| match run.as_mut().poll(&mut cx) {
            Poll::Ready(result) => Some(result),
            Poll::Pending => None,
        });
        assert!(
            matches!(result, Some(Ok(()))),
            "the server stopped serving the upgraded connection, chunked: {chunked}: {result:?}"
        );
        assert!(transfer.done.raised.get(), "chunked: {chunked}");
    }
}

#[test]
fn clients_that_never_read_hold_up_no_other() {
    // One client reads a byte of the reply to its call, or of the first reply of a stream, and no
    // more. Another one makes calls meanwhile, taking its time before each, and the last of them
    // stops the server.
    let count: &[u8] = b"{\"method\":\"org.example.Count\"}\0";
    let stream: &[u8] = b"{\"method\":\"org.example.StreamEndlessly\",\"more\":true}\0";
    for (call, num_streamed) in [(count, 0), (stream, 1)] {
        let [stalling, reading] = [&[call, count][..], &[count; 3]].map(|calls| {
            MockSocket::with_reads(
                calls,
                #[cfg(feature = "std")]
                Vec::new(),
            )
        });
        let sockets = [stalling.stalling_after(1), reading.waiting_before_reads()];
        let calls = Rc::new(Calls::stopping_after(4));
        let server = Server::new(Sockets(Some(sockets.into())), Stopping(calls.clone()));

        let mut run = pin!(server.run_until(calls.stop.raised()));
        let mut cx = Context::from_waker(Waker::noop());
        let stopped = (0..100)
            .find_map(|_| match run.as_mut().poll(&mut cx) {
                Poll::Ready(stopped) => Some(stopped.unwrap()),
                Poll::Pending => None,
            })
            .expect("the server waits for the client that doesn't read");
        // The other client got the replies to all of its calls.
        let replied = stopped
            .connections
            .iter()
            .any(|conn| conn.write().write_half().written_data() == b"{}\0{}\0{}\0");
        assert!(replied, "{:?}", stopped.connections);
        // The server takes no other reply from the stream until the client makes room for the
        // first.
        assert_eq!(calls.streamed.get(), num_streamed);
    }
}

#[tokio::test]
async fn client_that_keeps_calling_holds_up_no_stream() {
    // One client has a thousand calls for the server to handle, and the other one gets one reply of
    // a stream after the other. The server stops after 200 calls.
    let calling: Vec<&[u8]> = vec![b"{\"method\":\"org.example.Count\"}\0"; 1000];
    let streaming: Vec<&[u8]> =
        vec![b"{\"method\":\"org.example.StreamEndlessly\",\"more\":true}\0"];
    let connections = [calling, streaming].map(|reads| {
        Connection::new(MockSocket::with_reads(
            &reads,
            #[cfg(feature = "std")]
            Vec::new(),
        ))
    });
    let calls = Rc::new(Calls::stopping_after(200));
    let server = Server::new(Sockets(None), Stopping(calls.clone())).with_connections(connections);
    server.run_until(calls.stop.raised()).await.unwrap();

    // Calls and replies alternate, once the server has found out that there are replies.
    let num_streamed = calls.streamed.get();
    assert!(
        num_streamed >= 150,
        "{num_streamed} replies during 200 calls"
    );
}

#[test]
fn server_wakes_itself_until_it_has_handled_all_calls() {
    // One client has a thousand calls for the server to handle, and the listener has no connection
    // to accept.
    let calling: Vec<&[u8]> = vec![b"{\"method\":\"org.example.Count\"}\0"; 1000];
    let conn = Connection::new(MockSocket::with_reads(
        &calling,
        #[cfg(feature = "std")]
        Vec::new(),
    ));
    let calls = Rc::new(Calls::stopping_after(0));
    let server = Server::new(Sockets(None), Stopping(calls.clone())).with_connections([conn]);

    // The server lets the other futures of its task run in between, and wakes itself to go on. Once
    // it's done, it waits for the listener without waking itself any more.
    let wakes = Arc::new(Wakes::default());
    let waker = Waker::from(wakes.clone());
    let mut cx = Context::from_waker(&waker);
    let mut run = pin!(server.run());
    for num_polls in 1..1000 {
        assert!(run.as_mut().poll(&mut cx).is_pending());
        if wakes.0.swap(0, Ordering::Relaxed) == 0 {
            assert_eq!(calls.counted.get(), 1000);
            assert!(num_polls > 30, "{num_polls} polls");

            return;
        }
    }
    panic!("the server kept waking itself");
}

// Each read starts with a system call on the sockets of some runtimes, so the server keeps
// those that wait for a call while it accepts other connections and handles the calls on them.
#[tokio::test]
async fn waiting_connections_are_read_from_once() {
    let call: &[u8] = b"{\"method\":\"org.example.Count\"}\0";
    let sockets = [&[][..], &[call; 10], &[]].map(|calls| {
        MockSocket::with_reads(
            calls,
            #[cfg(feature = "std")]
            Vec::new(),
        )
        .staying_open()
    });
    let calls = Rc::new(Calls::stopping_after(10));
    let server = Server::new(Sockets(Some(sockets.into())), Stopping(calls.clone()));
    let stopped = server.run_until(calls.stop.raised()).await.unwrap();

    let num_reads: Vec<_> = stopped
        .connections
        .iter()
        .map(|conn| conn.read().read_half().num_reads())
        .collect();
    assert_eq!(num_reads, [1, 10, 1]);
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
    let [mut conn] = <[_; 1]>::try_from(stopped.connections).unwrap();
    // The call under way got its reply before the server stopped.
    assert_eq!(conn.write().write_half().written_data(), b"{}\0");
    // The limits of the server don't apply to the connection any more.
    assert!(conn.take_usage().is_none());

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
    // The client reads 1 byte of the reply and makes room for more after a while, by which
    // time the stop that the call raised has completed.
    let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Count\"}\0"];
    let socket = MockSocket::with_reads(
        &reads,
        #[cfg(feature = "std")]
        Vec::new(),
    )
    .writing_in_chunks(1);
    let calls = Rc::new(Calls::stopping_after(1));
    let server = Server::new(ReadyListener::new(socket), Stopping(calls.clone()));
    let stopped = server.run_until(calls.stop.raised()).await.unwrap();
    let [mut conn] = <[_; 1]>::try_from(stopped.connections).unwrap();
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

    // The server wrote as much of each reply as it could without waiting, and gave the
    // connections back with the rest.
    let mut connections = stopped.connections;
    assert_eq!(connections.len(), 2);
    for conn in &mut connections {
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
    // The reply that confirms the upgrade goes in full, with the only flush that doesn't have to
    // wait, and the server then stops, closing the upgraded connection, or the client reads 1 byte
    // of it and makes room for more after a while, by which time the stop has completed, and the
    // server closes the connection without handing it over.
    for chunked in [false, true] {
        let reads: [&[u8]; 1] = [b"{\"method\":\"org.example.Upgrade\",\"upgrade\":true}\0"];
        let mut socket = MockSocket::with_reads(
            &reads,
            #[cfg(feature = "std")]
            Vec::new(),
        )
        .waiting_to_flush_again();
        if chunked {
            socket = socket.writing_in_chunks(1);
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
fn clients_that_come_and_go_hold_up_no_other() {
    let count: &[u8] = b"{\"method\":\"org.example.Count\"}\0";
    // A call that the service handles too, but doesn't count.
    let other: &[u8] = b"{\"method\":\"org.example.Stream\",\"oneway\":true}\0";
    let stream: &[u8] = b"{\"method\":\"org.example.StreamAndStop\",\"more\":true}\0";

    // Two clients that keep calling get their turns, and as many of them.
    let served = serve_while_others_come_and_go([vec![count; 1000], vec![other; 1000]], 200);
    let num_accepted = served.num_accepted;
    assert!(num_accepted <= 200, "{num_accepted} connections accepted");
    let num_counted = served.calls.counted.get();
    assert!(
        (90..=110).contains(&num_counted),
        "{num_counted} of 200 calls"
    );

    // So does a client that waits for a streamed reply, which stops the server.
    let num_accepted = serve_while_others_come_and_go([vec![stream]], 0).num_accepted;
    assert!(num_accepted <= 50, "{num_accepted} connections accepted");
}

#[test]
fn listener_with_a_backlog_lets_the_task_run_its_other_futures() {
    // The server always has a call to handle and a streamed reply to send too. It yields after each
    // connection that it accepts, rather than do all of that in one poll, which would keep the
    // other futures of its task from running meanwhile.
    let count: &[u8] = b"{\"method\":\"org.example.Count\"}\0";
    let stream: &[u8] = b"{\"method\":\"org.example.StreamEndlessly\",\"more\":true}\0";
    let served = serve_while_others_come_and_go([vec![count; 1000], vec![stream]], 200);
    let (num_accepted, num_polls) = (served.num_accepted, served.num_polls);
    assert!(num_accepted >= 50, "{num_accepted} connections accepted");
    assert!(
        num_polls > num_accepted,
        "{num_accepted} connections accepted in {num_polls} polls"
    );
}

#[cfg(feature = "std")]
#[test]
fn clients_that_leave_before_they_are_accepted_end_no_server() {
    let calls = Rc::new(Calls::stopping_after(1));
    let listener = FailingAtFirst::to_accept_a_thousand_clients();
    let server = Server::new(listener, Stopping(calls.clone()));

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

#[cfg(feature = "std")]
#[tokio::test]
async fn error_that_is_about_no_connection_ends_the_server() {
    let listener = FailingAtFirst {
        errors: [ErrorKind::ConnectionReset, ErrorKind::OutOfMemory].into(),
        sockets: Sockets(None),
    };
    let server = Server::new(listener, Echo(Rc::new(Cell::new(0))));
    let error = server.run().await.unwrap_err();
    assert!(
        matches!(&error, crate::Error::Io(e) if e.kind() == ErrorKind::OutOfMemory),
        "{error:?}"
    );
}

#[test]
fn endless_streams_let_the_task_run_its_other_futures() {
    // The server always has a reply to send to each of two clients. Their sockets take all of them
    // at once. The server yields now and then, even if the runtime doesn't make it.
    let stream: &[u8] = b"{\"method\":\"org.example.StreamEndlessly\",\"more\":true}\0";
    let connections = [stream; 2].map(|stream| {
        Connection::new(MockSocket::with_reads(
            &[stream],
            #[cfg(feature = "std")]
            Vec::new(),
        ))
    });
    let calls = Rc::new(Calls::stopping_after(0));
    let server = Server::new(Sockets(None), Stopping(calls.clone())).with_connections(connections);

    let mut run = pin!(server.run_until(calls.have_streamed(2000)));
    let mut cx = Context::from_waker(Waker::noop());
    let mut num_polls = 1;
    while run.as_mut().poll(&mut cx).is_pending() {
        num_polls += 1;
    }
    assert!(num_polls >= 10, "2000 replies in {num_polls} polls");
}

#[cfg(feature = "std")]
#[tokio::test]
async fn full_server_with_replies_to_send_closes_further_connections() {
    // The server has room for one client, which has a stream that always has the next reply ready.
    let stream: &[u8] = b"{\"method\":\"org.example.StreamEndlessly\",\"more\":true}\0";
    let [streaming, further] =
        [&[stream][..], &[]].map(|reads| MockSocket::with_reads(reads, Vec::new()).staying_open());
    let calls = Rc::new(Calls::stopping_after(0));
    let mut listener = Sockets(Some([further].into()));
    let given_back = Server::serve(
        &mut listener,
        &mut Stopping(calls.clone()),
        vec![Connection::new(streaming)],
        Limits::with_max_fds(0),
        calls.have_streamed(100),
    )
    .await
    .unwrap();

    // The server serves no other client, but goes on to accept connections, so it closed that of
    // the other client.
    assert!(given_back.is_empty(), "{given_back:?}");
    assert!(listener.0.is_none());
}

#[cfg(feature = "std")]
#[tokio::test]
async fn sockets_sent_before_an_upgrade_stay_open_on_their_way_on_macos() {
    // macOS shuts down a socket that is on its way and open in no process.
    let calls = Rc::new(Calls::stopping_after(0));
    let server = Server::new(
        Sockets::of_an_upgrade_with_a_socket(),
        Stopping(calls.clone()),
    );

    server.run_until(calls.took_over_a_socket()).await.unwrap();
    assert_eq!(Arc::strong_count(&calls.socket), 1);
}

#[cfg(feature = "std")]
#[test]
fn clients_of_one_user_leave_room_for_those_of_others() {
    let calls = Rc::new(Calls::stopping_after(1));
    let mut listener = Users::new(&[1, 1, 1, 1, 1, 1, 2, 2, 3]);
    let mut service = Stopping(calls.clone());
    let mut run = pin!(Server::serve(
        &mut listener,
        &mut service,
        Vec::new(),
        // This has room for six connections.
        Limits::with_max_fds(16),
        calls.stop.raised(),
    ));
    let mut cx = Context::from_waker(Waker::noop());
    let served = (0..1000)
        .find_map(|_| match run.as_mut().poll(&mut cx) {
            Poll::Ready(served) => Some(served.unwrap()),
            Poll::Pending => None,
        })
        .expect("the server refused the only client of the last user");
    let mut users: Vec<_> = served.iter().filter_map(|conn| conn.peer_user()).collect();
    users.sort();
    assert_eq!(users, [1, 1, 1, 1, 2, 3]);
}

#[cfg(feature = "std")]
#[tokio::test]
async fn fds_of_a_call_make_room_for_those_of_the_next_client() {
    let calls = Rc::new(Calls::stopping_after(0));
    Server::serve(
        &mut Sockets(Some(VecDeque::new())),
        &mut Stopping(calls.clone()),
        // All of the calls are there at once.
        (0..3).map(|_| sending_fds()).collect(),
        // Besides the connections, this has room for the file descriptors of a single call.
        Limits::with_max_fds(16),
        core::future::pending(),
    )
    .await
    .unwrap();
    assert_eq!(calls.counted.get(), 3);
}

#[cfg(feature = "std")]
#[test]
fn large_calls_make_room_for_those_of_the_next_client() {
    let calls = Rc::new(Calls::stopping_after(3));
    let mut listener = Sockets(None);
    let mut service = Stopping(calls.clone());
    let mut run = pin!(Server::serve(
        &mut listener,
        &mut service,
        making_large_calls().into(),
        // This has room for a single call.
        Limits::with_max_memory(8 * SMALL_BUFFER_SIZE),
        calls.stop.raised(),
    ));
    let mut cx = Context::from_waker(Waker::noop());
    let stopped = (0..100).any(|_| run.as_mut().poll(&mut cx).is_ready());
    assert!(stopped, "the server handled {} calls", calls.handled.get());
}

#[cfg(feature = "std")]
#[tokio::test]
async fn replies_without_room_are_not_sent_even_in_part() {
    for method in ["Large", "StreamLarge"] {
        let (conn, num_written) = getting_a_large_reply(method);
        Server::serve(
            &mut Sockets(Some(VecDeque::new())),
            &mut Stopping(Rc::new(Calls::stopping_after(0))),
            Vec::from([conn]),
            // This has no room for the reply.
            Limits::with_max_memory(SMALL_BUFFER_SIZE),
            core::future::pending(),
        )
        .await
        .unwrap();
        assert_eq!(num_written.load(Ordering::Relaxed), 0, "{method}");
    }
}

#[cfg(feature = "std")]
#[tokio::test]
async fn fds_that_clients_dont_read_take_the_room_of_connections() {
    let calls = Rc::new(Calls::stopping_after(3));
    let idle = (0..6).map(|_| Connection::new(MockSocket::with_responses(&[]).staying_open()));
    let served = Server::serve(
        &mut Sockets(None),
        &mut Stopping(calls.clone()),
        (0..3).map(|_| never_reading()).chain(idle).collect(),
        // Besides the connections, this has room for the file descriptors of two replies.
        Limits::with_max_fds(32),
        calls.stop.raised(),
    )
    .await
    .unwrap();
    assert_eq!(calls.handled.get(), 3);
    assert_eq!(served.len(), 8);
}

#[cfg(feature = "std")]
#[test]
fn clients_that_leave_fds_unread_hold_up_no_other() {
    // One client never reads the file descriptors that it gets, and the other one takes its time.
    // The third call that the service handles stops the server.
    for (method, num_streamed) in [("Files", 0), ("StreamFiles", 1)] {
        let connections = [
            getting_fds(method).never_read(),
            getting_fds("Files").read_late(),
        ]
        .map(Connection::new);
        let calls = Rc::new(Calls::stopping_after(3));
        let server =
            Server::new(Sockets(None), Stopping(calls.clone())).with_connections(connections);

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
            .map(|conn| conn.write().write_half().written_data())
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
    // Five clients make two calls each. They read their replies late, or never. In the latter case,
    // two replies take up more than a third of the limit.
    for (reads, num_handled) in [(true, 10), (false, 2)] {
        let calls = Rc::new(Calls::stopping_after(0));
        let connections = (0..5).map(|_| {
            let socket = getting_fds("Files");

            Connection::new(if reads {
                socket.read_late()
            } else {
                socket.never_read()
            })
        });
        let mut listener = Sockets(None);
        let mut service = Stopping(calls.clone());
        let mut serving = pin!(Server::serve(
            &mut listener,
            &mut service,
            connections.collect(),
            Limits::with_max_fds(16),
            calls.stop.raised(),
        ));
        assert!(poll_while_woken(serving.as_mut()).is_none());
        assert_eq!(calls.handled.get(), num_handled);

        // The server closed none of the connections.
        calls.stop.raise();
        let served = serving.now_or_never().expect("the server doesn't stop");
        assert_eq!(served.unwrap().len(), 5);
    }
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

// Serves a connection for each of `reads`, while the listener always has another one to accept,
// whose client closed it already, until the service has handled `stop_after` calls or a stream
// stops the server.
fn serve_while_others_come_and_go<const N: usize>(
    reads: [Vec<&[u8]>; N],
    stop_after: usize,
) -> Served {
    let connections = reads.map(|reads| {
        Connection::new(MockSocket::with_reads(
            &reads,
            #[cfg(feature = "std")]
            Vec::new(),
        ))
    });
    let others: VecDeque<_> = (0..1000).map(|_| MockSocket::with_responses(&[])).collect();
    let calls = Rc::new(Calls::stopping_after(stop_after));
    let server =
        Server::new(Sockets(Some(others)), Stopping(calls.clone())).with_connections(connections);

    let mut run = pin!(server.run_until(calls.stop.raised()));
    let mut cx = Context::from_waker(Waker::noop());
    let mut num_polls = 1;
    let stopped = loop {
        match run.as_mut().poll(&mut cx) {
            Poll::Ready(stopped) => break stopped.unwrap(),
            Poll::Pending => num_polls += 1,
        }
    };
    let num_left = stopped.listener.0.map_or(0, |others| others.len());

    Served {
        calls: calls.clone(),
        num_accepted: 1000 - num_left,
        num_polls,
    }
}

// What a server did until it stopped, and in how many polls.
struct Served {
    calls: Rc<Calls>,
    num_accepted: usize,
    num_polls: usize,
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
    ) -> HandleResult<'ser, (), Self::ReplyStream, varlink_service::Error<'ser>, Recording> {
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
    ) -> HandleResult<'ser, (), Self::ReplyStream, varlink_service::Error<'ser>> {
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
    ) -> HandleResult<'ser, (), Self::ReplyStream, varlink_service::Error<'ser>, Transferred> {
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
// was told to, how many replies its endless streams gave, and how many upgraded connections it
// took over. `socket` is the one that it confirms an upgrade with.
#[derive(Debug)]
pub(super) struct Calls {
    pub(super) handled: Cell<usize>,
    pub(super) counted: Cell<usize>,
    pub(super) streamed: Cell<usize>,
    pub(super) taken_over: Cell<usize>,
    stop_after: usize,
    pub(super) stop: Flag,
    #[cfg(feature = "std")]
    pub(super) socket: Arc<UnixStream>,
}

impl Calls {
    pub(super) fn stopping_after(stop_after: usize) -> Self {
        Self {
            handled: Cell::new(0),
            counted: Cell::new(0),
            streamed: Cell::new(0),
            taken_over: Cell::new(0),
            stop_after,
            stop: Flag::default(),
            #[cfg(feature = "std")]
            socket: Arc::new(UnixStream::pair().unwrap().0),
        }
    }

    // Wait until the endless streams gave `num_replies` replies. Only another poll notices that.
    async fn have_streamed(&self, num_replies: usize) {
        poll_fn(|_| {
            if self.streamed.get() < num_replies {
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
        .await
    }

    // Wait until a connection is taken over whose upgrade was confirmed along with the socket. On
    // macOS, the server must still have the socket open then. Elsewhere, it must have closed it.
    #[cfg(feature = "std")]
    pub(super) async fn took_over_a_socket(&self) {
        while self.taken_over.get() == 0 {
            yield_now().await;
        }

        let num_held = if cfg!(target_os = "macos") { 1 } else { 0 };
        assert_eq!(Arc::strong_count(&self.socket), 1 + num_held);
    }
}

// The connection of a client that makes a `Count` call along with five file descriptors, and
// leaves.
#[cfg(feature = "std")]
pub(super) fn sending_fds() -> Connection<MockSocket> {
    let reads: &[&[u8]] = &[b"{\"method\":\"org.example.Count\"}\0"];
    let fds = (0..5).map(|_| fd()).collect();

    Connection::new(MockSocket::with_reads(reads, vec![fds]))
}

// The connections of three clients that make a call each, which takes a buffer of eight times the
// size of a small one. The first client waits for a stream of replies that never come.
#[cfg(feature = "std")]
pub(super) fn making_large_calls() -> [Connection<MockSocket>; 3] {
    ["Stream", "Count", "Count"].map(|method| {
        let call = format!(r#"{{"method":"org.example.{method}","more":true}}"#);
        let read = [call.as_bytes(), &[b' '; 5 * SMALL_BUFFER_SIZE], b"\0"].concat();

        Connection::new(MockSocket::with_reads(&[&read], Vec::new()).staying_open())
    })
}

// The connection of a client that calls `method`, which gives a large reply, and the number of
// bytes written to it. The client makes room for the start of the reply only.
#[cfg(feature = "std")]
pub(super) fn getting_a_large_reply(method: &str) -> (Connection<MockSocket>, Arc<AtomicUsize>) {
    let call = format!("{{\"method\":\"org.example.{method}\",\"more\":true}}\0");
    let socket = MockSocket::with_reads(&[call.as_bytes()], Vec::new())
        .staying_open()
        .stalling_after(100);
    let num_written = socket.num_written();

    (Connection::new(socket), num_written)
}

// The socket of a client that calls `method`, whose replies come with file descriptors, and then
// `Count`.
#[cfg(feature = "std")]
pub(super) fn getting_fds(method: &str) -> MockSocket {
    let calls = [method, "Count"]
        .map(|method| format!("{{\"method\":\"org.example.{method}\",\"more\":true}}\0"));
    let reads = calls.each_ref().map(|call| call.as_bytes());

    MockSocket::with_reads(&reads, Vec::new()).staying_open()
}

// The connection of a client that makes a `Files` call and never reads the reply.
#[cfg(feature = "std")]
pub(super) fn never_reading() -> Connection<MockSocket> {
    let reads: &[&[u8]] = &[b"{\"method\":\"org.example.Files\"}\0"];
    let socket = MockSocket::with_reads(reads, Vec::new())
        .staying_open()
        .stalling_after(0);

    Connection::new(socket)
}

// Counts the calls that it handles, replies with three file descriptors or a large text, streams
// replies that never come, a single one that raises the stop or has that text, or one after the
// other without end, and parks the upgraded connections. It closes the file descriptors that come
// with the calls. It confirms the upgrade of `UpgradeWithSocket` along with its socket.
#[derive(Debug)]
pub(super) struct Stopping(pub(super) Rc<Calls>);

#[derive(Debug, Deserialize)]
#[serde(tag = "method")]
pub(super) enum StoppingMethod {
    #[serde(rename = "org.example.Count")]
    Count,
    #[cfg(feature = "std")]
    #[serde(rename = "org.example.Files")]
    Files,
    #[cfg(feature = "std")]
    #[serde(rename = "org.example.Large")]
    Large,
    #[serde(rename = "org.example.Stream")]
    Stream,
    #[serde(rename = "org.example.StreamAndStop")]
    StreamAndStop,
    #[serde(rename = "org.example.StreamEndlessly")]
    StreamEndlessly,
    #[cfg(feature = "std")]
    #[serde(rename = "org.example.StreamFiles")]
    StreamFiles,
    #[cfg(feature = "std")]
    #[serde(rename = "org.example.StreamLarge")]
    StreamLarge,
    #[serde(rename = "org.example.Upgrade")]
    Upgrade,
    #[cfg(feature = "std")]
    #[serde(rename = "org.example.UpgradeWithSocket")]
    UpgradeWithSocket,
}

impl Service<MockSocket> for Stopping {
    #[cfg(feature = "std")]
    const RECEIVES_FDS: bool = true;

    type MethodCall<'de> = StoppingMethod;
    type ReplyParams<'ser>
        = String
    where
        Self: 'ser;
    type ReplyStreamParams = String;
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
    ) -> HandleResult<'ser, String, Self::ReplyStream, varlink_service::Error<'ser>, Parked> {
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
            #[cfg(feature = "std")]
            StoppingMethod::Files => {
                let files = (0..3).map(|_| file().into()).collect();

                return (MethodReply::Single(None), files);
            }
            #[cfg(feature = "std")]
            StoppingMethod::Large => MethodReply::Single(Some(large_text())),
            StoppingMethod::Stream => MethodReply::Multi(Replies::None),
            StoppingMethod::StreamAndStop => MethodReply::Multi(Replies::Stop(calls.clone())),
            StoppingMethod::StreamEndlessly => MethodReply::Multi(Replies::Endless(calls.clone())),
            #[cfg(feature = "std")]
            StoppingMethod::StreamFiles => MethodReply::Multi(Replies::Files(calls.clone())),
            #[cfg(feature = "std")]
            StoppingMethod::StreamLarge => MethodReply::Multi(Replies::Large),
            StoppingMethod::Upgrade => MethodReply::Upgrade(None, Parked(calls.clone())),
            #[cfg(feature = "std")]
            StoppingMethod::UpgradeWithSocket => {
                let reply = MethodReply::Upgrade(None, Parked(calls.clone()));

                return (reply, Vec::from([calls.socket.clone().into()]));
            }
        };

        #[cfg(feature = "std")]
        return (reply, Vec::new());
        #[cfg(not(feature = "std"))]
        return reply;
    }
}

// The replies that a call of `Stopping` streams.
#[derive(Debug)]
pub(super) enum Replies {
    // None, ever.
    None,
    // A single one, which raises the stop of the calls as it comes, and then none, ever.
    Stop(Rc<Calls>),
    // One whenever the stream is polled, which the calls count.
    Endless(Rc<Calls>),
    // The same, and each of them comes with a file.
    #[cfg(feature = "std")]
    Files(Rc<Calls>),
    // A single one with a large text, and then none, ever.
    #[cfg(feature = "std")]
    Large,
}

impl futures_util::Stream for Replies {
    type Item = ReplyStreamItem<String, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        #[cfg(feature = "std")]
        let mut fds = Vec::new();
        let text = match &*self {
            Self::None => return Poll::Pending,
            Self::Stop(calls) => {
                calls.stop.raise();
                *self = Self::None;

                None
            }
            Self::Endless(calls) => {
                calls.streamed.set(calls.streamed.get() + 1);

                None
            }
            #[cfg(feature = "std")]
            Self::Files(calls) => {
                calls.streamed.set(calls.streamed.get() + 1);
                fds.push(file().into());

                None
            }
            #[cfg(feature = "std")]
            Self::Large => {
                *self = Self::None;

                Some(large_text())
            }
        };
        let reply = Ok(Reply::new(text).set_continues(Some(true)));

        #[cfg(feature = "std")]
        return Poll::Ready(Some((reply, fds)));
        #[cfg(not(feature = "std"))]
        return Poll::Ready(Some(reply));
    }
}

// A text that a small buffer has no room for.
#[cfg(feature = "std")]
fn large_text() -> String {
    "a".repeat(SMALL_BUFFER_SIZE)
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

// Counts how many times it's woken.
#[derive(Debug, Default)]
pub(super) struct Wakes(pub(super) AtomicUsize);

impl Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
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
    ) -> HandleResult<'ser, Echoed<'ser>, Self::ReplyStream, varlink_service::Error<'ser>, ()> {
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

// Hands out its sockets, one connection after the other, and then reports its closure.
#[derive(Debug)]
pub(super) struct Sockets(pub(super) Option<VecDeque<MockSocket>>);

#[cfg(feature = "std")]
impl Sockets {
    // The socket of a client that calls `UpgradeWithSocket` and stays connected.
    pub(super) fn of_an_upgrade_with_a_socket() -> Self {
        let read: &[u8] = b"{\"method\":\"org.example.UpgradeWithSocket\",\"upgrade\":true}\0";
        let socket = MockSocket::with_reads(&[read], Vec::new()).staying_open();

        Self(Some([socket].into()))
    }
}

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

// Hands out the connections of clients of some users, along with the credentials of the clients.
#[cfg(feature = "std")]
#[derive(Debug)]
pub(super) struct Users(Sockets);

#[cfg(feature = "std")]
impl Users {
    // One client for each of `users`. All of them stay connected. The last one makes a `Count`
    // call, and the others do nothing.
    pub(super) fn new(users: &[u32]) -> Self {
        let mut reads: &[&[u8]] = &[b"{\"method\":\"org.example.Count\"}\0"];
        let mut sockets = VecDeque::new();
        for user in users.iter().rev() {
            let socket = MockSocket::with_reads(reads, Vec::new())
                .with_peer_uid(Uid::from_raw(*user))
                .staying_open();
            sockets.push_front(socket);
            reads = &[];
        }

        Self(Sockets(Some(sockets)))
    }
}

#[cfg(feature = "std")]
impl listener::Listener for Users {
    type Socket = MockSocket;

    async fn accept(&mut self) -> crate::Result<Option<Connection<MockSocket>>> {
        let mut conn = self.0.accept().await?;
        if let Some(conn) = &mut conn {
            conn.peer_credentials().await?;
        }

        Ok(conn)
    }
}

// Fails with each of its errors first. After that, it hands out its sockets.
#[cfg(feature = "std")]
#[derive(Debug)]
pub(super) struct FailingAtFirst {
    errors: VecDeque<ErrorKind>,
    sockets: Sockets,
}

#[cfg(feature = "std")]
impl FailingAtFirst {
    // A thousand clients leave before they're accepted. The one that comes after them makes a
    // `Count` call.
    pub(super) fn to_accept_a_thousand_clients() -> Self {
        let kinds = [
            ErrorKind::ConnectionAborted,
            ErrorKind::ConnectionRefused,
            ErrorKind::ConnectionReset,
        ];
        let read: &[u8] = b"{\"method\":\"org.example.Count\"}\0";
        let socket = MockSocket::with_reads(&[read], Vec::new());

        Self {
            errors: kinds.into_iter().cycle().take(1000).collect(),
            sockets: Sockets(Some([socket].into())),
        }
    }
}

#[cfg(feature = "std")]
impl listener::Listener for FailingAtFirst {
    type Socket = MockSocket;

    async fn accept(&mut self) -> crate::Result<Option<Connection<MockSocket>>> {
        match self.errors.pop_front() {
            Some(kind) => Err(std::io::Error::from(kind).into()),
            None => self.sockets.accept().await,
        }
    }
}
