use super::{read_with, write_with};
#[cfg(target_os = "linux")]
use crate::unix_utils::{self, SocketRole};
use crate::{
    Result,
    connection::socket::{self, Socket},
};
use async_io::Async;
use std::{
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream as StdUnixStream,
    },
    sync::Arc,
};
use zlink_core::connection::socket::ReadResult;
#[cfg(any(target_os = "linux", target_os = "android"))]
use {
    async_io::Timer,
    futures_util::{FutureExt, future::select},
    std::{pin::pin, time::Duration},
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
    let stream = Async::<StdUnixStream>::connect(path).await?;
    #[cfg(target_os = "linux")]
    unix_utils::tag_socket(&stream, SocketRole::Client);
    let stream = Stream::try_from(stream)?;

    Ok(Connection::new(stream))
}

/// The [`Socket`] implementation using Unix Domain Sockets.
#[derive(Debug)]
pub struct Stream(Async<StdUnixStream>);

impl Socket for Stream {
    type ReadHalf = ReadHalf;
    type WriteHalf = WriteHalf;

    const CAN_TRANSFER_FDS: bool = true;

    fn split(self) -> (Self::ReadHalf, Self::WriteHalf) {
        let stream = Arc::new(self.0);

        (ReadHalf(Arc::clone(&stream)), WriteHalf(stream))
    }

    fn join(read: Self::ReadHalf, write: Self::WriteHalf) -> Result<Self> {
        let invalid = || {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the halves are of two different sockets",
            )
        };
        let ReadHalf(stream) = read;
        {
            let WriteHalf(other) = write;
            if !Arc::ptr_eq(&stream, &other) {
                return Err(invalid().into());
            }
        }
        // The halves are all that hold the socket, so the read half holds it alone now.
        let stream = Arc::into_inner(stream).ok_or_else(invalid)?;

        Ok(Self(stream))
    }
}

impl TryFrom<Async<StdUnixStream>> for Stream {
    type Error = crate::Error;

    fn try_from(stream: Async<StdUnixStream>) -> Result<Self> {
        #[cfg(target_os = "linux")]
        zlink_core::unix_utils::enable_passcred(&stream)?;
        Ok(Self(stream))
    }
}

impl TryFrom<StdUnixStream> for Stream {
    type Error = crate::Error;

    fn try_from(stream: StdUnixStream) -> Result<Self> {
        Async::new(stream)?.try_into()
    }
}

impl AsFd for Stream {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl socket::UnixSocket for Stream {}

impl socket::IntoStd for Stream {
    fn into_std(self) -> Result<StdUnixStream> {
        self.0.into_inner().map_err(Into::into)
    }
}

/// The [`ReadHalf`] implementation using Unix Domain Sockets.
#[derive(Debug)]
pub struct ReadHalf(Arc<Async<StdUnixStream>>);

impl socket::ReadHalf for ReadHalf {
    async fn read(&mut self, buf: &mut [u8]) -> Result<ReadResult> {
        read_with(&self.0, |stream| crate::unix_utils::recvmsg(stream, buf))
            .await
            .map_err(Into::into)
    }

    async fn read_without_fds(&mut self, buf: &mut [u8]) -> Result<ReadResult> {
        read_with(&self.0, |stream| {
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
        self.0.as_ref().as_fd()
    }
}

impl socket::UnixSocket for ReadHalf {}

/// The [`WriteHalf`] implementation using Unix Domain Sockets.
#[derive(Debug)]
pub struct WriteHalf(Arc<Async<StdUnixStream>>);

impl socket::WriteHalf for WriteHalf {
    async fn write(
        &mut self,
        buf: &[u8],
        fds: &[impl AsFd],
        #[cfg(target_os = "linux")] creds: Option<&crate::connection::PassedCredentials>,
    ) -> Result<usize> {
        // Convert to BorrowedFd for zocket.
        let fds: Vec<BorrowedFd<'_>> = fds.iter().map(|f| f.as_fd()).collect();

        write_with(&self.0, |stream| {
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

    #[cfg(any(target_os = "linux", target_os = "android"))]
    async fn wait_until_read(&mut self) -> Result<()> {
        // async-io can't tell us when the peer reads. It only tells whether the socket is writable,
        // which it usually is all the time. So we look again after ever longer delays.
        let mut delay = Duration::from_micros(10);
        // A client that waits for a reply sends its next call right after it has read that reply.
        // This completes then, and never again. The client can also have sent further calls before.
        let mut next_call = pin!(self.0.readable().fuse());
        while crate::unix_utils::has_unread(&self.0) {
            select(next_call.as_mut(), Timer::after(delay)).await;
            delay = (delay * 2).min(Duration::from_secs(1));
        }

        Ok(())
    }
}

impl AsFd for WriteHalf {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_ref().as_fd()
    }
}

impl socket::UnixSocket for WriteHalf {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::fds::{check_open, fill, peer_closed, send_fd, try_write_fd, write_fd};
    use socket::IntoStd;
    use std::{
        io::Read,
        pin::pin,
        task::{Context, Waker},
    };

    /// The std socket that a stream is given up as is open both ways.
    #[test]
    fn into_std_leaves_the_socket_open() {
        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let ours = Stream::try_from(ours).unwrap().into_std().unwrap();

        check_open(ours, theirs);
    }

    /// The socket that its halves are joined back into is open both ways, as a std socket.
    #[test]
    fn halves_join_back_into_an_open_socket() {
        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let (read, write) = Stream::try_from(ours).unwrap().split();
        let ours = Stream::join(read, write).unwrap().into_std().unwrap();

        check_open(ours, theirs);
    }

    /// The halves of two different sockets aren't joined.
    #[test]
    fn halves_of_two_sockets_are_not_joined() {
        let (read, _) = Stream::try_from(StdUnixStream::pair().unwrap().0)
            .unwrap()
            .split();
        let (_, write) = Stream::try_from(StdUnixStream::pair().unwrap().0)
            .unwrap()
            .split();

        assert!(Stream::join(read, write).is_err());
    }

    /// A read without file descriptors takes the bytes alone, and closes the file descriptors that
    /// come along with them.
    #[test]
    fn read_without_fds_closes_those_that_come_along() {
        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let (mut read, _write) = Stream::try_from(ours).unwrap().split();

        let kept = send_fd(&theirs).unwrap();
        let mut buf = [0; 8];
        let result =
            smol::block_on(socket::ReadHalf::read_without_fds(&mut read, &mut buf)).unwrap();
        assert_eq!(&buf[..result.bytes_read()], b"ping");
        assert!(result.fds().is_empty());
        assert!(peer_closed(&kept));
    }

    /// Once the socket is full, `try_write` writes nothing, and `write` waits until the peer reads.
    #[test]
    fn write_to_a_full_socket() {
        let (ours, mut theirs) = StdUnixStream::pair().unwrap();
        let len = fill(&ours);
        let (_read, mut half) = Stream::try_from(ours).unwrap().split();
        assert_eq!(try_write_fd(&mut half).unwrap(), None);

        smol::block_on(async {
            let mut write = pin!(write_fd(&mut half));
            let mut cx = Context::from_waker(Waker::noop());
            assert!(write.as_mut().poll(&mut cx).is_pending());
            theirs.read_exact(&mut vec![0; len]).unwrap();
            assert_eq!(write.await.unwrap(), 1);
        });
    }

    /// `wait_until_read` waits until the peer has read everything, or has closed the socket.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn wait_until_the_peer_has_read() {
        use crate::test_utils::unread::check_wait_until_read;

        let make_half = || {
            let (ours, theirs) = StdUnixStream::pair().unwrap();
            let (_read, write) = Stream::try_from(ours).unwrap().split();

            (write, theirs)
        };
        smol::block_on(check_wait_until_read(make_half, || async {
            smol::Timer::after(Duration::from_millis(20)).await;
        }));
    }

    /// The peer of a read half that refuses file descriptors fails to send them, where the kernel
    /// can refuse them, until the read half takes them again.
    #[cfg(target_os = "linux")]
    #[test]
    fn read_half_refuses_fds_once_set_to() {
        use crate::test_utils::fds::check_refused;

        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let (read, _write) = Stream::try_from(ours).unwrap().split();
        socket::ReadHalf::set_pass_fds(&read, false).unwrap();
        check_refused(send_fd(&theirs));
        socket::ReadHalf::set_pass_fds(&read, true).unwrap();
        send_fd(&theirs).unwrap();
    }
}
