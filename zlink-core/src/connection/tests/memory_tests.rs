//! Unit tests for the memory that the messages of the connections of a server can take up.

#![cfg(test)]

use alloc::vec::Vec;

#[cfg(feature = "std")]
use crate::Reply;
#[cfg(all(feature = "handover", target_os = "linux"))]
use crate::connection::{ReadConnection, Socket};
use crate::{
    connection::{Connection, Limits, MAX_CALL_SIZE, SMALL_BUFFER_SIZE},
    test_utils::mock_socket::MockSocket,
};
use futures_util::FutureExt;
use serde::Deserialize;

/// A server receives no larger ones. Other connections do, such as those of clients that receive
/// replies.
#[tokio::test]
async fn method_calls_can_take_up_16_mib() {
    for (size, fits) in [(MAX_CALL_SIZE, true), (MAX_CALL_SIZE + 1, false)] {
        let mut conn = sending(&[&call(0, size)]);
        conn.read_mut().fill().await.unwrap();

        let mut conn = sending(&[&call(0, size)]);
        conn.set_usage(Limits::new().new_usage(None));
        match conn.read_mut().fill().await {
            Ok(()) => assert!(fits),
            Err(crate::Error::BufferOverflow) => assert!(!fits),
            Err(e) => panic!("unexpected error: {e:?}"),
        }
    }
}

/// A server doesn't receive a larger call either if the connection read some or all of it before
/// the server got the connection. It doesn't wait for the rest of such a call.
#[test]
fn method_calls_that_were_read_before_can_take_up_16_mib() {
    let call = call(0, MAX_CALL_SIZE + 10);
    for num_read in [MAX_CALL_SIZE + 5, call.len()] {
        let mut conn = sending(&[&call[..num_read]]);
        let filled = conn.read_mut().fill().now_or_never();
        assert_eq!(filled.is_some(), num_read == call.len());

        conn.set_usage(Limits::new().new_usage(None));
        let received = conn.receive_call::<TestMethod>().now_or_never();
        assert!(
            matches!(received, Some(Err(crate::Error::BufferOverflow))),
            "{received:?}"
        );
    }
}

/// The buffer shrinks as the service is done with a large call. The calls that came along with it
/// are still received, also if one of them is incomplete.
#[tokio::test]
async fn calls_after_a_large_one_outlive_it() {
    // All of the calls take up 60 units, so they need a buffer of 64.
    let sizes: Vec<_> = [40, 1, 1, 10, 1, 7].map(|size| size * UNIT).into();
    let calls: Vec<_> = (0..)
        .zip(&sizes)
        .flat_map(|(i, size)| call(i, *size))
        .collect();
    let (first, last) = calls.split_at(calls.len() - 10);
    let mut conn = sending(&[first, last]);
    #[cfg(feature = "std")]
    let mut limits = Limits::with_max_memory(100 * UNIT);
    #[cfg(not(feature = "std"))]
    let mut limits = Limits::new();
    conn.set_usage(limits.new_usage(None));

    #[cfg(feature = "std")]
    let mut memory = Vec::new();
    for i in 0..sizes.len() {
        let call = conn.receive_call::<TestMethod>().await.unwrap();
        #[cfg(feature = "std")]
        let (call, _) = call;
        assert_eq!(*call.method(), TestMethod::Test { value: i });
        conn.read_mut().shrink_buffer();
        #[cfg(feature = "std")]
        memory.push(100 - limits.room_for_messages() / UNIT);
    }
    // The buffer shrinks once what's left fits one that is half as large.
    #[cfg(feature = "std")]
    assert_eq!(memory, [32, 32, 32, 8, 8, 0]);
}

/// A call takes up memory from when the server starts to receive it until the service is done with
/// it. That's the size of the buffer, which is twice as large as the call at most.
#[cfg(feature = "std")]
#[tokio::test]
async fn calls_take_up_memory_until_the_service_is_done_with_them() {
    let mut limits = Limits::with_max_memory(100 * UNIT);
    let call = call(0, 20 * UNIT);
    let (start, rest) = call.split_at(10 * UNIT);
    let mut conn = sending(&[start, rest]);
    conn.set_usage(limits.new_usage(None));

    // The connection lets others run after it read the start of the call.
    assert!(conn.read_mut().fill().now_or_never().is_none());
    assert_eq!(limits.room_for_messages(), 84 * UNIT);
    conn.receive_call::<TestMethod>().await.unwrap();
    assert_eq!(limits.room_for_messages(), 68 * UNIT);
    conn.read_mut().shrink_buffer();
    assert_eq!(limits.room_for_messages(), 100 * UNIT);
}

/// Clients can't have a server hold more than the limit with calls that they don't finish. Small
/// calls are received all the same.
#[cfg(feature = "std")]
#[tokio::test]
async fn unfinished_calls_go_over_the_limit() {
    let mut limits = Limits::with_max_memory(100 * UNIT);
    let unfinished = &call(0, 40 * UNIT)[..30 * UNIT];
    let mut conns = Vec::new();
    for fits in [true, true, true, false] {
        let mut conn =
            Connection::new(MockSocket::with_reads(&[unfinished], vec![]).staying_open());
        conn.set_usage(limits.new_usage(None));
        let filled = conn.read_mut().fill().now_or_never();
        if fits {
            assert!(filled.is_none(), "{filled:?}");
        } else {
            assert!(
                matches!(filled, Some(Err(crate::Error::BufferOverflow))),
                "{filled:?}"
            );
        }
        conns.push(conn);
    }

    let mut conn = sending(&[&call(1, SMALL_BUFFER_SIZE)]);
    conn.set_usage(limits.new_usage(None));
    conn.receive_call::<TestMethod>().await.unwrap();
    // The connections make room as they end.
    conns.clear();
    assert_eq!(limits.room_for_messages(), 100 * UNIT);
}

/// A reply takes up memory until it's written, even if the flush is dropped while it waits for the
/// client to make room.
#[cfg(feature = "std")]
#[tokio::test]
async fn replies_take_up_memory_until_they_are_written() {
    let mut limits = Limits::with_max_memory(100 * UNIT);
    let socket = MockSocket::with_responses(&[]).writing_in_chunks(15 * UNIT);
    let mut conn = Connection::new(socket);
    conn.set_usage(limits.new_usage(None));
    let size = enqueue_reply(&mut conn, 40 * UNIT);
    assert_eq!(limits.room_for_messages(), 100 * UNIT);

    for _ in 0..2 {
        assert!(conn.flush_to_client().now_or_never().is_none());
        assert_eq!(limits.room_for_messages(), 100 * UNIT - size);
    }
    conn.flush_to_client().await.unwrap();
    assert_eq!(limits.room_for_messages(), 100 * UNIT);
    assert_eq!(conn.write().write_half().written_data().len(), size);
    assert_eq!(conn.write().buffer.capacity(), SMALL_BUFFER_SIZE);
}

/// A server writes no reply that it has no room for, unless it's a small one.
#[cfg(feature = "std")]
#[test]
fn replies_go_over_the_limit() {
    let mut limits = Limits::with_max_memory(100 * UNIT);
    let mut others = limits.new_usage(None);
    assert!(others.add_buffer(90 * UNIT));

    for (size, fits) in [(UNIT, true), (40 * UNIT, false)] {
        let mut conn = Connection::new(MockSocket::with_responses(&[]));
        conn.set_usage(limits.new_usage(None));
        enqueue_reply(&mut conn, size);
        match conn.flush_to_client().now_or_never().unwrap() {
            Ok(()) => assert!(fits),
            Err(crate::Error::BufferOverflow) => assert!(!fits),
            Err(e) => panic!("unexpected error: {e:?}"),
        }
    }
}

/// The messages that a connection has when a server starts to serve it take up memory too, even if
/// they go over the limit.
#[cfg(feature = "std")]
#[tokio::test]
async fn messages_that_a_connection_has_already_take_up_memory() {
    let mut conn = sending(&[&call(0, 40 * UNIT)]);
    conn.read_mut().fill().await.unwrap();
    let mut limits = Limits::with_max_memory(100 * UNIT);
    conn.set_usage(limits.new_usage(None));
    assert_eq!(limits.room_for_messages(), 36 * UNIT);

    enqueue_reply(&mut conn, 200 * UNIT);
    let mut limits = Limits::with_max_memory(100 * UNIT);
    conn.set_usage(limits.new_usage(None));
    assert_eq!(limits.room_for_messages(), 0);
    conn.flush_to_client().await.unwrap();
    assert_eq!(limits.room_for_messages(), 36 * UNIT);
    conn.receive_call::<TestMethod>().await.unwrap();
    conn.read_mut().shrink_buffer();
    assert_eq!(limits.room_for_messages(), 100 * UNIT);
}

/// A call that was read in part before a hand-over takes up as much memory as any other. It also
/// takes up none once the service is done with it.
#[cfg(all(feature = "handover", target_os = "linux"))]
#[tokio::test]
async fn calls_read_in_part_before_a_hand_over_take_up_no_more_memory() {
    // The first call fits a small buffer. The other one needs a buffer of 8 units.
    for (size, num_read, memory) in [(4 * UNIT, 3 * UNIT, 0), (7 * UNIT, 5 * UNIT, 8 * UNIT)] {
        let call = call(0, size);
        let (start, rest) = call.split_at(num_read);
        let (read, _) = MockSocket::with_reads(&[start, rest], vec![]).split();
        let mut conn = ReadConnection::new(read, 0);
        assert!(conn.fill().now_or_never().is_none());

        let (read, mut unreceived, fds) = conn.into_unreceived();
        assert_eq!(unreceived.len(), num_read);
        // The next instance of a service gets only what was read.
        unreceived.shrink_to_fit();
        let mut conn = ReadConnection::with_unreceived(read, 1, unreceived, fds, None);
        let mut limits = Limits::with_max_memory(100 * UNIT);
        conn.set_usage(limits.new_usage(None));
        conn.receive_call::<TestMethod>().await.unwrap();
        assert_eq!(limits.room_for_messages(), 100 * UNIT - memory);
        conn.shrink_buffer();
        assert_eq!(limits.room_for_messages(), 100 * UNIT);
        assert_eq!(conn.buffer.capacity(), SMALL_BUFFER_SIZE);
    }
}

/// What the sizes in these tests are multiples of. A small buffer holds four of these.
const UNIT: usize = SMALL_BUFFER_SIZE / 4;

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "method", content = "parameters")]
enum TestMethod {
    #[serde(rename = "org.example.Test")]
    Test { value: usize },
}

/// A call to `org.example.Test` with `value`, which takes up `size` bytes.
fn call(value: usize, size: usize) -> Vec<u8> {
    let mut call =
        format!(r#"{{"method":"org.example.Test","parameters":{{"value":{value}}}}}"#).into_bytes();
    call.resize(size - 1, b' ');
    call.push(b'\0');

    call
}

/// Enqueue a reply of a bit more than `size` bytes. The output is its exact size.
#[cfg(feature = "std")]
fn enqueue_reply(conn: &mut Connection<MockSocket>, size: usize) -> usize {
    let reply = Reply::new(Some("a".repeat(size)));
    conn.enqueue(&reply, vec![]).unwrap();

    conn.write().buffer.len()
}

/// A connection whose peer sends `reads`, each of which a read returns, and nothing more.
fn sending(reads: &[&[u8]]) -> Connection<MockSocket> {
    let socket = MockSocket::with_reads(
        reads,
        #[cfg(feature = "std")]
        vec![],
    );

    Connection::new(socket.staying_open())
}
