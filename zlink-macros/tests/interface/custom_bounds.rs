//! Tests for custom socket bounds via user-provided generics.

use super::basic::Balance;
use zlink::{
    Server,
    connection::socket::FetchPeerCredentials,
    introspect::{self},
    tokio::unix::{bind, connect},
};

#[test_log::test(tokio::test(flavor = "multi_thread"))]
async fn with_custom_socket_bounds() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let socket_path = dir.path().join("test.sock");

    // Setup the server with the credential-checking service.
    let listener = bind(&socket_path).unwrap();
    let service = CredentialCheckingService(CredentialChecker { balance: 1000 });
    let server = Server::new(listener, service);
    tokio::select! {
        res = server.run() => res?,
        res = async {
            let mut conn = connect(&socket_path).await?;
            // Test that the service works and can check credentials.
            // The multiplier parameter is used AFTER an await point in the service method,
            // which tests the fix for issue #216 (parameters with #[zlink(peer_info)]).
            let reply = conn.get_balance_with_creds(2).await?.unwrap();
            assert_eq!(reply.amount, 2000); // 1000 * 2
            // A method with the peer info can take the file descriptors as mutable as well.
            let (read, write) = std::os::unix::net::UnixStream::pair()?;
            let reply = conn.close_fds(vec![read.into(), write.into()]).await?.unwrap();
            assert_eq!(reply.amount, 2);
            Ok::<(), Box<dyn std::error::Error>>(())
        } => res?,
    }

    Ok(())
}

/// Error type for credential-checking service.
#[derive(Debug, Clone, PartialEq, zlink::ReplyError, introspect::ReplyError)]
#[zlink(interface = "org.example.creds")]
enum CredsError {
    CredentialCheckFailed,
}

/// The service of the interface below.
#[derive(zlink::Service)]
struct CredentialCheckingService(CredentialChecker);

/// An interface that uses custom socket bounds to check peer credentials.
struct CredentialChecker {
    balance: i64,
}

// Interface implementation with custom socket bounds using user-provided generics.
// The first type parameter (Sock) is used as the socket type. The Socket bound is added
// automatically, so we only specify additional bounds. The service that the interface is part of
// is only served on the sockets that meet them.
#[zlink::interface("org.example.creds", types = [Balance])]
impl<Sock> CredentialChecker
where
    Sock::ReadHalf: FetchPeerCredentials,
{
    async fn get_balance_with_creds(
        &self,
        multiplier: i64,
        #[zlink(peer_info)] mut peer_info: zlink::connection::PeerInfo<'_, Sock>,
    ) -> Result<Balance, CredsError> {
        // Actually check credentials using the peer info parameter.
        let creds = peer_info.credentials().await.unwrap();
        // Verify we got valid credentials (check that unix_user_id is returned).
        let _ = creds.unix_user_id();
        // Use multiplier AFTER the await point - this tests the fix for issue #216.
        // Without `async move`, the multiplier would be captured by reference and not live long
        // enough.
        Ok(Balance {
            amount: self.balance * multiplier,
        })
    }

    /// Close the file descriptors that come with the call one by one, counting them.
    async fn close_fds(
        &self,
        #[zlink(peer_info)] _peer_info: zlink::connection::PeerInfo<'_, Sock>,
        #[zlink(fds)] mut fds: Vec<std::os::fd::OwnedFd>,
    ) -> Balance {
        let mut amount = 0;
        while fds.pop().is_some() {
            amount += 1;
        }

        Balance { amount }
    }
}

#[zlink::proxy("org.example.creds")]
trait CredsProxy {
    async fn get_balance_with_creds(
        &mut self,
        multiplier: i64,
    ) -> zlink::Result<Result<Balance, CredsError>>;
    async fn close_fds(
        &mut self,
        #[zlink(fds)] fds: Vec<std::os::fd::OwnedFd>,
    ) -> zlink::Result<Result<Balance, CredsError>>;
}
