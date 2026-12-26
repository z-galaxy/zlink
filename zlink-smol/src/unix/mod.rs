//! Provides transport over Unix Domain Sockets.

mod stream;
pub use stream::{Connection, Stream, connect};
#[cfg(feature = "server")]
mod listener;
#[cfg(feature = "server")]
pub use listener::{Listener, bind};

use async_io::Async;
use std::io;

/// Run `operation`, which reads from `io`, and wait for `io` to turn readable whenever there is
/// nothing to read for it.
///
/// [`Async::read_with`] runs its operation each time it's polled, whether `io` is readable by then
/// or not. A server polls the reads of all its connections for each of their calls, so each idle
/// connection would cost it a system call for each call on another one.
async fn read_with<T, R>(
    io: &Async<T>,
    mut operation: impl FnMut(&T) -> io::Result<R>,
) -> io::Result<R> {
    loop {
        match operation(io.get_ref()) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => io.readable().await?,
            result => return result,
        }
    }
}

/// Run `operation`, which writes to `io`, and wait for `io` to turn writable whenever there is no
/// room for what it writes.
///
/// [`Async::write_with`] runs its operation each time it's polled, as [`Async::read_with`] does
/// (see [`read_with`]), so each client that is slow to read its replies would cost the server a
/// system call for each call of another client.
async fn write_with<T, R>(
    io: &Async<T>,
    mut operation: impl FnMut(&T) -> io::Result<R>,
) -> io::Result<R> {
    loop {
        match operation(io.get_ref()) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => io.writable().await?,
            result => return result,
        }
    }
}
