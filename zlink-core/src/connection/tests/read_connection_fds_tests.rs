//! Unit tests for ReadConnection file descriptor passing.
//!
//! Most of the connections receive file descriptors (see `receiving`), as those of the tests that
//! receive the ones that came with the data, wherever they came in it, would otherwise receive
//! none.

#![cfg(test)]

#[cfg(feature = "server")]
use crate::connection::Limits;
use crate::{
    Call,
    connection::{
        Connection,
        read_connection::{PendingFds, ReadConnection},
        rewind::Rewind,
        socket::{ReadHalf, ReadResult, Socket},
    },
    test_utils::{
        fds::{fd, peer_closed},
        mock_socket::MockSocket,
    },
};
use alloc::{collections::VecDeque, vec::Vec};
use serde::{Deserialize, Serialize};
use std::os::{fd::OwnedFd, unix::net::UnixStream};

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "method", content = "parameters")]
enum TestMethod {
    #[serde(rename = "org.example.Test")]
    Test { value: u32 },
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct TestReply {
    result: String,
}

#[tokio::test]
async fn receive_call_with_single_fd() {
    let (r_fd, _w_fd) = UnixStream::pair().unwrap();

    let call_json = r#"{"method":"org.example.Test","parameters":{"value":42}}"#;
    let fds = vec![vec![r_fd.into()]];

    let socket = MockSocket::new(&[call_json], fds);
    let (read, _write) = socket.split();
    let mut conn = receiving(read);

    let (call, received_fds) = conn.receive_call::<TestMethod>().await.unwrap();

    assert_eq!(call.method(), &TestMethod::Test { value: 42 });
    assert_eq!(received_fds.len(), 1);
}

#[tokio::test]
async fn receive_call_with_multiple_fds() {
    let (r1, _w1) = UnixStream::pair().unwrap();
    let (r2, _w2) = UnixStream::pair().unwrap();
    let (r3, _w3) = UnixStream::pair().unwrap();

    let call_json = r#"{"method":"org.example.Test","parameters":{"value":42}}"#;
    let fds = vec![vec![r1.into(), r2.into(), r3.into()]];

    let socket = MockSocket::new(&[call_json], fds);
    let (read, _write) = socket.split();
    let mut conn = receiving(read);

    let (call, received_fds) = conn.receive_call::<TestMethod>().await.unwrap();

    assert_eq!(call.method(), &TestMethod::Test { value: 42 });
    assert_eq!(received_fds.len(), 3);
}

#[tokio::test]
async fn receive_call_with_no_fds() {
    let call_json = r#"{"method":"org.example.Test","parameters":{"value":42}}"#;
    let fds = vec![vec![]];

    let socket = MockSocket::new(&[call_json], fds);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let (call, received_fds) = conn.receive_call::<TestMethod>().await.unwrap();

    assert_eq!(call.method(), &TestMethod::Test { value: 42 });
    assert!(received_fds.is_empty());
}

#[tokio::test]
async fn receive_multiple_calls_with_mixed_fds() {
    let (r1, _w1) = UnixStream::pair().unwrap();
    let (r2, _w2) = UnixStream::pair().unwrap();

    let call1 = r#"{"method":"org.example.Test","parameters":{"value":1}}"#;
    let call2 = r#"{"method":"org.example.Test","parameters":{"value":2}}"#;
    let call3 = r#"{"method":"org.example.Test","parameters":{"value":3}}"#;

    let fds = vec![vec![r1.into(), r2.into()]];

    let socket = MockSocket::new(&[call1, call2, call3], fds);
    let (read, _write) = socket.split();
    let mut conn = receiving(read);

    let (call, fds) = conn.receive_call::<TestMethod>().await.unwrap();
    assert_eq!(call.method(), &TestMethod::Test { value: 1 });
    assert_eq!(fds.len(), 2); // The FDs came with this call.

    let (call, fds) = conn.receive_call::<TestMethod>().await.unwrap();
    assert_eq!(call.method(), &TestMethod::Test { value: 2 });
    assert!(fds.is_empty());

    let (call, fds) = conn.receive_call::<TestMethod>().await.unwrap();
    assert_eq!(call.method(), &TestMethod::Test { value: 3 });
    assert!(fds.is_empty());
}

// The FDs of a call are sent along with its first byte, but the kernel may return them in a read
// that also returns other calls.
#[tokio::test]
async fn receive_calls_with_fds_among_other_calls() {
    let call4 = call(4);
    // Linux can return the data written before the FDs in the read that returns them, which ends
    // with the data written along with them.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let reads = [
        ([call(1), call(2)].concat(), vec![fd()]),
        ([&call(3), &call4[..10]].concat(), vec![fd(), fd()]),
        ([&call4[10..], &call(5)].concat(), vec![fd()]),
    ];
    // BSD-derived kernels start the read that returns the FDs with the data written along with them
    // and can return the data written after them in the same read.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let reads = [
        (call(1), vec![]),
        ([call(2), call(3)].concat(), vec![fd()]),
        (call4[..10].to_vec(), vec![fd(), fd()]),
        (call4[10..].to_vec(), vec![]),
        (call(5), vec![fd()]),
    ];
    let mut conn = receiving(ScriptedReadHalf(reads.into()));

    for (value, fd_count) in [(1, 0), (2, 1), (3, 0), (4, 2), (5, 1)] {
        let (call, fds) = conn.receive_call::<TestMethod>().await.unwrap();
        assert_eq!(call.method(), &TestMethod::Test { value });
        assert_eq!(fds.len(), fd_count, "FDs received with call {value}");
    }
}

// The FDs of a call that's only partially read when the call before it is received are returned
// with it once the rest of it is read.
#[tokio::test]
async fn receive_partially_read_call_with_fds() {
    let call2 = call(2);
    // Linux returns the FDs in the read that ends with the data written along with them, so the
    // buffer is moved to make room for the rest of the second call while the FDs are pending.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let reads = [
        ([call(1), call2[..10].to_vec()].concat(), vec![fd(), fd()]),
        (call2[10..].to_vec(), vec![]),
    ];
    // BSD-derived kernels start the read that returns the FDs with the data written along with
    // them.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let reads = [
        (call(1), vec![]),
        (call2[..10].to_vec(), vec![fd(), fd()]),
        (call2[10..].to_vec(), vec![]),
    ];
    let mut conn = receiving(ScriptedReadHalf(reads.into()));

    for (value, fd_count) in [(1, 0), (2, 2)] {
        let (call, fds) = conn.receive_call::<TestMethod>().await.unwrap();
        assert_eq!(call.method(), &TestMethod::Test { value });
        assert_eq!(fds.len(), fd_count, "FDs received with call {value}");
    }
}

/// File descriptors stay with their call if the server frees the memory of a large call that came
/// before it. Only Linux returns them in a read that starts with other calls.
#[cfg(all(feature = "server", any(target_os = "linux", target_os = "android")))]
#[tokio::test]
async fn fds_stay_with_their_call_as_the_buffer_shrinks() {
    use crate::connection::SMALL_BUFFER_SIZE;

    let mut large = call(1);
    large.splice(..0, vec![b' '; 2 * SMALL_BUFFER_SIZE]);
    let calls = [large, call(2), call(3)].concat();
    let (first, rest) = calls.split_at(calls.len() - 10);
    let fds = vec![vec![fd(), fd()]];
    let (read, _write) = MockSocket::with_reads(&[first, rest], fds).split();
    let mut conn = receiving(read);

    for (value, num_fds) in [(1, 0), (2, 0), (3, 2)] {
        let (call, fds) = conn.receive_call::<TestMethod>().await.unwrap();
        assert_eq!(call.method(), &TestMethod::Test { value });
        assert_eq!(fds.len(), num_fds, "file descriptors of call {value}");
        conn.shrink_buffer();
    }
}

/// File descriptors that come in the middle of a call, or with its end, are closed, and the
/// connection receives nothing after them.
#[tokio::test]
async fn receive_call_with_fds_after_its_start() {
    let call = call(1);
    for part in [&call[10..20], &call[10..]] {
        let (sent, kept) = UnixStream::pair().unwrap();
        let reads = [&call[..10], part];
        let (read, _write) =
            MockSocket::with_reads(&reads, vec![vec![], vec![sent.into()]]).split();
        let mut conn = receiving(read);

        for _ in 0..2 {
            let result = conn.receive_call::<TestMethod>().await;
            assert!(
                matches!(result, Err(crate::Error::ProtocolViolation)),
                "{result:?}"
            );
        }
        assert!(peer_closed(&kept));
    }
}

// What follows a message isn't necessarily another message, e.g. after a protocol upgrade. Linux
// returns the FDs in the read that ends with the data written along with them, so they're received
// with the reply here, but they're not the reply's: they're read from `into_read_half` along with
// that data. That holds even when the data is only NUL bytes, like the single byte commonly sent
// along with FDs.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[tokio::test]
async fn receive_reply_followed_by_nul_with_fds() {
    let reads = [(
        [&br#"{"parameters":{"result":"ok"}}"#[..], b"\0\0"].concat(),
        vec![fd()],
    )];
    let mut conn = receiving(ScriptedReadHalf(reads.into()));

    let (reply, fds) = conn.receive_reply::<TestReply, TestReply>().await.unwrap();
    assert_eq!(reply.unwrap().parameters().unwrap().result, "ok");
    assert!(fds.is_empty());

    let mut read = conn.into_read_half();
    assert_eq!(read_all(&mut read).await, [(b"\0".to_vec(), 1)]);
}

#[tokio::test]
async fn receive_reply_with_single_fd() {
    let (r_fd, _w_fd) = UnixStream::pair().unwrap();

    let reply_json = r#"{"parameters":{"result":"success"}}"#;
    let fds = vec![vec![r_fd.into()]];

    let socket = MockSocket::new(&[reply_json], fds);
    let (read, _write) = socket.split();
    let mut conn = receiving(read);

    let (reply, received_fds) = conn.receive_reply::<TestReply, TestReply>().await.unwrap();

    let reply = reply.unwrap();
    assert_eq!(reply.parameters().unwrap().result, "success");

    assert_eq!(received_fds.len(), 1);
}

#[tokio::test]
async fn receive_reply_with_multiple_fds() {
    let (r1, _w1) = UnixStream::pair().unwrap();
    let (r2, _w2) = UnixStream::pair().unwrap();

    let reply_json = r#"{"parameters":{"result":"success"}}"#;
    let fds = vec![vec![r1.into(), r2.into()]];

    let socket = MockSocket::new(&[reply_json], fds);
    let (read, _write) = socket.split();
    let mut conn = receiving(read);

    let (reply, received_fds) = conn.receive_reply::<TestReply, TestReply>().await.unwrap();

    let reply = reply.unwrap();
    assert_eq!(reply.parameters().unwrap().result, "success");
    assert_eq!(received_fds.len(), 2);
}

#[tokio::test]
async fn receive_reply_with_no_fds() {
    let reply_json = r#"{"parameters":{"result":"success"}}"#;
    let fds = vec![vec![]];

    let socket = MockSocket::new(&[reply_json], fds);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let (reply, received_fds) = conn.receive_reply::<TestReply, TestReply>().await.unwrap();

    let reply = reply.unwrap();
    assert_eq!(reply.parameters().unwrap().result, "success");
    assert!(received_fds.is_empty());
}

#[tokio::test]
async fn receive_call_malformed_json() {
    let (r_fd, _w_fd) = UnixStream::pair().unwrap();

    let malformed = r#"{"method":"org.example.Test","parameters":"#;
    let fds = vec![vec![r_fd.into()]];

    let socket = MockSocket::new(&[malformed], fds);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let result = conn.receive_call::<TestMethod>().await;
    assert!(matches!(result, Err(crate::Error::Json(_))));
}

#[tokio::test]
async fn receive_call_large_message() {
    let (r_fd, _w_fd) = UnixStream::pair().unwrap();

    let large_value = 1000000u32;
    let call_json = format!(
        r#"{{"method":"org.example.Test","parameters":{{"value":{}}}}}"#,
        large_value
    );

    let fds = vec![vec![r_fd.into()]];

    let socket = MockSocket::new(&[&call_json], fds);
    let (read, _write) = socket.split();
    let mut conn = receiving(read);

    let (call, received_fds) = conn.receive_call::<TestMethod>().await.unwrap();

    assert_eq!(call.method(), &TestMethod::Test { value: large_value });
    assert_eq!(received_fds.len(), 1);
}

#[tokio::test]
async fn fd_validity_after_receive() {
    use std::io::{Read, Write};

    let (r_fd, mut w_fd) = UnixStream::pair().unwrap();

    w_fd.write_all(b"test data").unwrap();

    let call_json = r#"{"method":"org.example.Test","parameters":{"value":42}}"#;
    let fds = vec![vec![r_fd.into()]];

    let socket = MockSocket::new(&[call_json], fds);
    let (read_half, _write) = socket.split();
    let mut conn = receiving(read_half);

    let (_call, received_fds) = conn.receive_call::<TestMethod>().await.unwrap();

    let mut buf = [0u8; 9];
    UnixStream::from(received_fds.into_iter().next().unwrap())
        .read_exact(&mut buf)
        .unwrap();
    assert_eq!(&buf, b"test data");
}

#[tokio::test]
async fn receive_call_with_max_fds() {
    let mut fds_vec = Vec::new();
    for _ in 0..10 {
        let (r, _w) = UnixStream::pair().unwrap();
        fds_vec.push(r.into());
    }

    let call_json = r#"{"method":"org.example.Test","parameters":{"value":42}}"#;
    let fds = vec![fds_vec];

    let socket = MockSocket::new(&[call_json], fds);
    let (read, _write) = socket.split();
    let mut conn = receiving(read);

    let (_call, received_fds) = conn.receive_call::<TestMethod>().await.unwrap();
    assert_eq!(received_fds.len(), 10);
}

#[tokio::test]
async fn receive_call_backward_compat_regular_receive() {
    let (r_fd, _w_fd) = UnixStream::pair().unwrap();

    let call_json = r#"{"method":"org.example.Test","parameters":{"value":42}}"#;
    let fds = vec![vec![r_fd.into()]];

    let socket = MockSocket::new(&[call_json], fds);
    let (read, _write) = socket.split();
    let mut conn = ReadConnection::new(read, 0);

    let (call, _fds) = conn.receive_call::<TestMethod>().await.unwrap();

    assert_eq!(call.method(), &TestMethod::Test { value: 42 });
}

#[tokio::test]
async fn mixed_receive_call_and_receive_call() {
    let (r1, _w1) = UnixStream::pair().unwrap();

    let call1 = r#"{"method":"org.example.Test","parameters":{"value":1}}"#;
    let call2 = r#"{"method":"org.example.Test","parameters":{"value":2}}"#;

    let fds = vec![vec![r1.into()], vec![]];

    let socket = MockSocket::new(&[call1, call2], fds);
    let (read, _write) = socket.split();
    let mut conn = receiving(read);

    let (call, fds) = conn.receive_call::<TestMethod>().await.unwrap();
    assert_eq!(call.method(), &TestMethod::Test { value: 1 });
    assert_eq!(fds.len(), 1);

    let (call, _fds) = conn.receive_call::<TestMethod>().await.unwrap();
    assert_eq!(call.method(), &TestMethod::Test { value: 2 });
}

#[tokio::test]
async fn receive_reply_error_with_fds() {
    use crate::ReplyError;

    #[derive(Debug, ReplyError)]
    #[zlink(interface = "org.example")]
    enum TestError {
        NotFound { code: i32 },
    }

    let (r_fd, _w_fd) = UnixStream::pair().unwrap();

    let error_json = r#"{"error":"org.example.NotFound","parameters":{"code":404}}"#;
    let fds = vec![vec![r_fd.into()]];

    let socket = MockSocket::new(&[error_json], fds);
    let (read, _write) = socket.split();
    let mut conn = receiving(read);

    let (reply, received_fds) = conn.receive_reply::<TestReply, TestError>().await.unwrap();

    assert!(reply.is_err());
    assert!(matches!(
        reply.unwrap_err(),
        TestError::NotFound { code: 404 }
    ));
    assert_eq!(received_fds.len(), 1);
}

// Linux returns the FDs in the read that ends with the data written along with them. When that's
// the data of another protocol following a reply, the FDs are received before the reply is
// returned. They're then read from `into_read_half` along with the byte that came with them, alone,
// so that it's the last byte of the read as on Linux, as well as the first one as elsewhere.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[tokio::test]
async fn into_read_half_returns_unreceived_fds() {
    let reads = [
        (br#"{"parameters":"#.to_vec(), vec![fd()]),
        (
            [&br#"{"result":"ok"}}"#[..], b"\0raw"].concat(),
            vec![fd(), fd()],
        ),
    ];
    let mut conn = receiving(ScriptedReadHalf(reads.into()));

    let (reply, fds) = conn.receive_reply::<TestReply, TestReply>().await.unwrap();
    assert_eq!(reply.unwrap().parameters().unwrap().result, "ok");
    assert_eq!(fds.len(), 1);

    let mut read = conn.into_read_half();
    assert_eq!(
        read_all(&mut read).await,
        [(b"ra".to_vec(), 0), (b"w".to_vec(), 2)]
    );
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[tokio::test]
async fn rewind_into_parts_returns_unreturned_fds() {
    let reads = [(
        [&br#"{"parameters":{"result":"ok"}}"#[..], b"\0raw"].concat(),
        vec![fd(), fd()],
    )];
    let mut conn = receiving(ScriptedReadHalf(reads.into()));

    let (reply, fds) = conn.receive_reply::<TestReply, TestReply>().await.unwrap();
    assert_eq!(reply.unwrap().parameters().unwrap().result, "ok");
    assert!(fds.is_empty());

    let ((_socket, data), fds) = conn.into_read_half().into_parts();
    assert_eq!(data, b"raw");
    assert_eq!(fds.len(), 2);
}

/// A connection receives no file descriptors unless it's set to: it reads without room for them,
/// which closes them.
#[tokio::test]
async fn connection_receives_no_fds_by_default() {
    let (sent, kept) = UnixStream::pair().unwrap();
    let call = r#"{"method":"org.example.Test","parameters":{"value":42}}"#;
    let (read, _write) = MockSocket::new(&[call], vec![vec![sent.into()]]).split();
    let mut conn = ReadConnection::new(read, 0);

    let (call, fds) = conn.receive_call::<TestMethod>().await.unwrap();
    assert_eq!(call.method(), &TestMethod::Test { value: 42 });
    assert!(fds.is_empty());
    assert_eq!(conn.read_half().reads_without_fds(), [0]);
    assert!(peer_closed(&kept));
}

/// The reply to a call that returns file descriptors comes with them, and the reply to one that
/// doesn't, without them, as `Connection::call_method` receives them.
#[tokio::test]
async fn reply_comes_with_fds_if_its_call_returns_them() {
    let (sent, kept) = UnixStream::pair().unwrap();
    let reply = r#"{"parameters":{"result":"ok"}}"#;
    let socket = MockSocket::new(&[reply, reply], vec![vec![fd()], vec![sent.into()]]);
    let mut conn = Connection::new(socket);

    let call = Call::new(TestMethod::Test { value: 1 }).set_return_fds(true);
    let (reply, fds) = conn
        .call_method::<_, TestReply, TestReply>(&call, vec![])
        .await
        .unwrap();
    assert_eq!(reply.unwrap().parameters().unwrap().result, "ok");
    assert_eq!(fds.len(), 1);

    let call = Call::new(TestMethod::Test { value: 2 });
    let (reply, fds) = conn
        .call_method::<_, TestReply, TestReply>(&call, vec![])
        .await
        .unwrap();
    assert_eq!(reply.unwrap().parameters().unwrap().result, "ok");
    assert!(fds.is_empty());
    assert_eq!(conn.read().read_half().reads_without_fds(), [1]);
    assert!(peer_closed(&kept));
}

/// The reply that confirms an upgrade comes without file descriptors unless its call returns them,
/// but the connection reads it with room for them, and keeps those of the data of the protocol that
/// it's upgraded to, which may come in the same read.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[tokio::test]
async fn upgrade_keeps_the_fds_of_what_follows_its_reply() {
    let (sent, kept) = UnixStream::pair().unwrap();
    let reads = [
        (br#"{"parameters":"#.to_vec(), vec![sent.into()]),
        (
            [&br#"{"result":"ok"}}"#[..], b"\0raw"].concat(),
            vec![fd(), fd()],
        ),
    ];
    let mut conn = ReadConnection::new(ScriptedReadHalf(reads.into()), 0);
    let call = Call::new(TestMethod::Test { value: 1 }).set_upgrade(true);

    let (reply, fds) = conn
        .receive_reply_to::<TestReply, TestReply>(
            false,
            crate::connection::read_connection::ExpectedFds::of(&call),
        )
        .await
        .unwrap();
    assert_eq!(reply.unwrap().parameters().unwrap().result, "ok");
    assert!(fds.is_empty());
    assert!(peer_closed(&kept));

    let mut read = conn.into_read_half();
    assert_eq!(
        read_all(&mut read).await,
        [(b"ra".to_vec(), 0), (b"w".to_vec(), 2)]
    );
}

/// The file descriptors of a call count towards the limit of the server from when the connection
/// reads them until the service is done with the call.
#[cfg(feature = "server")]
#[tokio::test]
async fn fds_of_a_call_count_until_the_service_is_done_with_it() {
    let mut limits = Limits::with_max_fds(16);
    assert_eq!(limits.room(), 12);
    let reads = [
        (call(1)[..10].to_vec(), vec![fd(), fd(), fd()]),
        (call(1)[10..].to_vec(), vec![]),
        (call(2), vec![fd()]),
        (call(3)[..10].to_vec(), vec![fd(), fd()]),
    ];
    let mut conn = receiving(ScriptedReadHalf(reads.into()));
    // The connection itself takes up two.
    conn.set_usage(limits.new_usage(None));
    assert_eq!(limits.room(), 10);

    conn.fill().await.unwrap();
    assert_eq!(limits.room(), 7);
    conn.receive_call::<TestMethod>().await.unwrap();
    // The server can read ahead while the service still has them. It does so while a stream of
    // replies lasts.
    conn.fill().await.unwrap();
    assert_eq!(limits.room(), 6);
    // The service is done with the first call now.
    conn.count_fds();
    assert_eq!(limits.room(), 9);
    conn.receive_call::<TestMethod>().await.unwrap();
    conn.count_fds();
    assert_eq!(limits.room(), 10);

    // The client leaves in the middle of the third call.
    conn.fill().await.unwrap_err();
    assert_eq!(limits.room(), 8);
    let _ = conn.take_usage();
    assert_eq!(limits.room(), 12);
}

/// A connection receives nothing after a call with more file descriptors than its server has room
/// for. These are closed.
#[cfg(feature = "server")]
#[tokio::test]
async fn call_whose_fds_go_over_the_limit_fails() {
    let mut limits = Limits::with_max_fds(16);
    let (sent, kept) = UnixStream::pair().unwrap();
    let mut fds: Vec<_> = (0..10).map(|_| fd()).collect();
    fds.push(sent.into());
    let reads = [(call(1), fds), (call(2), vec![])];
    let mut conn = receiving(ScriptedReadHalf(reads.into()));
    conn.set_usage(limits.new_usage(None));

    let error = conn.receive_call::<TestMethod>().await.unwrap_err();
    let crate::Error::Io(error) = error else {
        panic!("unexpected error: {error:?}");
    };
    assert_eq!(error.raw_os_error(), Some(libc::EMFILE));
    assert!(peer_closed(&kept));
    let error = conn.receive_call::<TestMethod>().await.unwrap_err();
    assert!(matches!(error, crate::Error::ProtocolViolation));
}

/// The file descriptors that a connection received before a server serves it count too, even if
/// they go over the limit.
#[cfg(feature = "server")]
#[tokio::test]
async fn fds_that_a_connection_has_already_count() {
    let mut limits = Limits::with_max_fds(16);
    let reads = [(call(1), (0..20).map(|_| fd()).collect())];
    let mut conn = receiving(ScriptedReadHalf(reads.into()));
    conn.fill().await.unwrap();

    conn.set_usage(limits.new_usage(None));
    assert_eq!(limits.room(), 0);
    let (_, fds) = conn.receive_call::<TestMethod>().await.unwrap();
    assert_eq!(fds.len(), 20);
    conn.count_fds();
    assert_eq!(limits.room(), 10);
}

/// A read without file descriptors returns the data alone, and closes the file descriptors that
/// come with it, which the default implementation reads with `ReadHalf::read`.
#[tokio::test]
async fn read_without_fds_closes_them() {
    let (sent, kept) = UnixStream::pair().unwrap();
    let mut read = ScriptedReadHalf([(b"raw".to_vec(), vec![sent.into()])].into());

    let mut buf = [0; 64];
    let result = read.read_without_fds(&mut buf).await.unwrap();
    assert_eq!(&buf[..result.bytes_read()], b"raw");
    assert!(result.fds().is_empty());
    assert!(peer_closed(&kept));
}

/// So does one of the data that a connection read but didn't receive.
#[tokio::test]
async fn rewind_reads_without_fds_close_them() {
    let (sent, kept) = UnixStream::pair().unwrap();
    let pending = PendingFds {
        pos: 1,
        fds: vec![sent.into()],
    };
    let mut read = Rewind::new(
        ScriptedReadHalf([(b"more".to_vec(), vec![fd()])].into()),
        b"raw".to_vec(),
        [pending].into(),
    );

    let mut buf = [0; 64];
    let mut data = Vec::new();
    loop {
        let result = read.read_without_fds(&mut buf).await.unwrap();
        if result.bytes_read() == 0 {
            break;
        }
        assert!(result.fds().is_empty());
        data.extend_from_slice(&buf[..result.bytes_read()]);
    }
    assert_eq!(data, b"rawmore");
    assert!(peer_closed(&kept));
}

/// The read half that a connection is consumed into has the socket refuse file descriptors, or take
/// them again.
#[test]
fn rewind_sets_whether_the_socket_passes_fds() {
    for pass in [false, true] {
        let read = Rewind::new(PassFds::default(), Vec::new(), VecDeque::new());
        read.set_pass_fds(pass).unwrap();
        let ((socket, _), _) = read.into_parts();
        assert_eq!(socket.0.get(), Some(pass));
    }
}

/// A connection reading from `read` that receives file descriptors.
fn receiving<R>(read: R) -> ReadConnection<R>
where
    R: ReadHalf,
{
    let mut conn = ReadConnection::new(read, 0);
    conn.set_receive_fds(true);

    conn
}

/// A call to `org.example.Test` with `value`, as it's sent over the socket.
fn call(value: u32) -> Vec<u8> {
    let mut call =
        format!(r#"{{"method":"org.example.Test","parameters":{{"value":{value}}}}}"#).into_bytes();
    call.push(b'\0');

    call
}

/// The data and the number of FDs of each read from `read`, until the end of the data.
#[cfg(any(target_os = "linux", target_os = "android"))]
async fn read_all<R>(read: &mut R) -> Vec<(Vec<u8>, usize)>
where
    R: ReadHalf,
{
    let mut buf = [0; 64];
    let mut reads = Vec::new();
    loop {
        let result = read.read(&mut buf).await.unwrap();
        let bytes_read = result.bytes_read();
        if bytes_read == 0 {
            return reads;
        }
        reads.push((buf[..bytes_read].to_vec(), result.fds().len()));
    }
}

/// A read half returning the given data and FDs, in the given chunks.
///
/// This allows emulating how the kernel splits the data written by the peer into reads.
#[derive(Debug)]
struct ScriptedReadHalf(VecDeque<(Vec<u8>, Vec<OwnedFd>)>);

impl ReadHalf for ScriptedReadHalf {
    async fn read(&mut self, buf: &mut [u8]) -> crate::Result<ReadResult> {
        let Some((data, fds)) = self.0.pop_front() else {
            return Ok(ReadResult::new(0));
        };
        buf[..data.len()].copy_from_slice(&data);

        Ok(ReadResult::new(data.len()).set_fds(fds))
    }
}

/// A read half that keeps what it was last set to pass, and reads nothing.
#[derive(Debug, Default)]
struct PassFds(core::cell::Cell<Option<bool>>);

impl ReadHalf for PassFds {
    async fn read(&mut self, _buf: &mut [u8]) -> crate::Result<ReadResult> {
        Ok(ReadResult::new(0))
    }

    fn set_pass_fds(&self, pass: bool) -> crate::Result<()> {
        self.0.set(Some(pass));

        Ok(())
    }
}
