//! Proxy methods whose FD parameter borrows the file descriptors to send.

use futures_util::{
    pin_mut,
    stream::{Stream, StreamExt},
};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    fmt::Debug,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::Arc,
};
use zlink::{Connection, Fd, proxy, test_utils::mock_socket::MockSocket};

#[proxy("org.example.Borrowing")]
trait BorrowingProxy {
    /// The FD parameter has an elided lifetime, and a regular one has none.
    async fn send_one(
        &mut self,
        index: u32,
        #[zlink(fds)] fds: [BorrowedFd<'_>; 1],
    ) -> zlink::Result<Result<(), Error>>;
    /// The FD parameter is the only one.
    async fn send_only_fds(
        &mut self,
        #[zlink(fds)] fds: Vec<Fd<'_>>,
    ) -> zlink::Result<Result<(), Error>>;
    /// The FD parameter has an elided lifetime, and so does a regular one.
    async fn send_named(
        &mut self,
        name: &str,
        #[zlink(fds)] fds: Vec<Fd<'_>>,
    ) -> zlink::Result<Result<(), Error>>;
    /// The FD parameter and a regular one share an explicit lifetime.
    async fn send_shared_lifetime<'a>(
        &mut self,
        name: &'a str,
        #[zlink(fds)] fds: Vec<Fd<'a>>,
    ) -> zlink::Result<Result<(), Error>>;
    /// Only the FD parameter has the explicit lifetime.
    async fn send_fd_lifetime<'a>(
        &mut self,
        name: String,
        #[zlink(fds)] fds: Vec<Fd<'a>>,
    ) -> zlink::Result<Result<(), Error>>;
    /// The FD parameter and a regular one have explicit lifetimes of their own.
    async fn send_two_lifetimes<'a, 'b>(
        &mut self,
        name: &'a str,
        #[zlink(fds)] fds: Vec<Fd<'b>>,
    ) -> zlink::Result<Result<(), Error>>;
    /// A oneway method.
    #[zlink(oneway)]
    async fn send_oneway(&mut self, #[zlink(fds)] fds: [BorrowedFd<'_>; 1]) -> zlink::Result<()>;
    /// A method that receives FDs along with its reply.
    #[zlink(return_fds)]
    async fn send_and_receive(
        &mut self,
        #[zlink(fds)] fds: [BorrowedFd<'_>; 1],
    ) -> zlink::Result<(Result<(), Error>, Vec<OwnedFd>)>;
    /// A method that streams its replies.
    #[zlink(more)]
    async fn send_more(
        &mut self,
        #[zlink(fds)] fds: [BorrowedFd<'_>; 1],
    ) -> zlink::Result<impl Stream<Item = zlink::Result<Result<(), Error>>>>;
    /// A method that streams its replies, which come with FDs.
    #[zlink(more, return_fds)]
    async fn send_more_and_receive(
        &mut self,
        #[zlink(fds)] fds: [BorrowedFd<'_>; 1],
    ) -> zlink::Result<impl Stream<Item = zlink::Result<(Result<(), Error>, Vec<OwnedFd>)>>>;
    /// Bounds in the where clause name the FD parameter's lifetime, along with ones that the type
    /// of a regular parameter needs.
    async fn send_bounded<'a, 'b, T>(
        &mut self,
        value: Cow<'a, T>,
        #[zlink(fds)] fds: Vec<Fd<'b>>,
    ) -> zlink::Result<Result<(), Error>>
    where
        'a: 'b,
        T: Clone + Serialize + Debug + 'b;
    /// Inline bounds name the FD parameter's lifetime, which the where clause bounds.
    async fn send_inline_bounded<'a: 'b, 'b, T: Serialize + Debug + 'b>(
        &mut self,
        value: &'a T,
        #[zlink(fds)] fds: Vec<Fd<'b>>,
    ) -> zlink::Result<Result<(), Error>>
    where
        'b: 'a;
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "error")]
enum Error {
    Failed,
}

/// Borrowed file descriptors are sent as duplicates, which can go along with shared and owned ones,
/// through the proxy methods and the chains that they start and extend.
#[tokio::test]
async fn send_borrowed_fds() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    let shared = Arc::new(UnixStream::pair().unwrap().0);
    // A reply to each call but the oneway one.
    let replies = [r#"{}"#; 13];
    let mut conn = Connection::new(MockSocket::with_responses(&replies));

    conn.send_one(1, [socket.as_fd()]).await.unwrap().unwrap();
    conn.send_only_fds(vec![socket.as_fd().into(), Arc::clone(&shared).into()])
        .await
        .unwrap()
        .unwrap();
    conn.send_named("name", vec![socket.as_fd().into()])
        .await
        .unwrap()
        .unwrap();
    let name = String::from("name");
    conn.send_shared_lifetime(&name, vec![socket.as_fd().into()])
        .await
        .unwrap()
        .unwrap();
    conn.send_fd_lifetime(name.clone(), vec![socket.as_fd().into()])
        .await
        .unwrap()
        .unwrap();
    conn.send_two_lifetimes(&name, vec![socket.as_fd().into()])
        .await
        .unwrap()
        .unwrap();
    conn.send_oneway([socket.as_fd()]).await.unwrap();
    {
        let replies = conn
            .chain_send_one(1, [socket.as_fd()])
            .unwrap()
            .send_fd_lifetime(name.clone(), vec![Arc::clone(&shared).into()])
            .unwrap()
            .send::<(), Error>()
            .await
            .unwrap();
        pin_mut!(replies);
        while let Some(reply) = replies.next().await {
            let (reply, _) = reply.unwrap();
            reply.unwrap();
        }
    }
    let (reply, fds) = conn.send_and_receive([socket.as_fd()]).await.unwrap();
    reply.unwrap();
    assert!(fds.is_empty());
    {
        let replies = conn.send_more([socket.as_fd()]).await.unwrap();
        pin_mut!(replies);
        while let Some(reply) = replies.next().await {
            reply.unwrap().unwrap();
        }
    }
    {
        let replies = conn.send_more_and_receive([socket.as_fd()]).await.unwrap();
        pin_mut!(replies);
        while let Some(reply) = replies.next().await {
            let (reply, _) = reply.unwrap();
            reply.unwrap();
        }
    }
    conn.send_bounded(Cow::<u32>::Owned(1), vec![socket.as_fd().into()])
        .await
        .unwrap()
        .unwrap();
    conn.send_inline_bounded(&1u32, vec![socket.as_fd().into()])
        .await
        .unwrap()
        .unwrap();

    // The borrowed socket went as a duplicate each time, and the shared one as it is.
    let raw_fds = conn.write().write_half().raw_fds_written().to_vec();
    assert_eq!(raw_fds.len(), 14);
    for fds in &raw_fds {
        assert!(!fds.contains(&socket.as_raw_fd()), "{raw_fds:?}");
    }
    assert_eq!(raw_fds[1][1], shared.as_raw_fd());
    assert_eq!(raw_fds[8], [shared.as_raw_fd()]);
}
