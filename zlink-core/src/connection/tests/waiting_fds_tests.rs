//! Unit tests for how the file descriptors of the replies count towards the limit of the server.
//!
//! Those that wait for the client to make room count. On macOS, the sockets that were sent count
//! too.

#![cfg(test)]

use crate::{
    Fd, Reply,
    connection::{Connection, Limits},
    test_utils::{
        fds::{fd, file},
        mock_socket::MockSocket,
    },
};
use core::pin::pin;
use futures_util::FutureExt;
use std::sync::Arc;

/// File descriptors go on counting if the flush that waits is dropped. They keep their room, even
/// if other users came meanwhile and leave less for this one.
#[tokio::test]
async fn fds_count_until_the_client_makes_room_for_them() {
    // This has room for 12, and for 9 of a single user.
    let mut limits = Limits::with_max_fds(16);
    let mut conn = Connection::new(MockSocket::with_responses(&[]).writing_in_chunks(2));
    conn.set_usage(limits.new_usage(Some(1)));
    enqueue_replies(&mut conn, &[0, 4, 3]);

    assert!(conn.flush_to_client().now_or_never().is_none());
    assert_eq!(limits.room(), 3);
    // They count towards the share of the client's user as well.
    assert!(!limits.new_usage(Some(1)).fds.add(1));
    let mut other = limits.new_usage(Some(2));
    assert!(other.fds.add(3));
    assert!(conn.flush_to_client().now_or_never().is_none());
    assert_eq!(limits.room(), 0);

    conn.flush_to_client().await.unwrap();
    assert_eq!(conn.write().write_half().fds_written().len(), 2);
    assert_eq!(limits.room(), 7);
}

/// The file descriptors of a reply stop counting once they are written, even if the client has no
/// room for the rest of the reply yet.
#[test]
fn fds_count_no_longer_once_they_went() {
    let mut limits = Limits::with_max_fds(16);
    // The client makes room for two bytes at a time. Each reply has three.
    let mut conn = Connection::new(MockSocket::with_responses(&[]).writing_in_chunks(2));
    conn.set_usage(limits.new_usage(None));
    enqueue_replies(&mut conn, &[0, 4, 3]);

    let mut flush = pin!(conn.flush_to_client());
    let mut rooms = vec![];
    while flush.as_mut().now_or_never().is_none() {
        rooms.push(limits.room());
    }
    assert_eq!(rooms, [3, 7, 7, 10]);
}

/// The file descriptors that a connection has left to write when a server starts to serve it count
/// too, even if they go over the limit.
#[tokio::test]
async fn fds_that_a_connection_has_left_to_write_already_count() {
    let mut limits = Limits::with_max_fds(16);
    let mut conn = Connection::new(MockSocket::with_responses(&[]).writing_in_chunks(2));
    enqueue_replies(&mut conn, &[0, 20]);

    conn.set_usage(limits.new_usage(None));
    assert_eq!(limits.room(), 0);
    conn.flush_to_client().await.unwrap();
    assert_eq!(conn.write().write_half().fds_written().len(), 1);
    assert_eq!(limits.room(), 10);
}

/// File descriptors that the client has room for don't count. They go at once, even if the runtime
/// makes the other writes wait for other tasks.
#[test]
fn fds_that_go_at_once_dont_count() {
    let mut limits = Limits::with_max_fds(16);
    let mut conn = Connection::new(MockSocket::with_responses(&[]).waiting_for_other_tasks());
    conn.set_usage(limits.new_usage(None));
    enqueue_replies(&mut conn, &[0, 20, 20]);

    conn.flush_to_client().now_or_never().unwrap().unwrap();
    assert_eq!(conn.write().write_half().fds_written().len(), 2);
    assert_eq!(limits.room(), 10);

    enqueue_replies(&mut conn, &[0]);
    assert!(conn.flush_to_client().now_or_never().is_none());
}

/// On macOS, a connection keeps the sockets that it sent open. They count until the connection
/// ends, even if another server serves it by then.
#[test]
fn sent_sockets_count_as_long_as_they_stay_open() {
    let mut limits = Limits::with_max_fds(16);
    let mut conn = Connection::new(MockSocket::with_responses(&[]).writing_in_chunks(2));
    conn.set_usage(limits.new_usage(None));
    for _ in 0..2 {
        enqueue_reply(&mut conn, vec![file().into(), fd().into()]);
    }

    let mut rooms = vec![];
    {
        let mut flush = pin!(conn.flush_to_client());
        while flush.as_mut().now_or_never().is_none() {
            rooms.push(limits.room());
        }
    }
    let mut next_limits = Limits::with_max_fds(16);
    conn.set_usage(next_limits.new_usage(None));
    rooms.push(next_limits.room());
    // The room while the second reply waits, while the rest of it does, and with the next server.
    let expected = if cfg!(target_os = "macos") {
        [7, 8, 8]
    } else {
        [8, 10, 10]
    };
    assert_eq!(rooms, expected);
}

/// On macOS, a reply isn't sent if there's no room to keep all of its sockets open.
#[test]
fn sockets_are_sent_only_if_there_is_room_to_hold_them() {
    let mut limits = Limits::with_max_fds(16);
    let mut conn = Connection::new(MockSocket::with_responses(&[]));
    conn.set_usage(limits.new_usage(None));
    let mut num_sent = 0;
    for _ in 0..5 {
        enqueue_reply(&mut conn, (0..3).map(|_| fd().into()).collect());
        if conn.flush_to_client().now_or_never().unwrap().is_err() {
            break;
        }
        num_sent += 1;
    }

    // This has room for ten.
    let expected = if cfg!(target_os = "macos") { 3 } else { 5 };
    assert_eq!(num_sent, expected);
    assert_eq!(conn.write().write_half().fds_written().len(), expected);
}

/// A file descriptor that several replies share counts once. On macOS, that goes for a socket that
/// was sent too.
#[test]
fn shared_fd_counts_once() {
    let mut limits = Limits::with_max_fds(16);
    // The client makes room for the first reply only.
    let mut conn = Connection::new(MockSocket::with_responses(&[]).stalling_after(3));
    conn.set_usage(limits.new_usage(None));
    // This leaves room for one.
    let mut others = limits.new_usage(None);
    assert!(others.fds.add(9));
    let shared = Arc::new(fd());
    for _ in 0..3 {
        enqueue_reply(&mut conn, vec![shared.clone().into()]);
    }

    assert!(conn.flush_to_client().now_or_never().is_none());
    assert_eq!(conn.write().write_half().fds_written().len(), 1);
    assert_eq!(limits.room(), 0);
    let mut next_limits = Limits::with_max_fds(16);
    conn.set_usage(next_limits.new_usage(None));
    assert_eq!(next_limits.room(), 9);
}

/// Enqueue a reply for each number in `num_fds`, along with that many files.
fn enqueue_replies(conn: &mut Connection<MockSocket>, num_fds: &[usize]) {
    for num_fds in num_fds {
        enqueue_reply(conn, (0..*num_fds).map(|_| file().into()).collect());
    }
}

/// Enqueue a reply along with `fds`.
fn enqueue_reply(conn: &mut Connection<MockSocket>, fds: Vec<Fd<'static>>) {
    conn.enqueue(&Reply::<()>::new(None), fds).unwrap();
}
