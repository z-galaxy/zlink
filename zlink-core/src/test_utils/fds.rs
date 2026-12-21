//! File descriptors passed over Unix sockets, for the tests of the sockets of the runtime crates.

use std::{
    io::{self, Read},
    os::{fd::AsFd, unix::net::UnixStream},
};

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
