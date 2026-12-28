//! Integration test for peer credentials functionality.

#![cfg(feature = "server")]

#[path = "creds-utils.rs"]
mod creds_utils;

#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use tempfile::TempDir;
use zlink::{Listener, connection::socket::FetchPeerCredentials};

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

/// The credentials of a peer that closed its end are those that it had when it connected. On
/// Apple's platforms, a lookup after that doesn't tell the process ID any more.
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

    // The listener looked these up while the client was connected.
    let creds = connection.peer_credentials().await.unwrap();
    creds_utils::verify_credentials(creds).unwrap();

    let read = connection.read().read_half();
    let creds = read.fetch_peer_credentials().await.unwrap();
    creds_utils::verify_uid(&creds).unwrap();
    creds_utils::verify_gid(&creds).unwrap();
    #[cfg(target_vendor = "apple")]
    assert_eq!(creds.process_id(), None);
    #[cfg(not(target_vendor = "apple"))]
    creds_utils::verify_pid(&creds).unwrap();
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
