//! Unit tests for how the file descriptors of the replies count until the client has read them.
//!
//! They count towards a limit of their own. The system has such a limit only on Linux.

#![cfg(all(test, any(target_os = "linux", target_os = "android")))]

use super::{enqueue_replies, enqueue_reply};
use crate::{
    Error,
    connection::{Connection, Limits},
    test_utils::{fds::file, mock_socket::MockSocket, polling::poll_while_woken},
};
use futures_util::{FutureExt, future::join};
use std::{pin::pin, sync::Arc};

/// File descriptors go on counting if the flush that waits for the client is dropped. A later flush
/// waits for them too.
#[tokio::test]
async fn fds_count_until_the_client_has_read_them() {
    let mut limits = Limits::with_max_fds(16);
    let mut conn = Connection::new(MockSocket::with_responses(&[]).read_late());
    conn.set_usage(limits.new_usage(None));
    // The first number is the room before anything is sent.
    let mut rooms = vec![limits.room_for_unread_fds()];
    for num_fds in [2, 3] {
        enqueue_replies(&mut conn, &[0, num_fds]);
        assert!(conn.flush_to_client().now_or_never().is_none());
        rooms.push(limits.room_for_unread_fds());
    }
    assert_eq!(conn.write().write_half().fds_written().len(), 2);
    // They were sent, so they no longer take up the open file descriptors of the server.
    assert_eq!(limits.room(), 10);

    conn.flush_to_client().await.unwrap();
    rooms.push(limits.room_for_unread_fds());
    assert_eq!(rooms, [12, 10, 7, 12]);
}

/// Nothing is sent if the clients of other users leave no room for the client to leave all of the
/// file descriptors unread.
#[test]
fn replies_are_sent_only_if_their_fds_can_stay_unread() {
    for (num_fds, fits) in [(6, true), (7, false)] {
        let mut limits = Limits::with_max_fds(16);
        // This leaves room for seven, and for six of a single user.
        let mut other = limits.new_usage(Some(1));
        assert!(other.unread_fds.add(5));
        let mut conn = Connection::new(MockSocket::with_responses(&[]));
        conn.set_usage(limits.new_usage(Some(2)));
        enqueue_replies(&mut conn, &[0, 1, num_fds - 1]);

        let sent = conn.flush_to_client().now_or_never().unwrap();
        let num_sent = conn.write().write_half().fds_written().len();
        if fits {
            sent.unwrap();
            assert_eq!(num_sent, 2);
        } else {
            let Err(Error::Io(e)) = sent else {
                panic!("unexpected result: {sent:?}");
            };
            assert_eq!(e.raw_os_error(), Some(libc::EMFILE));
            assert_eq!(num_sent, 0);
        }
        // The client reads at once here. What wasn't sent doesn't count.
        assert_eq!(limits.room_for_unread_fds(), 7);
    }
}

/// If the other clients of the user take up the room, the replies wait until these have read
/// theirs. Their file descriptors stay open meanwhile, so there has to be room for that.
#[test]
fn replies_wait_until_the_other_clients_of_the_user_have_read_theirs() {
    // The connection itself takes up two file descriptors, and the replies five.
    for (num_open, waits) in [(2, true), (3, false)] {
        let mut limits = Limits::with_max_fds(16);
        // A single user has room for nine. This leaves four of these.
        let mut other = limits.new_usage(Some(1));
        assert!(other.unread_fds.add(5));
        assert!(other.fds.add(num_open));
        let mut conn = Connection::new(MockSocket::with_responses(&[]));
        conn.set_usage(limits.new_usage(Some(1)));
        enqueue_replies(&mut conn, &[0, 1, 4]);

        // It makes no difference if a flush is dropped meanwhile.
        for _ in 0..2 {
            let sent = conn.flush_to_client().now_or_never();
            assert_eq!(sent.is_none(), waits, "{sent:?}");
            assert_eq!(conn.write().write_half().fds_written().len(), 0);
            assert_eq!(limits.room_for_unread_fds(), 7);
        }
        if waits {
            assert_eq!(limits.room(), 3);
            other.unread_fds.set(4);
            conn.flush_to_client().now_or_never().unwrap().unwrap();
            assert_eq!(conn.write().write_half().fds_written().len(), 2);
            assert_eq!(limits.room(), 8);
        }
    }
}

/// Once a client makes room, the reply that waits for it goes, even if nothing else wakes the
/// server.
#[test]
fn reply_goes_as_soon_as_there_is_room() {
    let mut limits = Limits::with_max_fds(16);
    let [mut waiting, mut other] = [(); 2].map(|_| {
        let mut conn = Connection::new(MockSocket::with_responses(&[]).read_late());
        conn.set_usage(limits.new_usage(None));
        enqueue_replies(&mut conn, &[7]);

        conn
    });
    assert!(other.flush_to_client().now_or_never().is_none());

    // The reply that waits comes first each time, so it doesn't see the other client make room.
    let flushes = pin!(join(waiting.flush_to_client(), other.flush_to_client()));
    let (sent, _) = poll_while_woken(flushes).expect("nothing wakes the server");
    sent.unwrap();
}

/// Replies that never fit fail once the other clients of the user have read theirs.
#[test]
fn replies_that_never_fit_fail() {
    let mut limits = Limits::with_max_fds(16);
    let mut other = limits.new_usage(None);
    assert!(other.unread_fds.add(1));
    let mut conn = Connection::new(MockSocket::with_responses(&[]));
    conn.set_usage(limits.new_usage(None));
    // This has room for 12. A file descriptor that the replies share is only open once.
    let shared = Arc::new(file());
    for _ in 0..13 {
        enqueue_reply(&mut conn, vec![shared.clone().into()]);
    }
    assert!(conn.flush_to_client().now_or_never().is_none());

    other.unread_fds.set(0);
    let sent = conn.flush_to_client().now_or_never().unwrap();
    assert!(matches!(sent, Err(Error::Io(_))), "{sent:?}");
    assert_eq!(conn.write().write_half().fds_written().len(), 0);
}

/// If a write fails, the file descriptors that went before it go on counting. The connection must
/// not be closed before the client has read them.
#[tokio::test]
async fn fds_sent_before_an_error_count_until_the_client_has_read_them() {
    let mut limits = Limits::with_max_fds(16);
    // The client makes room for the first reply only.
    let socket = MockSocket::with_responses(&[])
        .stalling_after(3)
        .read_late();
    let mut conn = Connection::new(socket);
    conn.set_usage(limits.new_usage(None));
    // This leaves room for one that waits.
    let mut others = limits.new_usage(None);
    assert!(others.fds.add(9));
    enqueue_replies(&mut conn, &[2, 3]);

    let mut flush = Box::pin(conn.flush_to_client());
    assert!(flush.as_mut().now_or_never().is_none());
    assert_eq!(limits.room_for_unread_fds(), 7);
    let Err(Error::Io(e)) = flush.await else {
        panic!("the flush didn't fail");
    };
    assert_eq!(e.raw_os_error(), Some(libc::EMFILE));
    assert_eq!(conn.write().write_half().fds_written().len(), 1);
}

/// File descriptors that the clients left unread count with the next server too, even if they go
/// over its limit. That server sends a client no more of them until that client has read these. The
/// other clients don't have to read theirs first.
#[test]
fn unread_fds_count_with_the_next_server() {
    let mut last_limits = Limits::with_max_fds(1024);
    let mut limits = Limits::with_max_fds(16);
    let mut conns = [(); 2].map(|_| {
        let mut conn = Connection::new(MockSocket::with_responses(&[]).read_late());
        conn.set_usage(last_limits.new_usage(None));
        enqueue_replies(&mut conn, &[20]);
        assert!(conn.flush_to_client().now_or_never().is_none());
        conn.set_usage(limits.new_usage(None));

        conn
    });

    for conn in &mut conns {
        assert_eq!(limits.room_for_unread_fds(), 0);
        let flushed = poll_while_woken(pin!(conn.flush_to_client()));
        flushed.expect("it waits for the other client").unwrap();
    }
    assert_eq!(limits.room_for_unread_fds(), 12);
}

/// A connection can also send file descriptors between two servers. They count with the next one.
#[tokio::test]
async fn fds_sent_without_a_server_count_with_the_next_server() {
    let mut conn = Connection::new(MockSocket::with_responses(&[]));
    enqueue_replies(&mut conn, &[2]);
    conn.flush().await.unwrap();

    let mut limits = Limits::with_max_fds(16);
    conn.set_usage(limits.new_usage(None));
    assert_eq!(limits.room_for_unread_fds(), 10);
}

/// The system counts a file descriptor for each message that it goes along with, so the limit does
/// too.
#[test]
fn shared_fd_counts_for_each_reply() {
    let mut limits = Limits::with_max_fds(16);
    let mut conn = Connection::new(MockSocket::with_responses(&[]).never_read());
    conn.set_usage(limits.new_usage(None));
    let shared = Arc::new(file());
    for _ in 0..3 {
        enqueue_reply(&mut conn, vec![shared.clone().into()]);
    }

    assert!(conn.flush_to_client().now_or_never().is_none());
    assert_eq!(limits.room_for_unread_fds(), 9);
}
