//! Test that a call whose borrowed file descriptors can't be duplicated fails, and queues nothing.
//!
//! The test lowers the limit on the file descriptors that the process can open, so it has a binary
//! of its own.

#![cfg(feature = "server")]

mod fd_limit;

use std::{fs::File, os::fd::AsFd};

use fd_limit::{lowest_free_fd, set_fd_limit};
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
async fn failing_to_duplicate_queues_nothing() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("fd-duplication.sock");
    let mut listener = unix::bind(&path).unwrap();
    let mut client = unix::connect(&path).await.unwrap();
    let mut server = listener.accept().await.unwrap().unwrap();
    server.read_mut().set_receive_fds(true);
    let file = File::open("/dev/null").unwrap();

    // Let the process open only one more file descriptor, so that the first of the two borrowed
    // ones is duplicated, and the second isn't.
    let free = lowest_free_fd();
    let limit = set_fd_limit(free + 1);
    let res = client
        .send_call(&call(0), [file.as_fd().into(), file.as_fd().into()])
        .await;
    set_fd_limit(limit);

    let Err(zlink::Error::Io(e)) = res else {
        panic!("expected an I/O error, got {res:?}");
    };
    assert_eq!(e.raw_os_error(), Some(libc::EMFILE));
    // The duplicate of the first was closed.
    assert_eq!(lowest_free_fd(), free);

    // The server receives the call that follows first.
    client
        .send_call(&call(1), [file.as_fd().into()])
        .await
        .unwrap();
    let (call, fds) = server.receive_call::<Methods>().await.unwrap();
    let Methods::Pass { n } = call.method();
    assert_eq!(*n, 1);
    assert_eq!(fds.len(), 1);
}

fn call(n: u32) -> Call<Methods> {
    Call::new(Methods::Pass { n }).set_oneway(true)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "method", content = "parameters")]
enum Methods {
    #[serde(rename = "org.example.fds.Pass")]
    Pass { n: u32 },
}
