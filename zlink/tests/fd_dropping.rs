//! Test that a message comes without any of its file descriptors if the kernel dropped some of
//! them, and that the messages after it come with their own.
//!
//! The test lowers the limit on the file descriptors that the process can open, so it has a binary
//! of its own.

#![cfg(all(feature = "server", target_os = "linux"))]

use std::{
    fs::File,
    io,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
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

/// Linux drops the file descriptors that the process can't open, and hands out the others along
/// with the bytes of the message, which then comes without any of them.
#[tokio::test]
async fn a_message_gets_all_of_its_fds_or_none() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("fd-dropping.sock");
    let mut listener = unix::bind(&path).unwrap();
    let mut client = unix::connect(&path).await.unwrap();
    let mut server = listener.accept().await.unwrap().unwrap();
    server.read_mut().set_receive_fds(true);
    // Files of their own, so that each file descriptor tells by its inode which one it is.
    let mut files: Vec<File> = (0..4)
        .map(|n| File::create(dir.path().join(n.to_string())).unwrap())
        .collect();
    let last = files.pop().unwrap();
    let last_inode = last.metadata().unwrap().ino();

    // Send all the calls before the server reads any of them, as a client that pipelines its calls
    // does.
    client.send_call(&call(0), vec![]).await.unwrap();
    let fds = files.into_iter().map(|file| OwnedFd::from(file).into());
    client.send_call(&call(1), fds).await.unwrap();
    client
        .send_call(&call(2), vec![OwnedFd::from(last).into()])
        .await
        .unwrap();

    // Let the process open only one more file descriptor, so that the kernel passes one of the
    // three of the second call, and drops the others. Only if that one is closed can the server
    // receive the one of the third call.
    let free = lowest_free_fd();
    let limit = fd_limit();
    let lowered = libc::rlimit {
        rlim_cur: (free + 1) as libc::rlim_t,
        ..limit
    };
    set_fd_limit(&lowered);
    let received = async {
        let mut received = vec![];
        for _ in 0..3 {
            let (call, fds) = server.receive_call::<Methods>().await?;
            let Methods::Pass { n } = call.method();
            received.push((*n, fds));
        }

        Ok::<_, zlink::Error>(received)
    }
    .await;
    set_fd_limit(&limit);

    let mut received = received.unwrap().into_iter();
    let (n, fds) = received.next().unwrap();
    assert_eq!(n, 0);
    assert!(fds.is_empty());
    let (n, fds) = received.next().unwrap();
    assert_eq!(n, 1);
    assert!(fds.is_empty(), "{fds:?}");
    let (n, fds) = received.next().unwrap();
    assert_eq!(n, 2);
    let inodes: Vec<_> = fds.into_iter().map(inode).collect();
    assert_eq!(inodes, [last_inode]);
}

/// The number of the next file descriptor that the process opens.
fn lowest_free_fd() -> u64 {
    // The kernel gives a file descriptor the lowest number that no other has.
    File::open("/dev/null").unwrap().as_raw_fd() as u64
}

/// The limit on the file descriptors that the process can open.
fn fd_limit() -> libc::rlimit {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is an `rlimit` for `getrlimit` to fill.
    let ret = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) };
    assert_eq!(ret, 0, "{}", io::Error::last_os_error());

    limit
}

/// Set the limit on the file descriptors that the process can open.
fn set_fd_limit(limit: &libc::rlimit) {
    // SAFETY: `limit` is an `rlimit`, which `setrlimit` only reads.
    let ret = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, limit) };
    assert_eq!(ret, 0, "{}", io::Error::last_os_error());
}

/// The inode of the file that `fd` is open on.
fn inode(fd: OwnedFd) -> u64 {
    File::from(fd).metadata().unwrap().ino()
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
