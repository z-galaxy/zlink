//! Unit tests for the memory that the messages of the connections of a server can take up.

#![cfg(test)]

use alloc::vec::Vec;

use crate::{
    connection::{Connection, Limits, MAX_CALL_SIZE},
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

/// A connection whose peer sends `reads`, each of which a read returns, and nothing more.
fn sending(reads: &[&[u8]]) -> Connection<MockSocket> {
    let socket = MockSocket::with_reads(
        reads,
        #[cfg(feature = "std")]
        vec![],
    );

    Connection::new(socket.staying_open())
}
