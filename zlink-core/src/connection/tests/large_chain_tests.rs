//! Tests of chains of calls that don't fit the buffers of the socket, and whose replies don't
//! either.

#![cfg(test)]

use super::poll_times;
#[cfg(feature = "std")]
use crate::test_utils::fds::fd;
use crate::{
    Call, Error,
    connection::{
        Chain, Connection, RecvResult,
        socket::{ReadHalf, ReadResult, Socket, WriteHalf},
    },
    reply::{self, Reply},
    test_utils::mock_socket::MockSocket,
    varlink_service,
};
use alloc::{rc::Rc, string::ToString, vec::Vec};
use core::{
    cell::RefCell,
    future::poll_fn,
    iter::{once, repeat_n},
    pin::pin,
    task::Poll,
};
use futures_util::{StreamExt, pending};
use serde::{Deserialize, Serialize};
#[cfg(feature = "std")]
use std::os::fd::AsFd;

/// A chain gets all of its replies, whichever kinds of calls it has, and however many calls were
/// made before it.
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

/// All of the calls of a chain are sent once the stream of its replies ends without an error, even
/// the `oneway` ones after the last one that gets a reply.
#[test]
fn chain_is_sent_once_its_stream_ends() {
    let mut conn = Connection::new(ServiceSocket::default());

    let oneway = call().set_oneway(true);
    let calls = repeat_n(call(), NUM_CALLS).chain(repeat_n(oneway, NUM_CALLS));
    let numbers = complete(get_chain(&mut conn, calls));
    assert!(numbers.into_iter().eq(1..=NUM_CALLS));
    assert_eq!(num_sent(&conn), 2 * NUM_CALLS);
}

/// All of the calls of a chain are sent if the replies are ignored, even those after a call that
/// the service refuses with an error of the `org.varlink.service` interface. The first of these
/// errors is returned, unless a write fails.
#[test]
fn chain_whose_replies_are_ignored_is_sent() {
    let service = Rc::<RefCell<Service>>::default();
    let mut conn = Connection::new(ServiceSocket(service.clone()));
    let mut send = |max_calls| {
        service.borrow_mut().refuses = true;
        service.borrow_mut().max_calls = max_calls;
        let calls = repeat_n(call(), NUM_CALLS);

        complete(chain(&mut conn, calls).send_ignore_replies()).unwrap_err()
    };

    assert_eq!(send(None).to_string(), "Method not found: 1");
    assert_eq!(service.borrow().num_calls, NUM_CALLS);

    let error = send(Some(NUM_CALLS + 10));
    assert!(matches!(error, Error::SocketWrite), "{error:?}");
}

/// The socket is flushed once for a chain, after all of its calls are written, however long the
/// replies take to come.
#[test]
fn chain_is_flushed_once() {
    for num_calls in [1, NUM_CALLS] {
        let mut conn = Connection::new(ServiceSocket::default());

        let numbers = complete(get_chain(&mut conn, repeat_n(call(), num_calls)));
        assert!(numbers.into_iter().eq(1..=num_calls));
        assert_eq!(conn.write().write_half().0.borrow().num_flushes, 1);
    }
}

/// The future that sends a chain of `oneway` calls alone, which get no reply to wait for, sends all
/// of them, and leaves the replies to earlier calls to be received.
#[test]
fn oneway_chain_is_sent_at_once() {
    let mut conn = Connection::new(ServiceSocket::default());

    conn.enqueue_call(&call()).unwrap();
    let calls = repeat_n(call().set_oneway(true), NUM_CALLS);
    let _ = complete(chain(&mut conn, calls).send::<Number, ()>()).unwrap();
    assert_eq!(num_sent(&conn), NUM_CALLS + 1);
    assert_eq!(number(complete(conn.receive_reply())), 1);
}

/// Wherever the future that sends a chain, or the stream of its replies, is dropped, the rest of
/// its calls is sent before the next one, and each of them once.
#[test]
fn dropped_chain_is_sent_with_the_next_call() {
    for num_polls in 1..1000 {
        let mut conn = Connection::new(ServiceSocket::default());

        let calls = repeat_n(call(), NUM_CALLS);
        let answered = poll_times(get_chain(&mut conn, calls), num_polls).is_some();
        assert_eq!(complete(get_chain(&mut conn, [call()])), [NUM_CALLS + 1]);
        assert_eq!(num_sent(&conn), NUM_CALLS + 1, "{num_polls}");

        if answered {
            // It waited many times.
            assert!(num_polls > 10);

            return;
        }
    }
    panic!("the chain was never answered");
}

/// The future that sends a chain doesn't take the replies to earlier calls for those to the chain:
/// it completes only once the chain is sent, or a part of it that has been answered.
#[test]
fn chain_is_sent_after_unreceived_replies() {
    let mut conn = Connection::new(ServiceSocket::default());

    for _ in 0..NUM_CALLS {
        conn.enqueue_call(&call()).unwrap();
    }
    // This leaves the calls after the first ones waiting for room, and the replies that came with
    // the first one in the buffer of the connection.
    assert!(poll_times(conn.flush(), 10).is_none());
    assert_eq!(number(complete(conn.receive_reply())), 1);

    let _ = complete(chain(&mut conn, [call()]).send::<Number, ()>()).unwrap();
    assert_eq!(num_sent(&conn), NUM_CALLS + 1);
}

/// The future that sends a chain sends all of it, and receives nothing, if the socket has room.
#[test]
fn chain_that_fits_the_socket_is_sent_before_its_replies_are_received() {
    let mut conn = Connection::new(MockSocket::with_responses(&[REPLY; 2]));

    let _ = complete(chain(&mut conn, [call(), call()]).send::<Number, ()>()).unwrap();
    let written = conn.write().write_half().written_data();
    assert_eq!(written.iter().filter(|b| **b == b'\0').count(), 2);
    assert_eq!(conn.read().read_half().messages_remaining(), 2);
}

/// If a write fails, so does the chain, whether it only has `oneway` calls left to send or not, and
/// even though the connection doesn't end. The calls that weren't sent are sent before the next
/// one.
#[test]
fn chain_fails_once_a_write_does() {
    for (max_calls, oneway) in [(0, false), (1, false), (10, false), (10, true)] {
        let service = Rc::<RefCell<Service>>::default();
        let mut conn = Connection::new(ServiceSocket(service.clone()));

        service.borrow_mut().max_calls = Some(max_calls);
        let later_calls = repeat_n(call().set_oneway(oneway), NUM_CALLS);
        let (numbers, error) = fail(chain(&mut conn, once(call()).chain(later_calls)));
        assert!(numbers.iter().copied().eq(1..=numbers.len()));
        assert!(matches!(error, Error::SocketWrite), "{error:?}");

        service.borrow_mut().max_calls = None;
        let num_replies = if oneway { 1 } else { NUM_CALLS + 1 };
        assert_eq!(complete(get_chain(&mut conn, [call()])), [num_replies + 1]);
        assert_eq!(num_sent(&conn), NUM_CALLS + 2);
    }
}

/// If a flush of the socket fails, so does the chain, even though all of the calls were written: a
/// socket can buffer them, so that the service never gets them, nor replies.
#[test]
fn chain_fails_once_a_flush_does() {
    let service = Service {
        flushes_fail: true,
        ..Default::default()
    };
    let mut conn = Connection::new(ServiceSocket(Rc::new(RefCell::new(service))));

    let error = complete(chain(&mut conn, [call()]).send::<Number, ()>()).unwrap_err();
    assert!(matches!(error, Error::SocketWrite), "{error:?}");
    assert_eq!(num_sent(&conn), 1);
}

/// If the connection ends while calls wait for room, that's an error, after the replies that came.
#[test]
fn chain_fails_once_the_connection_ends() {
    for num_replies in 0..3 {
        let responses: Vec<_> = repeat_n(REPLY, num_replies).collect();
        let socket = MockSocket::with_responses(&responses).stalling_after(10);
        let mut conn = Connection::new(socket);

        let (numbers, error) = fail(chain(&mut conn, repeat_n(call(), 3)));
        assert!(numbers.into_iter().eq(repeat_n(1, num_replies)));
        assert!(matches!(error, Error::UnexpectedEof), "{error:?}");
    }
}

/// The replies that come while calls wait for room, to the future that sends the chain and then to
/// the stream, are read with room for file descriptors if their calls return some, and without any
/// otherwise. So is the reply to an earlier call, as the same read can return the first of these.
#[cfg(feature = "std")]
#[test]
fn replies_that_come_while_calls_wait_keep_their_fds() {
    for return_fds in [true, false] {
        let fds = alloc::vec![Vec::new(), alloc::vec![fd()], alloc::vec![fd()]];
        let mut conn = Connection::new(MockSocket::new(&[REPLY; 3], fds).stalling_after(10));

        conn.enqueue_call(&call()).unwrap();
        {
            let calls = repeat_n(call().set_return_fds(return_fds), 2);
            let replies = complete(chain(&mut conn, calls).send::<Number, ()>());
            let mut replies = pin!(replies.unwrap());
            for _ in 0..2 {
                let (_, fds) = complete(replies.next()).unwrap().unwrap();
                assert_eq!(fds.len(), usize::from(return_fds));
            }
        }
        let without_fds: &[_] = if return_fds { &[] } else { &[0, 1, 2] };
        assert_eq!(conn.read().read_half().reads_without_fds(), without_fds);
    }
}

/// Makes `calls` in a chain, and returns the numbers in the replies.
async fn get_chain<Calls>(conn: &mut Connection<ServiceSocket>, calls: Calls) -> Vec<usize>
where
    Calls: IntoIterator<Item = Call<Method>>,
{
    let replies = chain(conn, calls).send::<Number, ()>().await.unwrap();

    replies.map(number).collect().await
}

/// Sends `chain`, which fails, and returns the numbers in the replies that come before the error.
fn fail<S>(chain: Chain<'_, S>) -> (Vec<usize>, Error)
where
    S: Socket,
{
    let mut replies = match complete(chain.send::<Number, ()>()) {
        Ok(replies) => pin!(replies),
        Err(e) => return (Vec::new(), e),
    };
    let mut numbers = Vec::new();
    loop {
        let reply = complete(replies.next()).unwrap();
        if let Err(e) = reply {
            assert!(complete(replies.next()).is_none());

            return (numbers, e);
        }
        numbers.push(number(reply));
    }
}

/// A chain of `calls`, which isn't sent yet.
fn chain<S, Calls>(conn: &mut Connection<S>, calls: Calls) -> Chain<'_, S>
where
    S: Socket,
    Calls: IntoIterator<Item = Call<Method>>,
{
    conn.chain_from_iter::<Method, _, _>(calls).unwrap()
}

/// The number in `reply`.
fn number(reply: crate::Result<RecvResult<reply::Result<Number, ()>>>) -> usize {
    let reply = reply.unwrap();
    #[cfg(feature = "std")]
    let (reply, _fds) = reply;

    reply.unwrap().into_parameters().unwrap().number
}

/// Polls `future` until it completes, and fails if it doesn't, as when the connection and its peer
/// wait for each other.
fn complete<F>(future: F) -> F::Output
where
    F: Future,
{
    poll_times(future, 1000).unwrap()
}

/// The number of calls that were written to the socket of `conn`.
fn num_sent(conn: &Connection<ServiceSocket>) -> usize {
    let service = conn.write().write_half().0.borrow();
    let num_unread = service.calls.iter().filter(|b| **b == b'\0').count();

    service.num_calls + num_unread
}

fn call() -> Call<Method> {
    Call::new(Method::Get)
}

/// How many calls the tests make, which is many more than fit a [`ServiceSocket`].
const NUM_CALLS: usize = 100;

const REPLY: &str = r#"{"parameters":{"number":1}}"#;

/// A socket whose peer is a [`Service`], which runs while the connection waits. Each read and each
/// write waits at first, even if the socket has data or room. The socket doesn't wake the task that
/// waits, which has to poll it again and again.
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
        pending!();
        poll_fn(|_| {
            let mut service = self.0.borrow_mut();
            let len = buf.len().min(service.replies.len());
            if len == 0 {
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
        pending!();
        poll_fn(|_| {
            let mut service = self.0.borrow_mut();
            if service
                .max_calls
                .is_some_and(|max| service.num_calls >= max)
            {
                return Poll::Ready(Err(Error::SocketWrite));
            }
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

    async fn flush(&mut self) -> crate::Result<()> {
        let mut service = self.0.borrow_mut();
        if service.flushes_fail {
            return Err(Error::SocketWrite);
        }
        service.num_flushes += 1;

        Ok(())
    }
}

/// The peer of the connection: a service that reads no more calls until there's room for its
/// replies, as `Server` does. It numbers the replies in their order.
#[derive(Debug, Default)]
struct Service {
    /// The calls in the socket, which the service hasn't read yet.
    calls: Vec<u8>,
    /// The replies in the socket, which the connection hasn't read yet.
    replies: Vec<u8>,
    num_calls: usize,
    num_replies: usize,
    num_flushes: usize,
    /// The number of calls after which writes fail, if they do so.
    max_calls: Option<usize>,
    /// Whether the socket buffers the calls that are written to it, and fails to flush them.
    flushes_fail: bool,
    /// Whether the service answers each call with an error, whose method is the number of the
    /// reply.
    refuses: bool,
}

impl Service {
    /// Answers the calls that came, for as long as there's room for the replies.
    fn run(&mut self) {
        while !self.flushes_fail && self.replies.len() < Self::ROOM {
            let Some(end) = self.calls.iter().position(|b| *b == b'\0') else {
                break;
            };
            let call = serde_json::from_slice(&self.calls[..end]).unwrap();
            self.calls.drain(..=end);
            self.num_calls += 1;

            for num_later in (0..num_replies(&call)).rev() {
                self.num_replies += 1;
                let number = self.num_replies;
                let reply = if self.refuses {
                    let method = number.to_string().into();
                    serde_json::to_vec(&varlink_service::Error::MethodNotFound { method })
                } else {
                    let reply = Reply::new(Some(Number { number }));
                    serde_json::to_vec(&reply.set_continues((num_later > 0).then_some(true)))
                };
                self.replies.extend(reply.unwrap());
                self.replies.push(b'\0');
            }
        }
    }

    /// The room that the socket has for calls. That for replies is about the same.
    const ROOM: usize = 100;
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
