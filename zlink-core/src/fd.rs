use alloc::sync::Arc;
use core::fmt;
use std::{
    fs::File,
    io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::net::UnixStream,
    },
};

/// A file descriptor to send along with a message.
///
/// The methods that send messages, such as [`Connection::send_call`], take the file descriptors to
/// send along with them as any collection of this type, such as an array, an [`Option`] or a
/// [`Vec`]. Each of the following converts into one:
///
/// * An [`OwnedFd`], a [`File`] or a [`UnixStream`], which is closed once the message is written.
///   Anything else that converts into an [`OwnedFd`], such as a [`TcpStream`], converts through
///   one: `OwnedFd::from(stream).into()`.
/// * An [`Arc`] of anything that has a file descriptor ([`AsFd`]), such as a [`File`]. The file
///   descriptor is shared rather than duplicated: the message keeps a reference until it's written,
///   and the file descriptor stays open as long as any other reference does.
/// * A [`BorrowedFd`], which is duplicated when the message is queued, so the file descriptor it
///   borrows is free to be closed as soon as the method that sent the message returns. Queuing the
///   message fails if the file descriptor can't be duplicated, such as when the process has as many
///   file descriptors open as it may.
///
/// The peer can't tell them apart: it receives a file descriptor of its own for the same open file
/// in each case. The FD parameter of a method that [`proxy`] generates, and the file descriptors
/// that a method of an [`interface`] returns, can be any collection of these.
///
/// The file descriptors of a message have to stay open until the message is written, which can be
/// after the method that sent it returns: if the future of a method that sends a message is dropped
/// before it completes, the unwritten part of the message stays queued, and the next flush or send
/// writes it. Methods that only queue a message, such as [`Chain::append`], return before it's
/// written. Duplicating a borrowed file descriptor, or sharing one, keeps it open for as long as it
/// takes.
///
/// On macOS, a connection keeps the sockets that it sent open for longer, as the system could shut
/// them down on their way to the peer otherwise. [`Connection::call_method`] closes them when it
/// gets the reply to its call. Those that it never closes stay open until the connection is
/// dropped. Among them are the sockets that a service returns. These count towards the limit that
/// the server has on the file descriptors of its clients (see `Server::run`).
///
/// See [file descriptor passing](crate::connection#file-descriptor-passing) for how the file
/// descriptors go along with a message, and how the peers agree on what they are.
///
/// [`Connection::send_call`]: crate::Connection::send_call
/// [`Connection::call_method`]: crate::Connection::call_method
/// [`TcpStream`]: std::net::TcpStream
/// [`Chain::append`]: crate::connection::Chain::append
/// [`proxy`]: macro@crate::proxy
/// [`interface`]: macro@crate::interface
pub struct Fd<'f>(Repr<'f>);

impl Fd<'_> {
    /// The file descriptor, with nothing borrowed: a borrowed one is duplicated.
    pub(crate) fn into_static(self) -> io::Result<Fd<'static>> {
        let repr = match self.0 {
            Repr::Owned(fd) => Repr::Owned(fd),
            Repr::Shared(fd) => Repr::Shared(fd),
            Repr::Borrowed(fd) => Repr::Owned(fd.try_clone_to_owned()?),
        };

        Ok(Fd(repr))
    }

    /// Whether this is the file descriptor of a socket.
    #[cfg(target_os = "macos")]
    pub(crate) fn is_socket(&self) -> bool {
        zocket::Socket::new(self).socket_type().is_ok()
    }
}

impl AsFd for Fd<'_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match &self.0 {
            Repr::Owned(fd) => fd.as_fd(),
            Repr::Shared(fd) => fd.as_fd(),
            Repr::Borrowed(fd) => fd.as_fd(),
        }
    }
}

impl From<OwnedFd> for Fd<'_> {
    fn from(fd: OwnedFd) -> Self {
        Fd(Repr::Owned(fd))
    }
}

impl From<File> for Fd<'_> {
    fn from(file: File) -> Self {
        Self::from(OwnedFd::from(file))
    }
}

impl From<UnixStream> for Fd<'_> {
    fn from(stream: UnixStream) -> Self {
        Self::from(OwnedFd::from(stream))
    }
}

impl<'f> From<BorrowedFd<'f>> for Fd<'f> {
    fn from(fd: BorrowedFd<'f>) -> Self {
        Fd(Repr::Borrowed(fd))
    }
}

impl<T> From<Arc<T>> for Fd<'_>
where
    T: AsFd + Send + Sync + 'static,
{
    fn from(fd: Arc<T>) -> Self {
        Fd(Repr::Shared(fd))
    }
}

impl fmt::Debug for Fd<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match &self.0 {
            Repr::Owned(_) => "Owned",
            Repr::Shared(_) => "Shared",
            Repr::Borrowed(_) => "Borrowed",
        };

        f.debug_struct("Fd")
            .field("fd", &self.as_fd().as_raw_fd())
            .field("kind", &kind)
            .finish()
    }
}

enum Repr<'f> {
    Owned(OwnedFd),
    Shared(Arc<dyn AsFd + Send + Sync>),
    Borrowed(BorrowedFd<'f>),
}
