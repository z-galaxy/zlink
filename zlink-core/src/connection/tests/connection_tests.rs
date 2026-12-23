//! Tests for Connection-level functionality.

use crate::{Connection, test_utils::mock_socket::MockSocket};

#[tokio::test]
#[cfg(feature = "std")]
async fn peer_credentials_mock_socket() {
    use crate::connection::{Pid, Uid};

    // Get the expected credentials of the current process.
    // SAFETY: `getuid` has no preconditions, and can't fail.
    let expected_uid = Uid::from_raw(unsafe { libc::getuid() });
    let expected_pid = Pid::from_raw(std::process::id()).unwrap();

    // Create a mock socket with some dummy responses.
    let socket = MockSocket::with_responses(&[]);
    let mut connection = Connection::new(socket);

    // Get peer credentials - should return current process credentials.
    let creds = connection.peer_credentials().await.unwrap();

    // Verify we got the correct credentials.
    assert_eq!(
        creds.unix_user_id(),
        expected_uid,
        "UID should match current process"
    );

    // The mock socket returns the actual PID on every platform, even where a real socket does not
    // provide a PID.
    assert_eq!(
        creds.process_id(),
        Some(expected_pid),
        "PID should match current process"
    );

    // Save values for comparison.
    let uid1 = creds.unix_user_id();
    let pid1 = creds.process_id();

    // Verify caching works - calling again should return the same values.
    let creds2 = connection.peer_credentials().await.unwrap();
    assert_eq!(uid1, creds2.unix_user_id(), "Cached UID should match");
    assert_eq!(pid1, creds2.process_id(), "Cached PID should match");
}

#[tokio::test]
async fn no_reply_goes_out_after_a_message_that_breaks_the_protocol() {
    use crate::{Error, Reply};
    use futures_util::FutureExt;

    // Calls that break the protocol: one that isn't valid UTF-8, one that sets two flags, one with
    // a member that no vendor added, one without a method and one whose method isn't a string.
    for breaking in [
        &b"{\"method\":\"org.example.Add\",\"parameters\":{\"a\":3,\"note\":\"\xff\"}}"[..],
        br#"{"method":"org.example.Add","parameters":{"a":3,"b":4},"oneway":true,"more":true}"#,
        br#"{"method":"org.example.Add","parameters":{"a":3,"b":4},"extra":1}"#,
        br#"{"parameters":{"a":3,"b":4}}"#,
        br#"{"method":1,"parameters":{"a":3,"b":4}}"#,
    ] {
        // Each comes between two calls.
        let breaking = [breaking, b"\0"].concat();
        let reads: [&[u8]; 3] = [
            b"{\"method\":\"org.example.Add\",\"parameters\":{\"a\":1,\"b\":2}}\0",
            &breaking,
            b"{\"method\":\"org.example.Add\",\"parameters\":{\"a\":5,\"b\":6}}\0",
        ];
        let socket = MockSocket::with_reads(&reads, Vec::new()).writing_in_chunks(4);
        let mut conn = Connection::new(socket);

        let (call, _fds) = conn.receive_call::<Calculator>().await.unwrap();
        let Calculator::Add { a, b } = call.method();
        let reply = Reply::new(Some(Sum { sum: a + b }));
        // The send of the reply is cancelled once it has written some of it, which leaves the
        // rest queued.
        assert!(conn.send_reply(&reply, []).now_or_never().is_none());
        let written = conn.write().write_half().written_data().len();
        assert_ne!(written, 0);
        // Received as a `Value`, which takes any method and parameters, so that only what breaks
        // the protocol fails it.
        let result = conn.receive_call::<serde_json::Value>().await;
        assert!(
            matches!(result, Err(Error::InvalidUtf8(_) | Error::Json(_))),
            "{result:?}"
        );

        // Not even the call after it is received.
        let result = conn.receive_call::<Calculator>().await;
        assert!(
            matches!(result, Err(Error::ProtocolViolation)),
            "{result:?}"
        );
        let result = conn.send_reply(&reply, []).await;
        assert!(
            matches!(result, Err(Error::ProtocolViolation)),
            "{result:?}"
        );
        let result = conn.send_error(&AddError::Overflow, []).await;
        assert!(
            matches!(result, Err(Error::ProtocolViolation)),
            "{result:?}"
        );

        // Nor does the rest of the reply that was queued before it go out.
        let result = conn.flush().await;
        assert!(
            matches!(result, Err(Error::ProtocolViolation)),
            "{result:?}"
        );
        assert_eq!(conn.write().write_half().written_data().len(), written);
    }
}

#[tokio::test]
async fn no_call_goes_out_after_a_message_that_breaks_the_protocol() {
    use crate::{Call, Error};

    // A reply member that no vendor added.
    let socket = MockSocket::with_responses(&[
        r#"{"parameters":{"sum":3},"extra":1}"#,
        r#"{"parameters":{"sum":4}}"#,
    ]);
    let mut conn = Connection::new(socket);

    conn.send_call(&Call::new(Add { a: 1, b: 2 }), [])
        .await
        .unwrap();
    // A call enqueued before the reply to the first comes.
    conn.enqueue_call(&Call::new(Add { a: 3, b: 4 })).unwrap();
    let written = conn.write().write_half().written_data().len();
    assert_ne!(written, 0);
    let result = conn.receive_reply::<Sum, AddError>().await;
    assert!(matches!(result, Err(Error::Json(_))), "{result:?}");

    let call = Call::new(Add { a: 2, b: 2 });
    let result = conn.call_method::<_, Sum, AddError>(&call, []).await;
    assert!(
        matches!(result, Err(Error::ProtocolViolation)),
        "{result:?}"
    );
    let result = conn.send_call(&call, []).await;
    assert!(
        matches!(result, Err(Error::ProtocolViolation)),
        "{result:?}"
    );
    let result = conn.enqueue_call(&call);
    assert!(
        matches!(result, Err(Error::ProtocolViolation)),
        "{result:?}"
    );
    let result = conn.chain_call(&call, []).map(|_| ());
    assert!(
        matches!(result, Err(Error::ProtocolViolation)),
        "{result:?}"
    );
    let result = conn.chain_from_iter::<Add, _, _>([call]).map(|_| ());
    assert!(
        matches!(result, Err(Error::ProtocolViolation)),
        "{result:?}"
    );

    // Nor does the call enqueued before it.
    let result = conn.flush().await;
    assert!(
        matches!(result, Err(Error::ProtocolViolation)),
        "{result:?}"
    );
    assert_eq!(conn.write().write_half().written_data().len(), written);
}

#[tokio::test]
async fn call_method_fails_on_a_reply_that_continues_to_a_call_without_more() {
    use crate::{Call, Error};

    for reply in [
        r#"{"parameters":{"sum":3},"continues":true}"#,
        // Whatever the parameters.
        r#"{"parameters":{"total":3},"continues":true}"#,
    ] {
        let socket = MockSocket::with_responses(&[
            reply,
            r#"{"parameters":{"sum":4}}"#,
            r#"{"parameters":{"sum":100}}"#,
        ]);
        let mut conn = Connection::new(socket);

        let call = Call::new(Add { a: 1, b: 2 });
        let result = conn.call_method::<_, Sum, AddError>(&call, []).await;
        assert!(
            matches!(result, Err(Error::ProtocolViolation)),
            "{result:?}"
        );
        let written = conn.write().write_half().written_data().len();

        // The replies after it aren't taken for those to the next calls, which aren't sent.
        let call = Call::new(Add { a: 50, b: 50 });
        let result = conn.call_method::<_, Sum, AddError>(&call, []).await;
        assert!(
            matches!(result, Err(Error::ProtocolViolation)),
            "{result:?}"
        );
        assert_eq!(conn.write().write_half().written_data().len(), written);
    }
}

#[tokio::test]
async fn call_method_takes_replies_that_continue_to_a_call_with_more() {
    use crate::Call;

    let socket = MockSocket::with_responses(&[
        r#"{"parameters":{"sum":3},"continues":true}"#,
        r#"{"parameters":{"sum":4}}"#,
    ]);
    let mut conn = Connection::new(socket);

    let call = Call::new(Add { a: 1, b: 2 }).set_more(true);
    let (reply, _fds) = conn
        .call_method::<_, Sum, AddError>(&call, [])
        .await
        .unwrap();
    let reply = reply.unwrap();
    assert_eq!(reply.parameters(), Some(&Sum { sum: 3 }));
    assert_eq!(reply.continues(), Some(true));

    let (reply, _fds) = conn.receive_reply::<Sum, AddError>().await.unwrap();
    let reply = reply.unwrap();
    assert_eq!(reply.parameters(), Some(&Sum { sum: 4 }));
    assert_eq!(reply.continues(), None);
}

#[tokio::test]
async fn call_method_takes_an_error_reply_for_the_last() {
    use crate::Call;

    // An error reply ends its call, even one that says that it continues, which it mustn't.
    let socket = MockSocket::with_responses(&[
        r#"{"error":"org.example.Overflow","continues":true}"#,
        r#"{"parameters":{"sum":100}}"#,
    ]);
    let mut conn = Connection::new(socket);

    let call = Call::new(Add { a: 1, b: u32::MAX });
    let (reply, _fds) = conn
        .call_method::<_, Sum, AddError>(&call, [])
        .await
        .unwrap();
    assert_eq!(reply.unwrap_err(), AddError::Overflow);

    let call = Call::new(Add { a: 50, b: 50 });
    let (reply, _fds) = conn
        .call_method::<_, Sum, AddError>(&call, [])
        .await
        .unwrap();
    assert_eq!(reply.unwrap().parameters(), Some(&Sum { sum: 100 }));
}

#[tokio::test]
async fn call_method_returns_an_empty_reply_to_a_oneway_call() {
    use crate::Call;

    // The service doesn't answer the oneway call, only the one after it.
    let socket = MockSocket::with_responses(&[r#"{"parameters":{"sum":100}}"#]);
    let mut conn = Connection::new(socket);

    let call = Call::new(Add { a: 1, b: 2 }).set_oneway(true);
    let (reply, _fds) = conn
        .call_method::<_, Sum, AddError>(&call, [])
        .await
        .unwrap();
    let reply = reply.unwrap();
    assert_eq!(reply.parameters(), None);
    assert_eq!(reply.continues(), None);
    assert_eq!(
        conn.write().write_half().written_data(),
        b"{\"a\":1,\"b\":2,\"oneway\":true}\0"
    );

    let call = Call::new(Add { a: 50, b: 50 });
    let (reply, _fds) = conn
        .call_method::<_, Sum, AddError>(&call, [])
        .await
        .unwrap();
    assert_eq!(reply.unwrap().parameters(), Some(&Sum { sum: 100 }));
}

#[derive(Debug, serde::Serialize)]
struct Add {
    a: u32,
    b: u32,
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Sum {
    sum: u32,
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "error")]
enum AddError {
    #[serde(rename = "org.example.Overflow")]
    Overflow,
}

#[derive(Debug, serde::Deserialize)]
#[serde(tag = "method", content = "parameters")]
enum Calculator {
    #[serde(rename = "org.example.Add")]
    Add { a: u32, b: u32 },
}
