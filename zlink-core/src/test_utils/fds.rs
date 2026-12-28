//! File descriptors passed over Unix sockets, for the tests of zlink and of its runtime crates.

use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
};

use crate::connection::socket::WriteHalf;

/// Send `ping` over `socket` along with one end of a pair of sockets, and return the other end.
///
/// Its peer is closed once every copy of the end that was sent is (see [`peer_closed`]).
pub fn send_fd(socket: impl AsFd) -> io::Result<UnixStream> {
    let (sent, kept) = UnixStream::pair()?;
    crate::unix_utils::sendmsg(
        socket,
        b"ping",
        &[sent.as_fd()],
        #[cfg(target_os = "linux")]
        None,
    )?;

    Ok(kept)
}

/// Whether the peer of `kept`, the end of a pair that [`send_fd`] returned, is closed, which it is
/// once every copy of the end that was sent is.
pub fn peer_closed(mut kept: &UnixStream) -> bool {
    kept.set_nonblocking(true).unwrap();
    match kept.read(&mut [0]) {
        Ok(0) => true,
        Ok(_) => panic!("the peer of a socket that nothing writes to wrote to it"),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
        Err(e) => panic!("failed to read from a socket: {e}"),
    }
}

/// Check that `ours` and `theirs`, the two ends of a connected pair, are both open both ways.
pub fn check_open(ours: UnixStream, theirs: UnixStream) {
    ours.set_nonblocking(false).unwrap();
    for (mut from, mut to) in [(&ours, &theirs), (&theirs, &ours)] {
        from.write_all(b"ping").unwrap();
        let mut buf = [0; 4];
        to.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
    }
}

/// Check that a send of file descriptors to a socket that refuses them failed, where the kernel can
/// refuse them, as Linux 6.16 and later can, and went through otherwise.
#[cfg(target_os = "linux")]
pub fn check_refused<T>(sent: io::Result<T>) {
    match sent {
        Err(e) if can_refuse_fds() => assert_eq!(e.raw_os_error(), Some(libc::EPERM)),
        Err(e) => panic!("failed to send a file descriptor: {e}"),
        Ok(_) => assert!(!can_refuse_fds(), "a refused file descriptor went through"),
    }
}

/// Write single bytes to `socket` until it has no room for another, and count them.
///
/// It also makes the socket non-blocking.
pub fn fill(mut socket: &UnixStream) -> usize {
    socket.set_nonblocking(true).unwrap();
    (0..)
        .take_while(|_| match socket.write(&[0]) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
            written => written.unwrap() == 1,
        })
        .count()
}

/// Write a byte to `half`, along with a file descriptor.
pub async fn write_fd(half: &mut impl WriteHalf) -> crate::Result<usize> {
    half.write(
        b"a",
        &[file()],
        #[cfg(target_os = "linux")]
        None,
    )
    .await
}

/// Write a byte to `half`, along with a file descriptor, without waiting.
pub fn try_write_fd(half: &mut impl WriteHalf) -> crate::Result<Option<usize>> {
    half.try_write(
        b"a",
        &[file()],
        #[cfg(target_os = "linux")]
        None,
    )
}

/// A file descriptor to pass: one end of a pair of sockets, whose other end is closed.
pub fn fd() -> OwnedFd {
    let (fd, _) = UnixStream::pair().unwrap();

    fd.into()
}

/// A file descriptor to pass that isn't a socket.
pub fn file() -> OwnedFd {
    File::open("/dev/null").unwrap().into()
}

/// Whether a socket can refuse the file descriptors that its peer sends, which takes the
/// `SO_PASSRIGHTS` option of Linux 6.16 and later.
#[cfg(target_os = "linux")]
fn can_refuse_fds() -> bool {
    let (socket, _) = UnixStream::pair().unwrap();
    match zocket::Socket::new(&socket).set_pass_fds(true) {
        Ok(()) => true,
        Err(e) if e.raw_os_error() == Some(libc::ENOPROTOOPT) => false,
        Err(e) => panic!("failed to set `SO_PASSRIGHTS`: {e}"),
    }
}
