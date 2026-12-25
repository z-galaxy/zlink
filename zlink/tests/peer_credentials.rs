//! Integration test for peer credentials functionality.

#![cfg(feature = "server")]

#[path = "creds-utils.rs"]
mod creds_utils;

#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use tempfile::TempDir;
use zlink::Listener;

#[cfg(all(feature = "smol", not(feature = "tokio")))]
use zlink::smol::unix;
#[cfg(feature = "tokio")]
use zlink::tokio::unix;
#[cfg(all(feature = "zruntime", not(any(feature = "tokio", feature = "smol"))))]
use zlink::zruntime::unix;

#[tokio::test]
async fn peer_credentials_unix_socket() {
    // Create a temporary directory for the socket.
    let temp_dir = TempDir::new().unwrap();
    let socket_path = temp_dir.path().join("test_creds.sock");

    // Create a listener.
    let mut listener = unix::bind(&socket_path).unwrap();

    // Connect from a client.
    let socket_path_clone = socket_path.clone();
    let connect_task = tokio::spawn(async move {
        tokio::net::UnixStream::connect(&socket_path_clone)
            .await
            .unwrap()
    });

    let mut connection = listener.accept().await.unwrap().unwrap();

    // Get peer credentials.
    let creds = connection.peer_credentials().await.unwrap();

    // Verify all credentials match current process using shared utilities.
    creds_utils::verify_credentials(creds).expect("Credentials should match current process");

    // Save values for comparison.
    let uid1 = creds.unix_user_id();
    let pid1 = creds.process_id();
    let gid1 = creds.unix_primary_group_id();
    #[cfg(target_os = "linux")]
    let pidfd1 = creds.process_fd().map(|fd| fd.as_raw_fd());
    #[cfg(target_os = "linux")]
    let gids1 = creds.unix_supplementary_group_ids().to_owned();

    // Verify caching works - calling again should return the same values.
    let creds2 = connection.peer_credentials().await.unwrap();
    assert_eq!(uid1, creds2.unix_user_id(), "Cached UID should match");
    assert_eq!(pid1, creds2.process_id(), "Cached PID should match");
    assert_eq!(
        gid1,
        creds2.unix_primary_group_id(),
        "Cached GID should match"
    );
    #[cfg(target_os = "linux")]
    assert_eq!(
        pidfd1,
        creds2.process_fd().map(|fd| fd.as_raw_fd()),
        "Cached pidfd should match"
    );
    #[cfg(target_os = "linux")]
    assert_eq!(
        gids1,
        creds2.unix_supplementary_group_ids(),
        "Cached supplementary GIDs should match"
    );

    let _stream = connect_task.await.unwrap();
}

/// The credentials of a peer that closed its end are those that it had as it connected, but for
/// its process ID on Apple's platforms, which tell it only while the peer is connected.
#[tokio::test]
async fn peer_credentials_of_a_peer_that_closed_its_end() {
    let temp_dir = TempDir::new().unwrap();
    let socket_path = temp_dir.path().join("test_closed_creds.sock");
    let mut listener = unix::bind(&socket_path).unwrap();
    let socket_path_clone = socket_path.clone();
    let connect_task = tokio::spawn(async move {
        tokio::net::UnixStream::connect(&socket_path_clone)
            .await
            .unwrap()
    });
    let mut connection = listener.accept().await.unwrap().unwrap();
    // The client closes its end.
    let _ = connect_task.await.unwrap();

    let creds = connection.peer_credentials().await.unwrap();

    creds_utils::verify_uid(creds).unwrap();
    creds_utils::verify_gid(creds).unwrap();
    #[cfg(target_vendor = "apple")]
    assert_eq!(creds.process_id(), None);
    #[cfg(not(target_vendor = "apple"))]
    creds_utils::verify_pid(creds).unwrap();
}

/// Verify that explicitly-set credentials are sent via `SCM_CREDENTIALS` and received on the peer.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn passed_credentials_over_unix_socket() {
    use serde::{Deserialize, Serialize};
    use serde_prefix_all::prefix_all;
    use zlink::{
        Call,
        connection::{PassedCredentials, Pid},
    };

    #[prefix_all("org.example.")]
    #[derive(Debug, Serialize, Deserialize)]
    #[serde(tag = "method", content = "parameters")]
    enum Method {
        Ping,
    }

    let temp_dir = TempDir::new().unwrap();
    let socket_path = temp_dir.path().join("passed_creds.sock");

    let mut listener = unix::bind(&socket_path).unwrap();

    let uid = creds_utils::own_uid();
    let gid = creds_utils::own_gid();
    let pid = Pid::from_raw(std::process::id()).unwrap();

    let socket_path_clone = socket_path.clone();
    let client_task = tokio::spawn(async move {
        let mut client = unix::connect(&socket_path_clone).await.unwrap();

        let creds = PassedCredentials::new(uid, gid, Some(pid));
        client.set_credentials(Some(creds));

        client
            .send_call(&Call::new(Method::Ping), vec![])
            .await
            .unwrap();
    });

    let mut server = listener.accept().await.unwrap().unwrap();
    let _ = server.receive_call::<Method>().await.unwrap();

    let received = server
        .received_credentials()
        .expect("credentials should be received");
    assert_eq!(received.unix_user_id(), uid);
    assert_eq!(received.unix_primary_group_id(), gid);
    assert_eq!(received.process_id(), Some(pid));

    client_task.await.unwrap();
}

/// Each reply comes with the credentials of the process that sent the end of it, even if the client
/// reads the replies of several processes while its calls wait for room in the socket, as when a
/// service restarts and hands its connections over to its next instance.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn passed_credentials_of_replies_read_ahead() {
    use serde::Serialize;
    use std::{
        io,
        os::{fd::OwnedFd, unix::net::UnixStream},
        process::Command,
        time::Duration,
    };
    use tokio::time::timeout;
    use zlink::{Call, Connection, connection::Pid};

    #[derive(Debug, Serialize)]
    #[serde(tag = "method")]
    enum Method {
        #[serde(rename = "org.example.Ping")]
        Ping,
    }

    let (service, mut client) = UnixStream::pair().unwrap();
    // The service never reads, so the calls of the client find no room in the socket.
    client.set_nonblocking(true).unwrap();
    let error = io::copy(&mut io::repeat(0), &mut client).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    let client: unix::Stream = client.try_into().unwrap();
    let mut client = Connection::new(client);
    let senders = [r"{}\0{}", r"\0", r"{}\0"].map(|replies| {
        let socket = OwnedFd::from(service.try_clone().unwrap());
        let mut process = Command::new("printf")
            .arg(replies)
            .stdout(socket)
            .spawn()
            .unwrap();
        process.wait().unwrap();

        process.id()
    });

    for _ in senders {
        client.enqueue_call(&Call::new(Method::Ping)).unwrap();
    }
    let mut latest_sender = None;
    for sender in senders {
        // The service never reads, so `flush` stays pending while it buffers replies.
        let flushed = timeout(Duration::from_millis(100), client.flush()).await;
        assert!(flushed.is_err());
        let received = client.received_credentials();
        assert_eq!(received.and_then(|creds| creds.process_id()), latest_sender);

        client.receive_reply::<(), ()>().await.unwrap().0.unwrap();
        latest_sender = Pid::from_raw(sender);
        let received = client.received_credentials().unwrap();
        assert_eq!(received.process_id(), latest_sender);
    }
}
