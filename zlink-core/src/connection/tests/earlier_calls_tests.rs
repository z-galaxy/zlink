//! Tests of the calls made over a connection where earlier ones still have replies to come.

#![cfg(test)]

#[cfg(feature = "std")]
use crate::test_utils::fds::peer_closed;
use crate::{Call, Error, connection::Connection, test_utils::mock_socket::MockSocket};
#[cfg(feature = "std")]
use alloc::vec;
use alloc::vec::Vec;
use core::{
    pin::pin,
    task::{Context, Poll, Waker},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
#[cfg(feature = "std")]
use std::os::unix::net::UnixStream;

/// A call gets its own reply wherever the futures of the calls before it were dropped: with some of
/// their messages written or all of them, and with some of the replies to earlier calls discarded.
#[tokio::test]
async fn call_method_gets_its_own_reply_after_dropped_calls() {
    let replies = [
        r#"{"parameters":{"number":1}}"#,
        r#"{"parameters":{"number":2}}"#,
        r#"{"parameters":{"number":3}}"#,
    ];

    let mut numbers = Vec::new();

    'points: for first_polls in 1.. {
        for second_polls in 1.. {
            let mut conn = waiting_connection(&replies);
            if poll_times(get(&mut conn), first_polls).is_some() {
                // It waited for room to write its message, and for its reply.
                assert!(first_polls > 2);
                break 'points;
            }
            if let Some(number) = poll_times(get(&mut conn), second_polls) {
                assert_eq!(number, 2);
                break;
            }
            let number = get(&mut conn).await;
            // The replies are numbered in the order of the calls, and this call is the last one.
            assert_eq!(number, num_written(&conn));
            numbers.push(number);
        }
    }

    // Whether the second call was sent depends on when it was dropped.
    assert!(numbers.contains(&2) && numbers.contains(&3));
}

/// A call is only sent once the replies to the earlier ones have come, so one that's dropped before
/// is never made. Those of the earlier calls that are still queued go out at once.
#[tokio::test]
async fn call_method_sends_its_call_after_the_replies_to_earlier_calls() {
    let replies = [
        r#"{"parameters":{"number":1}}"#,
        r#"{"parameters":{"number":2},"continues":true}"#,
        r#"{"parameters":{"number":3}}"#,
        r#"{"parameters":{"number":4}}"#,
    ];

    for num_polls in 1.. {
        let mut conn = waiting_connection(&replies);
        conn.enqueue_call(&call()).unwrap();
        conn.enqueue_call(&call().set_more(true)).unwrap();

        let number = poll_times(get(&mut conn), num_polls);
        let written = conn.write().write_half().written_data();
        assert!(!written.is_empty());
        if conn.read().read_half().messages_remaining() > 1 {
            let own = written.splitn(3, |b| *b == b'\0').nth(2);
            assert!(own.is_none_or(<[u8]>::is_empty));
        }
        if let Some(number) = number {
            assert_eq!(number, 4);
            assert_eq!(num_written(&conn), 3);
            break;
        }
    }
}

/// The replies to earlier calls are received even while some of those calls still wait for room in
/// the socket: the service may only read some once there's room for its replies.
#[tokio::test]
async fn replies_to_earlier_calls_are_received_while_these_are_sent() {
    let socket = MockSocket::with_responses(&[LAST; 2]).stalling_after(10);
    let mut conn = Connection::new(socket);
    conn.enqueue_call(&call()).unwrap();
    conn.enqueue_call(&call()).unwrap();

    assert!(poll_times(get(&mut conn), 1).is_none());
    assert_eq!(conn.write().write_half().written_data().len(), 10);
    assert_eq!(conn.read().read_half().messages_remaining(), 0);
}

/// The calls of a chain get their own replies too, and so do the calls after a chain whose stream
/// of replies was dropped, even in the middle of the replies to a call with `more`.
#[tokio::test]
async fn chain_gets_its_own_replies_after_dropped_chains() {
    let replies = [
        r#"{"parameters":{"number":1},"continues":true}"#,
        r#"{"parameters":{"number":2}}"#,
        r#"{"parameters":{"number":3}}"#,
        r#"{"parameters":{"number":4},"continues":true}"#,
        r#"{"parameters":{"number":5}}"#,
        r#"{"parameters":{"number":6}}"#,
        r#"{"parameters":{"number":7}}"#,
    ];

    'points: for first_polls in 1.. {
        for second_polls in 1.. {
            let mut conn = waiting_connection(&replies);
            if poll_times(get_chain(&mut conn), first_polls).is_some() {
                // It waited for room to write its messages, and for each of its replies.
                assert!(first_polls > 4);
                break 'points;
            }
            if let Some(numbers) = poll_times(get_chain(&mut conn), second_polls) {
                assert_eq!(numbers, [4, 5, 6]);
                break;
            }
            assert_eq!(get(&mut conn).await, 7);
        }
    }
}

#[tokio::test]
async fn replies_to_earlier_calls_are_discarded_whatever_they_are() {
    for earlier in [
        &["{}"][..],
        &[r#"{"parameters":{"number":1},"continues":false}"#],
        // The parameters are those of another method.
        &[r#"{"parameters":{"name":"one"}}"#],
        &[r#"{"error":"org.example.Unavailable"}"#],
        &[r#"{"error":"org.example.Unknown"}"#],
        &[r#"{"error":"org.varlink.service.PermissionDenied"}"#],
        // An error is the last reply to its call, even one that says that it continues.
        &[r#"{"error":"org.example.Unavailable","continues":true}"#],
        &[
            r#"{"parameters":{"number":1},"continues":true}"#,
            r#"{"parameters":{"number":2},"continues":true}"#,
            r#"{"error":"org.example.Unavailable"}"#,
        ],
    ] {
        let replies = [earlier, &[r#"{"parameters":{"number":100}}"#]].concat();
        let mut conn = Connection::new(MockSocket::with_responses(&replies));

        // Only a call that set `more` gets several replies.
        send(&mut conn, &call().set_more(earlier.len() > 1)).await;
        assert_eq!(get(&mut conn).await, 100, "{earlier:?}");
    }
}

/// Only the replies to a call that set `more` may continue. Any other that does breaks the
/// connection, rather than have the replies after it taken for those to other calls. Only where a
/// call with `more` and 64 others came after the call does the connection no longer know.
#[tokio::test]
async fn continuing_reply_to_an_earlier_call_without_more_breaks_the_connection() {
    for (before, after) in [
        (&[true][..], &[true][..]),
        (&[], &[false; 63]),
        (&[], &[false; 64]),
        (&[true], &[false; 62]),
        (&[true], &[false; 63]),
        (&[true], &[false; 64]),
        (&[true; 70], &[false; 200]),
    ] {
        let mut replies = [CONTINUING, LAST].repeat(before.len());
        // The one to the call without `more`.
        replies.push(CONTINUING);
        replies.resize(replies.len() + after.len() + 2, LAST);
        let conn = async || {
            let mut conn = Connection::new(MockSocket::with_responses(&replies));
            for more in [before, &[false], after].concat() {
                send(&mut conn, &call().set_more(more)).await;
            }

            conn
        };

        let mut called = conn().await;
        for _ in 0..2 {
            let error = call_method(&mut called, &call()).await.unwrap_err();
            assert!(matches!(error, Error::ProtocolViolation), "{error:?}");
        }

        let mut chained = conn().await;
        let chain = chained.chain_call(
            &call().set_more(true),
            #[cfg(feature = "std")]
            [],
        );
        let mut replies = pin!(chain.unwrap().send::<Number, GetError>().await.unwrap());
        let error = replies.next().await.unwrap().unwrap_err();
        assert!(matches!(error, Error::ProtocolViolation), "{error:?}");
        assert!(replies.next().await.is_none());
    }
}

/// Earlier calls are waited for however many they are, and any of them can have set `more`.
#[tokio::test]
async fn replies_to_many_earlier_calls_are_discarded() {
    for num_calls in [63, 64, 65, 200] {
        let calls: Vec<_> = (0..num_calls)
            .map(|i| call().set_more(i % 3 == 0))
            .collect();
        let mut replies: Vec<_> = calls
            .iter()
            .flat_map(|call| {
                if call.more() {
                    &[CONTINUING, LAST][..]
                } else {
                    &[LAST]
                }
            })
            .copied()
            .collect();
        replies.push(r#"{"parameters":{"number":100}}"#);
        let mut conn = Connection::new(MockSocket::with_responses(&replies));

        for call in &calls {
            send(&mut conn, call).await;
        }
        assert_eq!(get(&mut conn).await, 100, "{num_calls}");
    }
}

#[tokio::test]
async fn malformed_reply_to_an_earlier_call_breaks_the_connection() {
    let replies = [
        // A member that no vendor added.
        r#"{"parameters":{"number":1},"extra":1}"#,
        r#"{"parameters":{"number":2}}"#,
        r#"{"parameters":{"number":3}}"#,
    ];

    for chained in [false, true] {
        let mut conn = Connection::new(MockSocket::with_responses(&replies));
        send(&mut conn, &call()).await;

        let error = if chained {
            let chain = conn.chain_call(
                &call(),
                #[cfg(feature = "std")]
                [],
            );
            let mut replies = pin!(chain.unwrap().send::<Number, GetError>().await.unwrap());

            replies.next().await.unwrap().unwrap_err()
        } else {
            call_method(&mut conn, &call()).await.unwrap_err()
        };
        assert!(matches!(error, Error::Json(_)), "{error:?}");
        let error = call_method(&mut conn, &call()).await.unwrap_err();
        assert!(matches!(error, Error::ProtocolViolation), "{error:?}");
    }
}

/// The calls that were queued and not sent go out before the call, and are answered before it.
#[tokio::test]
async fn replies_to_queued_calls_are_discarded() {
    let mut conn = Connection::new(MockSocket::with_responses(&[
        r#"{"parameters":{"number":1}}"#,
        r#"{"parameters":{"number":2}}"#,
        r#"{"parameters":{"number":3}}"#,
    ]));

    conn.enqueue_call(&call()).unwrap();
    let chain = conn.chain_call(
        &call(),
        #[cfg(feature = "std")]
        [],
    );
    let _ = chain.unwrap();
    assert_eq!(get(&mut conn).await, 3);
}

/// Replies can be received by hand too, such as the one to a call whose future was dropped, and no
/// call waits for those again.
#[tokio::test]
async fn received_replies_are_not_waited_for() {
    let mut conn = waiting_connection(&[
        r#"{"parameters":{"number":1}}"#,
        r#"{"parameters":{"number":2},"continues":true}"#,
        r#"{"parameters":{"number":3}}"#,
        r#"{"parameters":{"number":4}}"#,
        r#"{"parameters":{"number":5}}"#,
        r#"{"parameters":{"number":6},"continues":true}"#,
        r#"{"parameters":{"number":7}}"#,
        r#"{"parameters":{"number":8}}"#,
    ]);

    assert!(poll_times(get(&mut conn), 1).is_none());
    conn.flush().await.unwrap();
    assert_eq!(receive(&mut conn).await, 1);
    let number = call_method(&mut conn, &call().set_more(true)).await;
    assert_eq!(number.unwrap(), 2);
    assert_eq!(receive(&mut conn).await, 3);
    assert_eq!(get(&mut conn).await, 4);

    // The halves of the connection don't lose track of the calls and the replies while they're
    // apart.
    send(&mut conn, &call()).await;
    let (mut read, mut write) = conn.split();
    let reply = read.receive_reply::<Number, GetError>().await.unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = reply;
    assert_eq!(reply.unwrap().into_parameters().unwrap().number, 5);
    let more = call().set_more(true);
    let sent = write.send_call(
        &more,
        #[cfg(feature = "std")]
        [],
    );
    sent.await.unwrap();
    let mut conn = Connection::join(read, write);
    assert_eq!(get(&mut conn).await, 8);
}

/// A call that fails with the reply that it got has no other to wait for.
#[tokio::test]
async fn no_other_reply_to_a_call_that_failed_is_waited_for() {
    for reply in [
        // The parameters are those of another method.
        r#"{"parameters":{"name":"one"}}"#,
        r#"{"error":"org.example.Unknown"}"#,
        r#"{"error":"org.varlink.service.PermissionDenied"}"#,
    ] {
        let mut conn = Connection::new(MockSocket::with_responses(&[
            reply,
            r#"{"parameters":{"number":2}}"#,
        ]));

        call_method(&mut conn, &call()).await.unwrap_err();
        assert_eq!(get(&mut conn).await, 2, "{reply}");
    }
}

/// A call that isn't sent, as it can't be serialized, gets no reply to wait for.
#[tokio::test]
async fn no_reply_to_a_call_that_is_not_sent_is_waited_for() {
    let mut conn = Connection::new(MockSocket::with_responses(&[
        r#"{"parameters":{"number":1}}"#,
    ]));

    // The two flags exclude each other.
    let conflicting = call().set_more(true).set_upgrade(true);
    conn.enqueue_call(&conflicting).unwrap_err();
    assert_eq!(get(&mut conn).await, 1);
}

/// A oneway call gets no reply, so it doesn't wait for those to earlier calls either.
#[tokio::test]
async fn oneway_call_waits_for_no_reply() {
    let mut conn = Connection::new(MockSocket::with_responses(&[
        r#"{"parameters":{"number":1}}"#,
        r#"{"parameters":{"number":2}}"#,
    ]));

    send(&mut conn, &call()).await;
    let oneway = call().set_oneway(true);
    let reply = conn.call_method::<_, Number, GetError>(
        &oneway,
        #[cfg(feature = "std")]
        [],
    );
    let _ = reply.await.unwrap();
    assert_eq!(conn.read().read_half().messages_remaining(), 2);
    assert_eq!(get(&mut conn).await, 2);
}

#[cfg(feature = "std")]
#[tokio::test]
async fn fds_of_replies_to_earlier_calls_are_closed() {
    for chained in [false, true] {
        let (earlier, kept_earlier) = UnixStream::pair().unwrap();
        let (own, kept) = UnixStream::pair().unwrap();
        let mut conn = Connection::new(MockSocket::new(
            &[
                r#"{"parameters":{"number":1}}"#,
                r#"{"parameters":{"number":2}}"#,
            ],
            vec![vec![earlier.into()], vec![own.into()]],
        ));

        let call = call().set_return_fds(true);
        send(&mut conn, &call).await;
        let reply = if chained {
            let chain = conn.chain_call(&call, []).unwrap();
            let mut replies = pin!(chain.send::<Number, GetError>().await.unwrap());

            replies.next().await.unwrap()
        } else {
            conn.call_method::<_, Number, GetError>(&call, []).await
        };
        let (reply, fds) = reply.unwrap();
        assert_eq!(reply.unwrap().into_parameters().unwrap().number, 2);
        assert_eq!(fds.len(), 1);
        assert!(peer_closed(&kept_earlier));
        assert!(!peer_closed(&kept));
    }
}

/// A read that returns the reply to a call before a chain can return those to the chain too, so it
/// has room for file descriptors where these can come with some. `call_method` sends its call
/// later, so the reads before that have none.
#[cfg(feature = "std")]
#[tokio::test]
async fn replies_to_earlier_calls_are_read_with_room_for_the_fds_after_them() {
    let replies = [
        r#"{"parameters":{"number":1}}"#,
        r#"{"parameters":{"number":2}}"#,
        r#"{"parameters":{"number":3}}"#,
    ];

    for (own, reads_without_fds) in [
        (call(), &[0, 1][..]),
        (call().set_return_fds(true), &[0]),
        (call().set_upgrade(true), &[0]),
    ] {
        let mut conn = Connection::new(MockSocket::with_responses(&replies));
        send(&mut conn, &call()).await;
        assert_eq!(call_method(&mut conn, &own).await.unwrap(), 2);
        let read = conn.read().read_half();
        assert_eq!(read.reads_without_fds(), reads_without_fds, "{own:?}");
    }

    let mut conn = Connection::new(MockSocket::with_responses(&replies));
    send(&mut conn, &call()).await;
    {
        let chain = conn.chain_call(&call(), []).unwrap();
        let chain = chain.append(&call().set_return_fds(true), []).unwrap();
        let replies = chain.send::<Number, GetError>().await.unwrap();
        assert_eq!(replies.count().await, 2);
    }
    assert!(conn.read().read_half().reads_without_fds().is_empty());
}

/// The connection over a socket that takes messages in chunks, and that has each of `replies` come
/// in a read of its own, which waits for it.
fn waiting_connection(replies: &[&str]) -> Connection<MockSocket> {
    let socket = MockSocket::with_responses(replies)
        .writing_in_chunks(20)
        .waiting_before_reads();

    Connection::new(socket)
}

/// Polls `future` up to `num_polls` times and then drops it, as a timeout does.
fn poll_times<F>(future: F, num_polls: usize) -> Option<F::Output>
where
    F: Future,
{
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());

    (0..num_polls).find_map(|_| match future.as_mut().poll(&mut cx) {
        Poll::Ready(output) => Some(output),
        Poll::Pending => None,
    })
}

/// Makes the call, and returns the number in its reply.
async fn get(conn: &mut Connection<MockSocket>) -> u32 {
    call_method(conn, &call()).await.unwrap()
}

/// Makes the call twice in a chain, the first time with `more`, and returns the numbers in the
/// replies.
async fn get_chain(conn: &mut Connection<MockSocket>) -> Vec<u32> {
    let chain = conn.chain_call(
        &call().set_more(true),
        #[cfg(feature = "std")]
        [],
    );
    let chain = chain.unwrap().append(
        &call(),
        #[cfg(feature = "std")]
        [],
    );
    let replies = chain.unwrap().send::<Number, GetError>().await.unwrap();

    replies
        .map(|reply| {
            #[cfg(feature = "std")]
            let (reply, _fds) = reply.unwrap();
            #[cfg(not(feature = "std"))]
            let reply = reply.unwrap();

            reply.unwrap().into_parameters().unwrap().number
        })
        .collect()
        .await
}

/// Makes `call`, and returns the number in the first reply to it.
async fn call_method(conn: &mut Connection<MockSocket>, call: &Call<Method>) -> crate::Result<u32> {
    let reply = conn
        .call_method::<_, Number, GetError>(
            call,
            #[cfg(feature = "std")]
            [],
        )
        .await?;
    #[cfg(feature = "std")]
    let (reply, _fds) = reply;

    Ok(reply.unwrap().into_parameters().unwrap().number)
}

/// Sends `call`, without waiting for its reply.
async fn send(conn: &mut Connection<MockSocket>, call: &Call<Method>) {
    conn.send_call(
        call,
        #[cfg(feature = "std")]
        [],
    )
    .await
    .unwrap();
}

/// The number of messages written to the socket of `conn`.
fn num_written(conn: &Connection<MockSocket>) -> u32 {
    let written = conn.write().write_half().written_data();

    written.iter().map(|b| u32::from(*b == b'\0')).sum()
}

/// Receives the next reply, and returns the number in it.
async fn receive(conn: &mut Connection<MockSocket>) -> u32 {
    let reply = conn.receive_reply::<Number, GetError>().await.unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = reply;

    reply.unwrap().into_parameters().unwrap().number
}

/// A reply that others follow, and the last reply to a call.
const CONTINUING: &str = r#"{"parameters":{"number":1},"continues":true}"#;
const LAST: &str = r#"{"parameters":{"number":2}}"#;

fn call() -> Call<Method> {
    Call::new(Method::Get)
}

#[derive(Debug, Serialize)]
#[serde(tag = "method")]
enum Method {
    #[serde(rename = "org.example.Get")]
    Get,
}

#[derive(Debug, Deserialize)]
struct Number {
    number: u32,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "error")]
enum GetError {
    #[serde(rename = "org.example.Unavailable")]
    Unavailable,
}
