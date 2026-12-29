#[cfg(target_os = "linux")]
use crate::unix_utils::{self, SocketRole};
use crate::{
    Result,
    connection::socket::{self, Socket},
};
use std::os::{
    fd::{AsFd, BorrowedFd},
    unix::net::UnixStream as StdUnixStream,
};
use tokio::{
    io::Interest,
    net::{UnixStream, unix},
    task::coop::consume_budget,
};
use zlink_core::connection::socket::ReadResult;
#[cfg(any(target_os = "linux", target_os = "android"))]
use {
    std::{pin::pin, time::Duration},
    tokio::time::{Instant, sleep},
};

/// The connection type that uses Unix Domain Sockets for transport.
pub type Connection = crate::Connection<Stream>;

/// Connect to Unix Domain Socket at the given path.
///
/// On Linux the resulting socket is tagged with a `user.varlink` extended attribute set to
/// `client`. Tagging is best effort; kernels without support (older than Linux 7.1) are silently
/// tolerated.
pub async fn connect<P>(path: P) -> Result<Connection>
where
    P: AsRef<std::path::Path>,
{
    let stream = UnixStream::connect(path).await?;
    #[cfg(target_os = "linux")]
    unix_utils::tag_socket(&stream, SocketRole::Client);
    let stream = Stream::try_from(stream)?;

    Ok(Connection::new(stream))
}

/// The [`Socket`] implementation using Unix Domain Sockets.
#[derive(Debug)]
pub struct Stream(UnixStream);

impl Socket for Stream {
    type ReadHalf = ReadHalf;
    type WriteHalf = WriteHalf;

    const CAN_TRANSFER_FDS: bool = true;

    fn split(self) -> (Self::ReadHalf, Self::WriteHalf) {
        let (read, write) = self.0.into_split();

        (ReadHalf(read), WriteHalf(write))
    }

    fn join(read: Self::ReadHalf, write: Self::WriteHalf) -> Result<Self> {
        let stream = read.0.reunite(write.0).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the halves are of two different sockets",
            )
        })?;

        Ok(Self(stream))
    }
}

impl TryFrom<UnixStream> for Stream {
    type Error = crate::Error;

    fn try_from(stream: UnixStream) -> Result<Self> {
        #[cfg(target_os = "linux")]
        zlink_core::unix_utils::enable_passcred(&stream)?;
        Ok(Self(stream))
    }
}

impl TryFrom<StdUnixStream> for Stream {
    type Error = crate::Error;

    fn try_from(stream: StdUnixStream) -> Result<Self> {
        stream.set_nonblocking(true)?;
        UnixStream::from_std(stream)
            .map_err(Into::into)
            .and_then(TryInto::try_into)
    }
}

impl socket::UnixSocket for Stream {}

impl socket::IntoStd for Stream {
    fn into_std(self) -> Result<StdUnixStream> {
        self.0.into_std().map_err(Into::into)
    }
}

impl AsFd for Stream {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// The [`ReadHalf`] implementation using Unix Domain Sockets.
#[derive(Debug)]
pub struct ReadHalf(unix::OwnedReadHalf);

impl socket::ReadHalf for ReadHalf {
    async fn read(&mut self, buf: &mut [u8]) -> Result<ReadResult> {
        let stream: &UnixStream = self.0.as_ref();
        stream
            .async_io(Interest::READABLE, || {
                crate::unix_utils::recvmsg(stream, buf)
            })
            .await
            .map_err(Into::into)
    }

    async fn read_without_fds(&mut self, buf: &mut [u8]) -> Result<ReadResult> {
        let stream: &UnixStream = self.0.as_ref();
        stream
            .async_io(Interest::READABLE, || {
                crate::unix_utils::recvmsg_without_fds(stream, buf)
            })
            .await
            .map_err(Into::into)
    }

    #[cfg(target_os = "linux")]
    fn set_pass_fds(&self, pass: bool) -> Result<()> {
        unix_utils::set_pass_fds(self, pass).map_err(Into::into)
    }
}

impl AsFd for ReadHalf {
    fn as_fd(&self) -> BorrowedFd<'_> {
        let stream: &UnixStream = self.0.as_ref();
        stream.as_fd()
    }
}

impl socket::UnixSocket for ReadHalf {}

/// The [`WriteHalf`] implementation using Unix Domain Sockets.
#[derive(Debug)]
pub struct WriteHalf(unix::OwnedWriteHalf);

impl socket::WriteHalf for WriteHalf {
    async fn write(
        &mut self,
        buf: &[u8],
        fds: &[impl AsFd],
        #[cfg(target_os = "linux")] creds: Option<&crate::connection::PassedCredentials>,
    ) -> Result<usize> {
        // We first try to write without Tokio. After a `wait_until_read` that was dropped, Tokio
        // takes the socket for full until the peer reads, even if the socket has room.
        //
        // This has to use up the budget of the task all the same. Otherwise, a task that writes a
        // lot could keep the others from running.
        consume_budget().await;
        let written = self.try_write(
            buf,
            fds,
            #[cfg(target_os = "linux")]
            creds,
        )?;
        if let Some(num_bytes) = written {
            return Ok(num_bytes);
        }

        // Convert to BorrowedFd for zocket.
        let fds: Vec<BorrowedFd<'_>> = fds.iter().map(|f| f.as_fd()).collect();
        let stream: &UnixStream = self.0.as_ref();
        stream
            .async_io(Interest::WRITABLE, || {
                crate::unix_utils::sendmsg(
                    stream,
                    buf,
                    &fds,
                    #[cfg(target_os = "linux")]
                    creds,
                )
            })
            .await
            .map_err(Into::into)
    }

    fn try_write(
        &mut self,
        buf: &[u8],
        fds: &[impl AsFd],
        #[cfg(target_os = "linux")] creds: Option<&crate::connection::PassedCredentials>,
    ) -> Result<Option<usize>> {
        // `UnixStream::try_io` goes by what Tokio last heard of the socket. So it can miss that the
        // peer has made room since.
        crate::unix_utils::try_sendmsg(
            self,
            buf,
            fds,
            #[cfg(target_os = "linux")]
            creds,
        )
        .map_err(Into::into)
    }

    /// Wait until the peer has read all that was written, or has closed the connection.
    ///
    /// # Panics
    ///
    /// Panics if the timers of the Tokio runtime aren't enabled.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    async fn wait_until_read(&mut self) -> Result<()> {
        let stream: &UnixStream = self.0.as_ref();
        let mut delay = Duration::from_millis(1);
        // We only need this timer if the peer shuts the connection down. But we always make it, so
        // that the first wait already panics if the runtime has no timers.
        let mut timer = pin!(sleep(delay));
        loop {
            let ready = stream.ready(Interest::WRITABLE).await?;
            let read = stream.try_io(Interest::WRITABLE, || {
                if crate::unix_utils::has_unread(stream) {
                    // This has Tokio wait for the next event of its edge-triggered epoll. The peer
                    // causes it once it reads what's left, or closes the connection. Tokio asks to
                    // return this error only if the socket is full, because it takes the socket for
                    // full until that event. That's why `write` first tries without Tokio.
                    return Err(std::io::ErrorKind::WouldBlock.into());
                }

                Ok(())
            });
            if read.is_ok() {
                return Ok(());
            }
            // Once the peer has shut the connection down both ways, `ready` always returns at once.
            // But the peer can still read what's left. So we look again after ever longer delays.
            // We can drop this once we require a version of Tokio that has
            // https://github.com/tokio-rs/tokio/pull/8782.
            if ready.is_write_closed() {
                timer.as_mut().reset(Instant::now() + delay);
                timer.as_mut().await;
                delay = (delay * 2).min(Duration::from_secs(1));
            }
        }
    }
}

impl AsFd for WriteHalf {
    fn as_fd(&self) -> BorrowedFd<'_> {
        let stream: &UnixStream = self.0.as_ref();
        stream.as_fd()
    }
}

impl socket::UnixSocket for WriteHalf {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::fds::{check_open, fill, peer_closed, send_fd, try_write_fd, write_fd};
    use socket::IntoStd;
    use std::{
        io::{Read, Write},
        os::{
            fd::{FromRawFd, IntoRawFd},
            unix::net::UnixStream as StdUnixStream,
        },
        pin::pin,
        task::{Context, Waker},
        time::Duration,
    };

    /// The std socket that a stream is given up as is open both ways.
    #[tokio::test]
    async fn into_std_leaves_the_socket_open() {
        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let ours = Stream::try_from(ours).unwrap().into_std().unwrap();

        check_open(ours, theirs);
    }

    /// The socket that its halves are joined back into is open both ways, as a std socket, where
    /// dropping the write half would have shut it down.
    #[tokio::test]
    async fn halves_join_back_into_an_open_socket() {
        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let (read, write) = Stream::try_from(ours).unwrap().split();
        let ours = Stream::join(read, write).unwrap().into_std().unwrap();

        check_open(ours, theirs);
    }

    /// The halves of two different sockets aren't joined.
    #[tokio::test]
    async fn halves_of_two_sockets_are_not_joined() {
        let (read, _) = Stream::try_from(StdUnixStream::pair().unwrap().0)
            .unwrap()
            .split();
        let (_, write) = Stream::try_from(StdUnixStream::pair().unwrap().0)
            .unwrap()
            .split();

        assert!(Stream::join(read, write).is_err());
    }

    /// Sockets arrive along with what they have to read, even if the sender closes its own copies
    /// before the receiver has them. On macOS, that takes the connection to keep these open for
    /// longer (see `WriteConnection::held_sockets`).
    #[tokio::test]
    async fn fd_passing_across_separate_connections() {
        let (std_a, std_b) = StdUnixStream::pair().unwrap();
        std_a.set_nonblocking(true).unwrap();
        std_b.set_nonblocking(true).unwrap();

        let conn_a = Connection::new(UnixStream::from_std(std_a).unwrap().try_into().unwrap());
        let conn_b = Connection::new(UnixStream::from_std(std_b).unwrap().try_into().unwrap());

        let (_, mut write_a) = conn_a.split();
        let (mut read_b, _) = conn_b.split();
        read_b.set_receive_fds(true);

        // Send 3 FDs one at a time, closing the sender's copy after each sendmsg.
        for name in ["alpha", "beta", "gamma"] {
            let (r, mut w) = StdUnixStream::pair().unwrap();
            w.write_all(name.as_bytes()).unwrap();
            drop(w);

            let reply = crate::Reply::new(Some(name.to_string())).set_continues(Some(false));
            write_a.send_reply(&reply, vec![r.into()]).await.unwrap();
        }

        // Receive and verify each FD has the correct data.
        for name in ["alpha", "beta", "gamma"] {
            let (reply, fds) = read_b.receive_reply::<String, ()>().await.unwrap();
            let params = reply.unwrap().into_parameters().unwrap();
            assert_eq!(params, name);
            assert_eq!(fds.len(), 1);

            let recv_fd = fds.into_iter().next().unwrap();
            let mut stream = unsafe { StdUnixStream::from_raw_fd(recv_fd.into_raw_fd()) };
            let mut buf = String::new();
            std::io::Read::read_to_string(&mut stream, &mut buf).unwrap();
            assert_eq!(buf, name, "FD data mismatch for {name:?}");
        }
    }

    /// File descriptors that come in the middle of a message break the protocol.
    #[tokio::test]
    async fn fds_in_the_middle_of_a_message() {
        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let mut conn = Connection::new(ours.try_into().unwrap());
        conn.read_mut().set_receive_fds(true);

        (&theirs).write_all(b"{\"parameters\":").unwrap();
        let receive = conn.receive_reply::<String, ()>();
        // The connection has to have read the start of the message by the time that the rest comes.
        tokio::time::timeout(Duration::from_millis(100), receive)
            .await
            .unwrap_err();
        let kept = send_fd(&theirs).unwrap();
        // Nothing else comes, so that the connection doesn't wait for the end of the message.
        drop(theirs);

        let result = conn.receive_reply::<String, ()>().await;
        assert!(
            matches!(result, Err(crate::Error::ProtocolViolation)),
            "{result:?}"
        );
        assert!(peer_closed(&kept));
    }

    /// A read without file descriptors takes the bytes alone, and closes the file descriptors that
    /// come along with them.
    #[tokio::test]
    async fn read_without_fds_closes_those_that_come_along() {
        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let (mut read, _write) = Stream::try_from(ours).unwrap().split();

        let kept = send_fd(&theirs).unwrap();
        let mut buf = [0; 8];
        let result = socket::ReadHalf::read_without_fds(&mut read, &mut buf)
            .await
            .unwrap();
        assert_eq!(&buf[..result.bytes_read()], b"ping");
        assert!(result.fds().is_empty());
        assert!(peer_closed(&kept));
    }

    /// Tokio makes a task that did a lot of I/O wait until other tasks have run. `write` waits for
    /// that, but `try_write` doesn't.
    #[tokio::test]
    async fn try_write_doesnt_wait_for_other_tasks() {
        let (ours, mut theirs) = StdUnixStream::pair().unwrap();
        let (_read, mut half) = Stream::try_from(ours).unwrap().split();
        assert_eq!(write_fd(&mut half).await.unwrap(), 1);

        let mut cx = Context::from_waker(Waker::noop());
        // The peer reads each byte, so the socket always has room.
        let waited = (0..1000).any(|_| {
            theirs.read_exact(&mut [0]).unwrap();
            let written = pin!(write_fd(&mut half)).poll(&mut cx);
            written.map(Result::unwrap).is_pending()
        });
        assert!(waited);
        assert_eq!(try_write_fd(&mut half).unwrap(), Some(1));
    }

    /// Once the socket is full, `try_write` writes nothing, and `write` waits until the peer reads.
    #[tokio::test]
    async fn write_to_a_full_socket() {
        let (ours, mut theirs) = StdUnixStream::pair().unwrap();
        let len = fill(&ours);
        let (_read, mut half) = Stream::try_from(ours).unwrap().split();
        assert_eq!(try_write_fd(&mut half).unwrap(), None);

        let mut write = pin!(write_fd(&mut half));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(write.as_mut().poll(&mut cx).is_pending());
        theirs.read_exact(&mut vec![0; len]).unwrap();
        assert_eq!(write.await.unwrap(), 1);
    }

    /// `wait_until_read` waits until the peer has read everything, or has closed the socket.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[tokio::test(start_paused = true)]
    async fn wait_until_the_peer_has_read() {
        use crate::test_utils::unread::check_wait_until_read;

        let make_half = || {
            let (ours, theirs) = StdUnixStream::pair().unwrap();
            let (_read, write) = Stream::try_from(ours).unwrap().split();

            (write, theirs)
        };
        check_wait_until_read(make_half, || tokio::time::sleep(Duration::from_millis(20))).await;
    }

    /// `wait_until_read` panics if the runtime has no timers, even if there's nothing to wait for.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    #[should_panic(expected = "timers are disabled")]
    fn wait_without_timers() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (ours, _theirs) = StdUnixStream::pair().unwrap();
            let (_read, mut write) = Stream::try_from(ours).unwrap().split();
            let _ = socket::WriteHalf::wait_until_read(&mut write).await;
        });
    }

    /// The peer of a read half that refuses file descriptors fails to send them, where the kernel
    /// can refuse them, until the read half takes them again.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn read_half_refuses_fds_once_set_to() {
        use crate::test_utils::fds::check_refused;

        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let (read, _write) = Stream::try_from(ours).unwrap().split();
        socket::ReadHalf::set_pass_fds(&read, false).unwrap();
        check_refused(send_fd(&theirs));
        socket::ReadHalf::set_pass_fds(&read, true).unwrap();
        send_fd(&theirs).unwrap();
    }
}
