//! Test that file descriptors reach the receiver along with the message they were sent with.

#![cfg(feature = "server")]

use std::{
    fs::File,
    io,
    os::fd::{AsRawFd, OwnedFd},
};

use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use zlink::{Call, Listener};

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix;
#[cfg(feature = "tokio")]
use zlink::tokio::unix;
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix;

#[tokio::test]
async fn fds_arrive_with_their_call() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("fd-passing.sock");
    let mut listener = unix::bind(&path).unwrap();
    let mut client = unix::connect(&path).await.unwrap();
    let mut server = listener.accept().await.unwrap().unwrap();
    server.read_mut().set_receive_fds(true);

    // Send all the calls before the server reads any of them, so the kernel is free to return
    // several of them in one read, including calls sent along with FDs, the way it does when the
    // receiver falls behind.
    client.send_call(&call(0), vec![]).await.unwrap();
    client.send_call(&call(1), vec![fd().into()]).await.unwrap();
    client.send_call(&call(2), vec![]).await.unwrap();
    client
        .chain_call(&call(3), vec![])
        .unwrap()
        .append(&call(4), vec![fd().into(), fd().into()])
        .unwrap()
        .append(&call(5), vec![])
        .unwrap()
        .append(&call(6), vec![fd().into()])
        .unwrap()
        .send_ignore_replies()
        .await
        .unwrap();

    for (n, fd_count) in [(0, 0), (1, 1), (2, 0), (3, 0), (4, 2), (5, 0), (6, 1)] {
        let (call, fds) = server.receive_call::<Methods>().await.unwrap();
        let Methods::Pass { n: received_n } = call.method();
        assert_eq!(*received_n, n);
        assert_eq!(fds.len(), fd_count, "FDs received with call {n}");
    }
}

/// The file descriptors that come along with a call are close-on-exec, so that no program that the
/// process executes inherits them.
#[tokio::test]
async fn fds_arrive_close_on_exec() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("fd-passing.sock");
    let mut listener = unix::bind(&path).unwrap();
    let mut client = unix::connect(&path).await.unwrap();
    let mut server = listener.accept().await.unwrap().unwrap();
    server.read_mut().set_receive_fds(true);

    client.send_call(&call(0), vec![fd().into()]).await.unwrap();

    let (_, fds) = server.receive_call::<Methods>().await.unwrap();
    assert_eq!(fds.len(), 1);
    // SAFETY: `F_GETFD` takes no argument, and `fds[0]` is open.
    let flags = unsafe { libc::fcntl(fds[0].as_raw_fd(), libc::F_GETFD) };
    assert!(flags >= 0, "{}", io::Error::last_os_error());
    assert_ne!(flags & libc::FD_CLOEXEC, 0, "{flags:#x}");
}

fn call(n: u32) -> Call<Methods> {
    Call::new(Methods::Pass { n }).set_oneway(true)
}

fn fd() -> OwnedFd {
    File::open("/dev/null").unwrap().into()
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "method", content = "parameters")]
enum Methods {
    #[serde(rename = "org.example.fds.Pass")]
    Pass { n: u32 },
}
