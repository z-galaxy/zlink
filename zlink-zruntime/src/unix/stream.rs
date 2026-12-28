#[cfg(target_os = "linux")]
use crate::unix_utils::{self, SocketRole};
use crate::{
    Result,
    connection::socket::{self, Socket},
};
use std::{
    fmt,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream as StdUnixStream,
    },
    path::Path,
};
use zlink_core::connection::socket::ReadResult;
use zruntime::{Local, Mode, Runtime, Shared, SharedRuntime, net::unix};

/// The connection type that uses Unix Domain Sockets for transport.
///
/// `M` is the flavour of the zruntime runtime the socket is on, as for [`Stream`].
pub type Connection<M = Shared> = crate::Connection<Stream<M>>;

/// Connect to Unix Domain Socket at the given path.
///
/// The socket is on the runtime [`SharedRuntime::current`] returns, so the connection can be used
/// from any thread and polled by any executor. [`connect_local`] connects on the local runtime the
/// calling thread is running instead.
///
/// On Linux the resulting socket is tagged with a `user.varlink` extended attribute set to
/// `client`. Tagging is best effort; kernels without support (older than Linux 7.1) are silently
/// tolerated.
pub async fn connect<P>(path: P) -> Result<Connection>
where
    P: AsRef<Path>,
{
    connect_on(&SharedRuntime::current()?, path.as_ref()).await
}

/// Connect to Unix Domain Socket at the given path, on the local runtime the calling thread is
/// running.
///
/// The connection stays on the calling thread, and makes progress while the thread runs that
/// runtime, as a task of it or inside its [`Runtime::block_on`]. Fails where the thread is running
/// no local runtime.
///
/// The socket is tagged as by [`connect`].
pub async fn connect_local<P>(path: P) -> Result<Connection<Local>>
where
    P: AsRef<Path>,
{
    connect_on(&super::running_local()?, path.as_ref()).await
}

async fn connect_on<M>(runtime: &Runtime<M>, path: &Path) -> Result<Connection<M>>
where
    M: Mode,
{
    let stream = unix::UnixStream::connect(runtime, path).await?;
    #[cfg(target_os = "linux")]
    unix_utils::tag_socket(&stream, SocketRole::Client);

    Ok(crate::Connection::new(Stream::try_from(stream)?))
}

/// The [`Socket`] implementation using Unix Domain Sockets.
///
/// `M` is the flavour of the zruntime runtime the socket is on: [`Shared`], the default, for a
/// socket that can be used from any thread, or [`Local`], for one that stays on the thread that
/// made it.
pub struct Stream<M = Shared>(unix::UnixStream<M>)
where
    M: Mode;

impl<M> fmt::Debug for Stream<M>
where
    M: Mode,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Stream").field(&self.0).finish()
    }
}

impl<M> Socket for Stream<M>
where
    M: Mode,
{
    type ReadHalf = ReadHalf<M>;
    type WriteHalf = WriteHalf<M>;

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

impl<M> TryFrom<unix::UnixStream<M>> for Stream<M>
where
    M: Mode,
{
    type Error = crate::Error;

    fn try_from(stream: unix::UnixStream<M>) -> Result<Self> {
        #[cfg(target_os = "linux")]
        zlink_core::unix_utils::enable_passcred(&stream)?;
        Ok(Self(stream))
    }
}

/// The socket is on the runtime [`SharedRuntime::current`] returns.
impl TryFrom<StdUnixStream> for Stream {
    type Error = crate::Error;

    fn try_from(stream: StdUnixStream) -> Result<Self> {
        unix::UnixStream::from_std(&SharedRuntime::current()?, stream)?.try_into()
    }
}

/// The socket is on the local runtime the calling thread is running, and the conversion fails
/// where the thread is running none.
impl TryFrom<StdUnixStream> for Stream<Local> {
    type Error = crate::Error;

    fn try_from(stream: StdUnixStream) -> Result<Self> {
        unix::UnixStream::from_std(&super::running_local()?, stream)?.try_into()
    }
}

impl<M> AsFd for Stream<M>
where
    M: Mode,
{
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl<M> socket::UnixSocket for Stream<M> where M: Mode {}

/// On a shared runtime, this may block for a moment, until a thread running the runtime returns
/// from a wait that watches the socket.
impl<M> socket::IntoStd for Stream<M>
where
    M: Mode,
{
    fn into_std(self) -> Result<StdUnixStream> {
        Ok(self.0.into_std())
    }
}

/// The [`ReadHalf`] implementation using Unix Domain Sockets.
///
/// [`ReadHalf`]: socket::ReadHalf
pub struct ReadHalf<M = Shared>(unix::ReadHalf<M>)
where
    M: Mode;

impl<M> fmt::Debug for ReadHalf<M>
where
    M: Mode,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ReadHalf").field(&self.0).finish()
    }
}

impl<M> socket::ReadHalf for ReadHalf<M>
where
    M: Mode,
{
    async fn read(&mut self, buf: &mut [u8]) -> Result<ReadResult> {
        self.0
            .read_with(|stream| crate::unix_utils::recvmsg(stream, buf))
            .await
            .map_err(Into::into)
    }

    async fn read_without_fds(&mut self, buf: &mut [u8]) -> Result<ReadResult> {
        self.0
            .read_with(|stream| crate::unix_utils::recvmsg_without_fds(stream, buf))
            .await
            .map_err(Into::into)
    }

    #[cfg(target_os = "linux")]
    fn set_pass_fds(&self, pass: bool) -> Result<()> {
        unix_utils::set_pass_fds(self, pass).map_err(Into::into)
    }
}

impl<M> AsFd for ReadHalf<M>
where
    M: Mode,
{
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl<M> socket::UnixSocket for ReadHalf<M> where M: Mode {}

/// The [`WriteHalf`] implementation using Unix Domain Sockets.
///
/// [`WriteHalf`]: socket::WriteHalf
pub struct WriteHalf<M = Shared>(unix::WriteHalf<M>)
where
    M: Mode;

impl<M> fmt::Debug for WriteHalf<M>
where
    M: Mode,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("WriteHalf").field(&self.0).finish()
    }
}

impl<M> socket::WriteHalf for WriteHalf<M>
where
    M: Mode,
{
    async fn write(
        &mut self,
        buf: &[u8],
        fds: &[impl AsFd],
        #[cfg(target_os = "linux")] creds: Option<&crate::connection::PassedCredentials>,
    ) -> Result<usize> {
        // Convert to BorrowedFd for zocket.
        let fds: Vec<BorrowedFd<'_>> = fds.iter().map(|f| f.as_fd()).collect();

        self.0
            .write_with(|stream| {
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
        // Through zruntime, the task may have to wait until other tasks have run.
        crate::unix_utils::try_sendmsg(
            self,
            buf,
            fds,
            #[cfg(target_os = "linux")]
            creds,
        )
        .map_err(Into::into)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    async fn wait_until_read(&mut self) -> Result<()> {
        // After a `WouldBlock`, zruntime waits for the next event of its edge-triggered epoll.
        self.0
            .write_with(|stream| {
                if crate::unix_utils::has_unread(stream) {
                    return Err(std::io::ErrorKind::WouldBlock.into());
                }

                Ok(())
            })
            .await
            .map_err(Into::into)
    }
}

impl<M> AsFd for WriteHalf<M>
where
    M: Mode,
{
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl<M> socket::UnixSocket for WriteHalf<M> where M: Mode {}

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

    fn assert_send<T: Send>(_: &T) {}

    /// The std socket that a stream is given up as is open both ways.
    #[test]
    fn into_std_leaves_the_socket_open() {
        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let ours = Stream::<Shared>::try_from(ours)
            .unwrap()
            .into_std()
            .unwrap();

        check_open(ours, theirs);
    }

    /// The socket that its halves are joined back into is open both ways, as a std socket.
    #[test]
    fn halves_join_back_into_an_open_socket() {
        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let (read, write) = Stream::<Shared>::try_from(ours).unwrap().split();
        let ours = Stream::join(read, write).unwrap().into_std().unwrap();

        check_open(ours, theirs);
    }

    /// The halves of two different sockets aren't joined.
    #[test]
    fn halves_of_two_sockets_are_not_joined() {
        let (read, _) = Stream::<Shared>::try_from(StdUnixStream::pair().unwrap().0)
            .unwrap()
            .split();
        let (_, write) = Stream::<Shared>::try_from(StdUnixStream::pair().unwrap().0)
            .unwrap()
            .split();

        assert!(Stream::join(read, write).is_err());
    }

    /// A std socket becomes a stream on the local runtime the calling thread is running, which the
    /// conversion fails without.
    #[test]
    fn local_streams_are_on_the_running_local_runtime() {
        assert!(Stream::<Local>::try_from(StdUnixStream::pair().unwrap().0).is_err());

        let (ours, theirs) = StdUnixStream::pair().unwrap();
        Runtime::<Local>::new().unwrap().block_on(async {
            let ours = Stream::<Local>::try_from(ours).unwrap().into_std().unwrap();

            check_open(ours, theirs);
        });
    }

    /// Connections on a shared runtime, and connecting, must be usable from multi-threaded
    /// executors.
    #[test]
    fn connection_is_send() {
        let future = connect("/nonexistent.sock");
        assert_send(&future);
        assert!(zruntime::block_on(future).is_err());

        let (stream, _peer) = StdUnixStream::pair().unwrap();
        let connection = Connection::new(Stream::<Shared>::try_from(stream).unwrap());
        assert_send(&connection);
    }

    /// Nothing is there to connect on outside a local runtime: the free `block_on` runs a shared
    /// one.
    #[test]
    fn connect_local_needs_a_local_runtime() {
        assert!(zruntime::block_on(connect_local("/nonexistent.sock")).is_err());
    }

    /// A read without file descriptors takes the bytes alone, and closes the file descriptors that
    /// come along with them.
    #[test]
    fn read_without_fds_closes_those_that_come_along() {
        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let (mut read, _write) = Stream::<Shared>::try_from(ours).unwrap().split();

        let kept = send_fd(&theirs).unwrap();
        let mut buf = [0; 8];
        let result =
            zruntime::block_on(socket::ReadHalf::read_without_fds(&mut read, &mut buf)).unwrap();
        assert_eq!(&buf[..result.bytes_read()], b"ping");
        assert!(result.fds().is_empty());
        assert!(peer_closed(&kept));
    }

    /// zruntime makes a task that did a lot of I/O wait until other tasks have run. `write` waits
    /// for that, but `try_write` doesn't.
    #[test]
    fn try_write_doesnt_wait_for_other_tasks() {
        let (ours, mut theirs) = StdUnixStream::pair().unwrap();
        let (_read, mut half) = Stream::<Shared>::try_from(ours).unwrap().split();

        zruntime::block_on(async {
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
        });
    }

    /// Once the socket is full, `try_write` writes nothing, and `write` waits until the peer reads.
    #[test]
    fn write_to_a_full_socket() {
        let (ours, mut theirs) = StdUnixStream::pair().unwrap();
        let len = fill(&ours);
        let (_read, mut half) = Stream::<Shared>::try_from(ours).unwrap().split();
        assert_eq!(try_write_fd(&mut half).unwrap(), None);

        zruntime::block_on(async {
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
        use std::time::Duration;

        let make_half = || {
            let (ours, theirs) = StdUnixStream::pair().unwrap();
            let (_read, write) = Stream::<Shared>::try_from(ours).unwrap().split();

            (write, theirs)
        };
        let runtime = Runtime::<Shared>::current().unwrap();
        zruntime::block_on(check_wait_until_read(make_half, || {
            runtime.sleep(Duration::from_millis(20))
        }));
    }

    /// The peer of a read half that refuses file descriptors fails to send them, where the kernel
    /// can refuse them, until the read half takes them again.
    #[cfg(target_os = "linux")]
    #[test]
    fn read_half_refuses_fds_once_set_to() {
        use crate::test_utils::fds::check_refused;

        let (ours, theirs) = StdUnixStream::pair().unwrap();
        let (read, _write) = Stream::<Shared>::try_from(ours).unwrap().split();
        socket::ReadHalf::set_pass_fds(&read, false).unwrap();
        check_refused(send_fd(&theirs));
        socket::ReadHalf::set_pass_fds(&read, true).unwrap();
        send_fd(&theirs).unwrap();
    }
}
