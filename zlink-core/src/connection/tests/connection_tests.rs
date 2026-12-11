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
