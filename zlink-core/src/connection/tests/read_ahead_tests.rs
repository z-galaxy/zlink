//! Tests of the replies that a connection reads while its calls wait for room in the socket.

#![cfg(test)]

use super::poll_times;
#[cfg(feature = "std")]
use crate::test_utils::fds::fd;
use crate::{
    Call, Error,
    connection::{
        Chain, Connection, MAX_BUFFER_SIZE, RecvResult,
        socket::{ReadHalf, ReadResult, Socket, WriteHalf},
    },
    reply::{self, Reply},
    test_utils::mock_socket::MockSocket,
};
use alloc::{rc::Rc, vec::Vec};
use core::{cell::RefCell, future::poll_fn, pin::pin, task::Poll};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
#[cfg(feature = "std")]
use std::os::fd::{AsFd, OwnedFd};

/// A chain gets all of its replies even if neither the calls nor the replies fit the buffers of the
/// socket, whichever kinds of calls it has, and however many calls were made before it.
#[test]
fn chain_that_does_not_fit_the_socket_is_answered() {
    let more = || call().set_more(true);
    let oneway = || call().set_oneway(true);

    for calls in [
        [call(), call(), call()],
        [call(), more(), call()],
        [more(), oneway(), call()],
        [oneway(), call(), oneway()],
    ] {
        for num_earlier_calls in [0, 1, NUM_CALLS] {
            let mut conn = Connection::new(ServiceSocket::default());
            for _ in 0..num_earlier_calls {
                conn.enqueue_call(&call()).unwrap();
            }

            let calls = calls.iter().cycle().take(NUM_CALLS);
            let numbers = complete(get_chain(&mut conn, calls.clone().cloned()));
            let num_replies = num_earlier_calls + calls.map(num_replies).sum::<usize>();
            assert!(numbers.into_iter().eq(num_earlier_calls + 1..=num_replies));
        }
    }
}

/// All of the calls of a chain are sent by the time its stream of replies is returned, so none is
/// lost if that's dropped.
#[test]
fn chain_is_sent_before_its_replies_are_received() {
    let mut conn = Connection::new(ServiceSocket::default());

    let chain = chain(&mut conn, (0..NUM_CALLS).map(|_| call()));
    let _ = complete(chain.send::<Number, ()>()).unwrap();
    let service = conn.write().write_half().0.borrow();
    let num_unread = service.calls.iter().filter(|b| **b == b'\0').count();
    assert_eq!(service.num_calls + num_unread, NUM_CALLS);
}

/// The replies to calls that are queued, or sent one by one, can be received after all of the calls
/// were sent.
#[test]
fn replies_can_wait_until_all_calls_are_sent() {
    let mut conn = Connection::new(ServiceSocket::default());

    for _ in 0..NUM_CALLS {
        conn.enqueue_call(&call()).unwrap();
    }
    complete(conn.flush()).unwrap();
    for _ in 0..NUM_CALLS {
        complete(send(&mut conn, &call()));
    }
    for n in 1..=2 * NUM_CALLS {
        assert_eq!(complete(receive(&mut conn)), n);
    }
}

/// The replies that a dropped stream leaves don't keep `oneway` calls, which don't wait for them,
/// from being sent, and these calls lose none of them.
#[test]
fn oneway_calls_are_sent_after_a_dropped_chain() {
    let mut conn = Connection::new(ServiceSocket::default());

    {
        let chain = chain(&mut conn, (0..NUM_CALLS).map(|_| call()));
        let mut replies = pin!(complete(chain.send::<Number, ()>()).unwrap());
        assert_eq!(number(complete(replies.next()).unwrap()), 1);
    }
    for n in 2..NUM_CALLS {
        // These don't fit the socket, whether the service still has replies to send or not.
        for _ in 0..5 {
            complete(send(&mut conn, &call().set_oneway(true)));
        }
        assert_eq!(complete(receive(&mut conn)), n);
    }

    // The last reply to the first chain is left for this one to discard.
    let numbers = complete(get_chain(&mut conn, [call()]));
    assert_eq!(numbers, [NUM_CALLS + 1]);
}

/// Wherever the future that sends a chain is dropped, each of its calls is sent once, and each of
/// the replies is received once.
#[test]
fn dropped_send_loses_nothing() {
    for num_polls in 1..1000 {
        let mut conn = Connection::new(ServiceSocket::default());

        let chain = chain(&mut conn, (0..NUM_CALLS).map(|_| call()));
        let sent = poll_times(chain.send::<Number, ()>(), num_polls).is_some();
        complete(conn.flush()).unwrap();
        for n in 1..=NUM_CALLS {
            assert_eq!(complete(receive(&mut conn)), n, "{num_polls}");
        }
        let num_calls = conn.write().write_half().0.borrow().num_calls;
        assert_eq!(num_calls, NUM_CALLS, "{num_polls}");

        if sent {
            // It waited for room many times.
            assert!(num_polls > 10);

            return;
        }
    }
    panic!("the chain was never sent");
}

/// Nothing is read while the socket has room for the calls.
#[test]
fn no_reply_is_read_while_the_socket_has_room() {
    let mut conn = Connection::new(MockSocket::with_responses(&[REPLY; 4]));

    conn.enqueue_call(&call()).unwrap();
    complete(conn.flush()).unwrap();
    complete(send(&mut conn, &call()));
    let _ = complete(chain(&mut conn, [call(), call()]).send::<Number, ()>()).unwrap();
    assert_eq!(conn.read().read_half().messages_remaining(), 4);
}

/// A server reads no calls while its replies wait for room, so that a client that doesn't receive
/// them can't fill the memory of the server.
#[test]
fn no_call_is_read_while_a_reply_waits_for_room() {
    let get = r#"{"method":"org.example.Get"}"#;
    let mut conn = Connection::new(MockSocket::with_responses(&[get; 3]).stalling_after(10));

    let _ = complete(conn.receive_call::<Method>()).unwrap();
    let reply = Reply::new(Some(Number { number: 1 }));
    let sent = conn.send_reply(
        &reply,
        #[cfg(feature = "std")]
        [],
    );
    assert!(poll_times(sent, 2).is_none());
    assert!(poll_times(conn.flush(), 2).is_none());
    assert_eq!(conn.write().write_half().written_data().len(), 10);
    assert_eq!(conn.read().read_half().messages_remaining(), 2);
}

/// The calls that wait for room fail to be sent once the replies come to an end. Those that came
/// until then can still be received.
#[test]
fn calls_are_not_sent_once_no_more_replies_can_come() {
    let socket = MockSocket::with_responses(&[REPLY; 2]).stalling_after(10);
    let mut conn = Connection::new(socket);

    let error = send_chain(&mut conn, [call(), call(), call()]).unwrap_err();
    assert!(matches!(error, Error::UnexpectedEof), "{error:?}");
    for _ in 0..2 {
        assert_eq!(complete(receive(&mut conn)), 1);
    }
}

/// The calls that wait for room fail to be sent once the replies take too much memory. Those that
/// came until then can still be received.
#[test]
fn replies_read_ahead_are_limited() {
    let large_reply = [REPLY, &" ".repeat(MAX_BUFFER_SIZE / 2)].concat();
    let replies = [REPLY, &large_reply, &large_reply];
    let socket = MockSocket::with_responses(&replies).stalling_after(10);
    let mut conn = Connection::new(socket);

    let error = send_chain(&mut conn, [call(), call(), call()]).unwrap_err();
    assert!(matches!(error, Error::BufferOverflow), "{error:?}");
    assert_eq!(complete(receive(&mut conn)), 1);
}

/// Replies are read ahead with room for file descriptors if one of the calls returns some, or if
/// the connection receives them. Each reply keeps those that came with its start.
#[cfg(feature = "std")]
#[test]
fn replies_read_ahead_keep_their_fds() {
    let reply = [REPLY.as_bytes(), b"\0"].concat();
    let (start, end) = reply.split_at(10);
    let reads = [&reply[..], &reply, start, end, &reply, start, end];

    for return_fds in [true, false] {
        let fds = [0, 1, 2, 0, 0, 3, 0].map(fds).into();
        let mut conn = Connection::new(MockSocket::with_reads(&reads, fds).stalling_after(10));
        conn.read_mut().set_receive_fds(!return_fds);

        // The mock service ends the connection after the last read.
        let last_call = call().set_return_fds(return_fds);
        let calls = [call(), call(), call(), call(), last_call];
        let error = send_chain(&mut conn, calls).unwrap_err();
        assert!(matches!(error, Error::UnexpectedEof), "{error:?}");
        assert!(conn.read().read_half().reads_without_fds().is_empty());

        // Every reply was read with room for file descriptors, so it's not too late for this.
        conn.read_mut().set_receive_fds(true);
        for num_fds in [0, 1, 2, 0, 3] {
            // This tries to read more, and moves the replies left to make room for that.
            assert!(complete(conn.flush()).is_err());
            let (_, fds) = complete(conn.receive_reply::<Number, ()>()).unwrap();
            assert_eq!(fds.len(), num_fds);
        }
    }
}

/// Replies are read ahead without room for file descriptors if none of the calls that they can be
/// to returns some, even if an earlier one did.
#[cfg(feature = "std")]
#[test]
fn replies_are_read_ahead_without_unexpected_fds() {
    // There's room for the first call alone.
    let socket = MockSocket::with_responses(&[REPLY; 3]).stalling_after(40);
    let mut conn = Connection::new(socket);

    complete(send(&mut conn, &call().set_return_fds(true)));
    assert_eq!(complete(receive(&mut conn)), 1);
    let error = send_chain(&mut conn, [call(), call()]).unwrap_err();
    assert!(matches!(error, Error::UnexpectedEof), "{error:?}");
    // The last read is the one that found the end of the connection.
    assert_eq!(conn.read().read_half().reads_without_fds(), [0, 1, 2, 3]);
}

/// File descriptors that come in the middle of a reply break the protocol, even if that's read
/// ahead, after other replies.
#[cfg(feature = "std")]
#[test]
fn fds_in_the_middle_of_a_reply_read_ahead_break_the_protocol() {
    let reply = [REPLY.as_bytes(), b"\0"].concat();
    let (start, end) = reply.split_at(10);
    let fds = [0, 0, 1].map(fds).into();
    let socket = MockSocket::with_reads(&[&reply, start, end], fds).stalling_after(10);
    let mut conn = Connection::new(socket);

    let error = send_chain(&mut conn, [call(), call().set_return_fds(true)]).unwrap_err();
    assert!(matches!(error, Error::ProtocolViolation), "{error:?}");
    let error = complete(conn.flush()).unwrap_err();
    assert!(matches!(error, Error::ProtocolViolation), "{error:?}");
}

/// Makes `calls` in a chain, and returns the numbers in the replies.
async fn get_chain<Calls>(conn: &mut Connection<ServiceSocket>, calls: Calls) -> Vec<usize>
where
    Calls: IntoIterator<Item = Call<Method>>,
{
    let replies = chain(conn, calls).send::<Number, ()>().await.unwrap();

    replies.map(number).collect().await
}

/// Sends `calls` in a chain, without waiting for their replies.
fn send_chain<Calls>(conn: &mut Connection<MockSocket>, calls: Calls) -> crate::Result<()>
where
    Calls: IntoIterator<Item = Call<Method>>,
{
    complete(chain(conn, calls).send::<Number, ()>()).map(|_| ())
}

/// A chain of `calls`, which isn't sent yet.
fn chain<S, Calls>(conn: &mut Connection<S>, calls: Calls) -> Chain<'_, S>
where
    S: Socket,
    Calls: IntoIterator<Item = Call<Method>>,
{
    conn.chain_from_iter::<Method, _, _>(calls).unwrap()
}

/// Sends `call`, without waiting for its reply.
async fn send<S>(conn: &mut Connection<S>, call: &Call<Method>)
where
    S: Socket,
{
    conn.send_call(
        call,
        #[cfg(feature = "std")]
        [],
    )
    .await
    .unwrap();
}

/// Receives the next reply, and returns the number in it.
async fn receive<S>(conn: &mut Connection<S>) -> usize
where
    S: Socket,
{
    number(conn.receive_reply().await)
}

/// The number in `reply`.
fn number(reply: crate::Result<RecvResult<reply::Result<Number, ()>>>) -> usize {
    let reply = reply.unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = reply;

    reply.unwrap().into_parameters().unwrap().number
}

/// Polls `future` until it completes, and fails if it doesn't, as when the client and the service
/// wait for each other.
fn complete<F>(future: F) -> F::Output
where
    F: Future,
{
    poll_times(future, 1000).unwrap()
}

/// `num` file descriptors to pass.
#[cfg(feature = "std")]
fn fds(num: usize) -> Vec<OwnedFd> {
    (0..num).map(|_| fd()).collect()
}

fn call() -> Call<Method> {
    Call::new(Method::Get)
}

/// The number of replies that `call` gets from [`Service`].
fn num_replies(call: &Call<Method>) -> usize {
    if call.oneway() {
        0
    } else if call.more() {
        2
    } else {
        1
    }
}

/// How many calls the tests make, which is many more than fit a [`ServiceSocket`].
const NUM_CALLS: usize = 100;

const REPLY: &str = r#"{"parameters":{"number":1}}"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method")]
enum Method {
    #[serde(rename = "org.example.Get")]
    Get,
}

#[derive(Debug, Serialize, Deserialize)]
struct Number {
    number: usize,
}

/// A socket to a [`Service`], which runs while the client waits. The socket doesn't wake the task
/// that waits, which has to poll it again and again.
#[derive(Debug, Default)]
struct ServiceSocket(Rc<RefCell<Service>>);

impl Socket for ServiceSocket {
    type ReadHalf = Self;
    type WriteHalf = Self;

    fn split(self) -> (Self::ReadHalf, Self::WriteHalf) {
        (Self(self.0.clone()), self)
    }

    fn join(read: Self::ReadHalf, _write: Self::WriteHalf) -> crate::Result<Self> {
        Ok(read)
    }
}

impl ReadHalf for ServiceSocket {
    async fn read(&mut self, buf: &mut [u8]) -> crate::Result<ReadResult> {
        // Each read has the client wait at least once, so that it sends no more than what fits the
        // socket with each poll.
        let mut waited = false;
        poll_fn(|_| {
            let mut service = self.0.borrow_mut();
            let len = buf.len().min(service.replies.len());
            if !waited || len == 0 {
                waited = true;
                service.run();

                return Poll::Pending;
            }
            buf[..len].copy_from_slice(&service.replies[..len]);
            service.replies.drain(..len);

            Poll::Ready(Ok(ReadResult::new(len)))
        })
        .await
    }
}

impl WriteHalf for ServiceSocket {
    async fn write(
        &mut self,
        buf: &[u8],
        #[cfg(feature = "std")] _fds: &[impl AsFd],
        #[cfg(all(feature = "std", target_os = "linux"))] _credentials: Option<
            &crate::connection::PassedCredentials,
        >,
    ) -> crate::Result<usize> {
        poll_fn(|_| {
            let mut service = self.0.borrow_mut();
            let len = buf.len().min(Service::ROOM - service.calls.len());
            if len == 0 {
                service.run();

                return Poll::Pending;
            }
            service.calls.extend_from_slice(&buf[..len]);

            Poll::Ready(Ok(len))
        })
        .await
    }
}

/// A service that reads no more calls until there's room for its replies, as `Server` does. It
/// numbers the replies in their order.
#[derive(Debug, Default)]
struct Service {
    /// The calls in the socket, which the service hasn't read yet.
    calls: Vec<u8>,
    /// The replies in the socket, which the client hasn't read yet.
    replies: Vec<u8>,
    num_calls: usize,
    num_replies: usize,
}

impl Service {
    /// Answers the calls that came, for as long as there's room for the replies.
    fn run(&mut self) {
        while self.replies.len() < Self::ROOM {
            let Some(end) = self.calls.iter().position(|b| *b == b'\0') else {
                break;
            };
            let call = serde_json::from_slice(&self.calls[..end]).unwrap();
            self.calls.drain(..=end);
            self.num_calls += 1;

            for num_later in (0..num_replies(&call)).rev() {
                self.num_replies += 1;
                let number = self.num_replies;
                let reply = Reply::new(Some(Number { number }))
                    .set_continues((num_later > 0).then_some(true));
                self.replies.extend(serde_json::to_vec(&reply).unwrap());
                self.replies.push(b'\0');
            }
        }
    }

    /// The room that the socket has for calls. That for replies is about the same.
    const ROOM: usize = 100;
}
