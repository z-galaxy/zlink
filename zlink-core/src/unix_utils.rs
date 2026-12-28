//! Helper functions for Unix sockets: FD passing, peer credentials, Varlink xattr tagging and the
//! type of a socket.
//!
//! These are public but hidden from documentation as they're implementation details shared between
//! runtime-specific socket implementations.

#[cfg(target_os = "linux")]
use core::ffi::CStr;
#[cfg(target_os = "linux")]
use std::{
    ffi::CString,
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::PathBuf,
};
use std::{
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd},
    path::Path,
};

#[cfg(feature = "server")]
use crate::connection::{
    Connection,
    socket::{FetchPeerCredentials, Socket},
};
use crate::connection::{Credentials, PassedCredentials, socket::ReadResult};
#[cfg(any(target_os = "linux", feature = "server"))]
use crate::log::debug2format;

/// Receive a message from a Unix socket, including any file descriptors.
///
/// This is a low-level helper that performs the `recvmsg` syscall. The file descriptors are
/// close-on-exec, so that no program that the process executes inherits them.
///
/// On a stream socket, 0 bytes, with room for some in `buf`, is the end of the input: the peer
/// closed its end, and all that it sent was read. On Linux and Android, a peer that closes its end
/// without reading all that it was sent makes a read of a stream socket fail with `ECONNRESET` once
/// all that it sent was read, which this returns as 0 bytes too.
///
/// If the kernel dropped some of the file descriptors that came along with the bytes, as Linux does
/// from the first that the process can't take, such as when it has as many open as its limit
/// allows, this closes those before it and returns the bytes without any, with a warning: a
/// message gets all of its file descriptors or none. FreeBSD and Apple's platforms fail such a read
/// instead, and the next read takes its bytes, without the file descriptors.
#[doc(hidden)]
pub fn recvmsg(fd: impl AsFd, buf: &mut [u8]) -> io::Result<ReadResult> {
    let message = zocket::Socket::new(&fd).recv(up_to_queued(fd.as_fd(), buf))?;
    let result = ReadResult::new(message.bytes().len());
    #[cfg(target_os = "linux")]
    let result = result.set_credentials(message.credentials().map(passed_credentials));
    if message.is_control_truncated() {
        warn!(
            "The kernel dropped some of the file descriptors of a message, which is received \
             without any"
        );

        return Ok(result);
    }

    Ok(result.set_fds(message.into_fds()))
}

/// Receive a message from a Unix socket, without the file descriptors that come along.
///
/// This is [`recvmsg`] for a reader that expects no file descriptors. On Linux, where the socket
/// passes credentials, as those of zlink's runtime crates do, the kernel closes the file
/// descriptors rather than put them in the process. Elsewhere, they are closed once read. Unlike
/// `recvmsg`, this doesn't warn of the file descriptors that it closes, as any peer can send some.
#[doc(hidden)]
pub fn recvmsg_without_fds(fd: impl AsFd, buf: &mut [u8]) -> io::Result<ReadResult> {
    let message = zocket::Socket::new(&fd).recv_without_fds(up_to_queued(fd.as_fd(), buf))?;
    if message.is_control_truncated() {
        trace!("Closed the file descriptors of a read that expected none");
    }
    let result = ReadResult::new(message.bytes().len());
    #[cfg(target_os = "linux")]
    let result = result.set_credentials(message.credentials().map(passed_credentials));

    Ok(result)
}

/// Set whether the peer of a Unix socket can pass file descriptors over it, or for a listening
/// socket, the peers of the connections that it accepts.
///
/// This sets the `SO_PASSRIGHTS` option of the socket: while it's off, the sends of file
/// descriptors to the socket fail with `EPERM`. Linux has the option since 6.16, and this does
/// nothing on earlier versions.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn set_pass_fds(fd: impl AsFd, pass: bool) -> io::Result<()> {
    match zocket::Socket::new(fd).set_pass_fds(pass) {
        Err(e) if e.raw_os_error() == Some(libc::ENOPROTOOPT) => Ok(()),
        result => result,
    }
}

/// Enable receiving of peer credentials (`SO_PASSCRED`) on the given unix socket.
///
/// Without this, the kernel discards any `SCM_CREDENTIALS` ancillary data sent by the peer.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn enable_passcred(fd: impl AsFd) -> io::Result<()> {
    zocket::Socket::new(fd).set_pass_credentials(true)
}

/// Create the connection for a socket that a listener accepted.
///
/// This fetches the credentials of the client. The servers use them to limit what each user can
/// take up (see `Server::run`). If that fails, such as on a platform that doesn't support it, the
/// connection goes without them.
///
/// On Linux, this also tags the socket with its Varlink role (see [`tag_socket`]).
#[cfg(feature = "server")]
#[doc(hidden)]
pub async fn accepted<S>(socket: S) -> Connection<S>
where
    S: Socket + AsFd,
    S::ReadHalf: FetchPeerCredentials,
{
    #[cfg(target_os = "linux")]
    tag_socket(&socket, SocketRole::Server);
    let mut conn = Connection::new(socket);
    if let Err(e) = conn.peer_credentials().await {
        debug!(
            "connection {}: failed to fetch the credentials of the client: {:?}",
            conn.id(),
            debug2format(&e)
        );
    }

    conn
}

/// The role a Unix socket plays in Varlink IPC.
///
/// Recorded in the socket's `user.varlink` extended attribute, following the convention
/// established by systemd's `sd-varlink`, so that tools like `varlinkctl list-sockets` can
/// recognise Varlink sockets.
#[cfg(target_os = "linux")]
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketRole {
    /// A socket created through `socket()` + `connect()`.
    Client,
    /// A socket returned by `accept()`.
    Server,
    /// A socket that `listen()` is called on.
    Listen,
}

#[cfg(target_os = "linux")]
impl SocketRole {
    fn as_str(self) -> &'static str {
        match self {
            SocketRole::Client => "client",
            SocketRole::Server => "server",
            SocketRole::Listen => "listen",
        }
    }
}

/// Tag a socket with its Varlink role by setting its `user.varlink` extended attribute.
///
/// This is best effort: unsupported kernels and other failures are logged at debug level and
/// otherwise ignored, since tagging is purely informational.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn tag_socket(fd: impl AsFd, role: SocketRole) {
    if !socket_xattr_supported() {
        return;
    }

    if let Err(e) = fsetxattr(fd.as_fd(), VARLINK_XATTR, role.as_str().as_bytes()) {
        debug!(
            "Failed to set user.varlink to {}: {:?}",
            role.as_str(),
            debug2format(&e)
        );
    }
}

/// The Unix socket listener of a runtime, `L`, along with the path that it was bound to.
#[doc(hidden)]
#[derive(Debug)]
pub struct BoundListener<L> {
    listener: L,
    /// The absolute path that the socket was bound to, if it's known.
    #[cfg(target_os = "linux")]
    path: Option<PathBuf>,
}

impl<L> BoundListener<L>
where
    L: AsFd,
{
    /// Announce `listener`, which was bound to `path`, to its clients.
    ///
    /// On Linux, this tags the socket, and its inode at `path`, with their Varlink roles, and then
    /// updates the timestamps of the inode. It's best effort, like [`tag_socket`].
    ///
    /// `path` must be the very path that was handed to `bind()`: a path recovered through
    /// `getsockname()` may be stale or belong to another namespace, so it must never be used for
    /// file system operations. A listener adopted from a file descriptor therefore passes `None`.
    /// Only an absolute path is used, since a relative one is resolved against the working
    /// directory at the time of each call, which may differ from the one `bind()` saw. Without a
    /// path to use, only the socket is tagged.
    pub fn new(listener: L, path: Option<&Path>) -> Self {
        let listener = Self {
            listener,
            #[cfg(target_os = "linux")]
            path: path.filter(|path| path.is_absolute()).map(Into::into),
        };
        #[cfg(target_os = "linux")]
        listener.announce();
        // Listeners are only announced on Linux.
        #[cfg(not(target_os = "linux"))]
        let _ = path;

        listener
    }

    /// The listener itself.
    pub fn listener(&self) -> &L {
        &self.listener
    }

    /// Set an extended attribute on the inode of the socket.
    ///
    /// This backs [`Listener::set_xattr`] for Unix socket listeners; see there for the errors
    /// reported.
    ///
    /// [`Listener::set_xattr`]: crate::Listener::set_xattr
    #[cfg(target_os = "linux")]
    pub fn set_xattr(&self, name: &str, value: &[u8]) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the entrypoint inode of this listener is not known",
            ));
        };
        if !socket_xattr_supported() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the kernel does not support extended attributes on socket inodes",
            ));
        }

        lsetxattr(path, &CString::new(name)?, value)
    }

    /// Tag the socket and its inode, and then update the timestamps of the inode.
    ///
    /// The order is the one that the Varlink specification (UAPI.20) recommends, so that the
    /// clients that the update of the timestamps wakes find the `entrypoint` tag in place. The
    /// timestamps are updated whatever came of the tagging, even where the kernel can't tag
    /// sockets.
    #[cfg(target_os = "linux")]
    fn announce(&self) {
        tag_socket(&self.listener, SocketRole::Listen);
        let Some(path) = &self.path else {
            return;
        };

        // Unlike systemd, which tags the inode between `bind()` and `listen()`, this runs once the
        // socket is already listening, since the standard library performs both steps in one call.
        // Consumers enumerate listening sockets first and read the tag afterwards, so the
        // microsecond-long window at startup is of no practical consequence.
        if socket_xattr_supported()
            && let Err(e) = lsetxattr(path, VARLINK_XATTR, b"entrypoint")
        {
            debug!(
                "Failed to set user.varlink to entrypoint: {:?}",
                debug2format(&e)
            );
        }

        // The inode appears in the file system when `bind()` is called, but the socket accepts
        // connections only once `listen()` is, so a client that watches the file system for the
        // inode to appear (with `inotify(7)`, say) may try to connect too early, and fail. The
        // update makes the file system report a change of the inode's attributes (`IN_ATTRIB`),
        // which the specification has such clients retry their connection on.
        if let Err(e) = touch(path) {
            debug!(
                "Failed to update the timestamps of the entrypoint socket inode: {:?}",
                debug2format(&e)
            );
        }
    }
}

impl<L> AsFd for BoundListener<L>
where
    L: AsFd,
{
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.listener.as_fd()
    }
}

/// The value of the extended attribute `name` of the open file descriptor `fd`.
///
/// Meant for tests to read tags back; the buffer suffices for the values zlink writes.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn read_fxattr(fd: impl AsFd, name: &CStr) -> io::Result<Vec<u8>> {
    let mut buf = [0u8; 32];
    // SAFETY: `name` is a C string, `buf` has room for the `buf.len()` bytes that the call writes
    // at most, and `fd` stays open for as long as the call lasts.
    let len = unsafe {
        libc::fgetxattr(
            fd.as_fd().as_raw_fd(),
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    // The call returns -1 if it fails.
    let Ok(len) = usize::try_from(len) else {
        return Err(io::Error::last_os_error());
    };

    Ok(buf[..len].to_vec())
}

/// The value of the extended attribute `name` of the inode at `path`, without following symlinks.
///
/// Meant for tests to read tags back; the buffer suffices for the values zlink writes.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn read_lxattr(path: impl AsRef<Path>, name: &CStr) -> io::Result<Vec<u8>> {
    let path = CString::new(path.as_ref().as_os_str().as_bytes())?;
    let mut buf = [0u8; 32];
    // SAFETY: `path` and `name` are C strings, and `buf` has room for the `buf.len()` bytes that
    // the call writes at most.
    let len = unsafe {
        libc::lgetxattr(
            path.as_ptr(),
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    // The call returns -1 if it fails.
    let Ok(len) = usize::try_from(len) else {
        return Err(io::Error::last_os_error());
    };

    Ok(buf[..len].to_vec())
}

/// Whether the running kernel allows `user.*` extended attributes on socket inodes.
///
/// Linux 7.1 introduced this; older kernels fail with `EPERM`. The probe runs once and its
/// verdict is cached for the lifetime of the process. Only a failure that may be over by the next
/// call, such as a shortage of resources, leaves the question open. Any other failure, such as a
/// security policy denying the probe, would recur on every call and is therefore taken as a lack
/// of support.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn socket_xattr_supported() -> bool {
    use std::sync::OnceLock;

    static SUPPORTED: OnceLock<bool> = OnceLock::new();

    if let Some(supported) = SUPPORTED.get() {
        return *supported;
    }

    let supported = match probe_socket_xattr() {
        Ok(supported) => supported,
        // Linux keeps the attributes of all sockets in one hash table, and setting one can fail
        // with `EBUSY` while that table is being resized.
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM | libc::EBUSY)
            ) =>
        {
            debug!(
                "Failed to probe socket xattr support ({:?}), will retry",
                debug2format(&e)
            );

            return false;
        }
        Err(e) => {
            debug!(
                "Failed to probe socket xattr support ({:?}), assuming none",
                debug2format(&e)
            );

            false
        }
    };

    // A concurrent probe reaching the same answer is harmless, so ignore a losing `set`.
    let _ = SUPPORTED.set(supported);

    supported
}

/// Send a message to a non-blocking Unix socket, as [`sendmsg`] does, unless it has no room.
///
/// The output is `None` if it has no room.
#[doc(hidden)]
pub fn try_sendmsg(
    fd: impl AsFd,
    buf: &[u8],
    fds: &[impl AsFd],
    #[cfg(target_os = "linux")] creds: Option<&crate::connection::PassedCredentials>,
) -> io::Result<Option<usize>> {
    // Convert to BorrowedFd for zocket.
    let fds: Vec<BorrowedFd<'_>> = fds.iter().map(|f| f.as_fd()).collect();
    let sent = sendmsg(
        fd,
        buf,
        &fds,
        #[cfg(target_os = "linux")]
        creds,
    );

    match sent {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
        sent => sent.map(Some),
    }
}

/// Send a message to a Unix socket, including any file descriptors.
///
/// This makes a single write, which may send only part of `buf`.
#[doc(hidden)]
pub fn sendmsg(
    fd: impl AsFd,
    buf: &[u8],
    fds: &[BorrowedFd<'_>],
    #[cfg(target_os = "linux")] creds: Option<&crate::connection::PassedCredentials>,
) -> io::Result<usize> {
    let message = zocket::Message::new(buf).with_fds(fds);
    #[cfg(target_os = "linux")]
    let message = match creds {
        Some(creds) => message.with_credentials(zocket::Credentials {
            pid: creds.process_id(),
            uid: creds.unix_user_id(),
            gid: creds.unix_primary_group_id(),
        }),
        None => message,
    };

    zocket::Socket::new(fd).send(&message)
}

/// Whether the peer of a Unix socket still has to read some of what was written.
///
/// Once the peer has read the last of it, or has closed its end, epoll reports the socket as
/// writable (`EPOLLOUT`) again. Only an edge-triggered epoll (`EPOLLET`) tells that from before,
/// because the socket usually stays writable all the time.
#[doc(hidden)]
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn has_unread(fd: impl AsFd) -> bool {
    let mut size: libc::c_int = 0;
    // SAFETY: The call writes an `int` to `size`, and nothing else.
    let ret = unsafe { libc::ioctl(fd.as_fd().as_raw_fd(), libc::TIOCOUTQ, &mut size) };
    if ret != 0 {
        // Only a sandbox that forbids the call makes it fail. We can't tell then.
        return false;
    }

    // This is how much memory the messages take up that the peer has yet to read. Each takes up at
    // least a few hundred bytes. While the kernel frees a message that the peer has read, it still
    // counts as one.
    size > 128
}

/// Get the peer credentials from a Unix socket.
///
/// This converts the result of [`zocket::Socket::peer_credentials`] to zlink's [`Credentials`].
pub(crate) fn get_peer_credentials(fd: impl AsFd) -> io::Result<Credentials> {
    let peer = zocket::Socket::new(fd).peer_credentials()?;
    let basic = PassedCredentials::new(peer.uid, peer.gid, peer.pid);

    #[cfg(target_os = "linux")]
    let credentials = Credentials::new(basic, peer.groups.unwrap_or_default(), peer.pidfd);
    #[cfg(not(target_os = "linux"))]
    let credentials = Credentials::new(basic);

    Ok(credentials)
}

/// The number of file descriptors that the process can have open at once (`RLIMIT_NOFILE`).
#[cfg(feature = "server")]
pub(crate) fn max_open_fds() -> usize {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is an `rlimit` for the call to fill.
    let ret = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) };
    if ret != 0 {
        // Only a sandbox that forbids the call makes it fail. This is the usual limit on Linux.
        return 1024;
    }

    usize::try_from(limit.rlim_cur).unwrap_or(usize::MAX)
}

/// Whether `fd` is a Unix domain stream socket.
#[cfg(all(feature = "handover", target_os = "linux"))]
pub(crate) fn is_unix_stream(fd: impl AsFd) -> bool {
    let socket = zocket::Socket::new(fd);

    socket.socket_type().ok() == Some(zocket::SocketType::STREAM)
        && socket.domain().ok() == Some(zocket::Domain::UNIX)
}

/// The part of `buf` that a read of a Unix socket should fill. It's as long as what the socket
/// holds right now, but at least [`SHORT_READ`] long.
///
/// While the peer keeps writing, a read only ends once `buf` is full. With a large buffer, that
/// could take long.
fn up_to_queued<'b>(fd: BorrowedFd<'_>, buf: &'b mut [u8]) -> &'b mut [u8] {
    if buf.len() <= SHORT_READ {
        return buf;
    }
    let mut queued: libc::c_int = 0;
    // SAFETY: The call writes an `int` to `queued`, and nothing else.
    let ret = unsafe { libc::ioctl(fd.as_raw_fd(), libc::FIONREAD, &mut queued) };
    if ret != 0 {
        // Only a sandbox that forbids the call makes it fail.
        return buf;
    }
    let queued = usize::try_from(queued).unwrap_or(0);
    // At the end of the input, the socket holds nothing. Only a read can tell that it's the end.
    let len = queued.clamp(SHORT_READ, buf.len());

    &mut buf[..len]
}

/// The credentials of a process that came along with a message.
#[cfg(target_os = "linux")]
fn passed_credentials(credentials: zocket::Credentials) -> PassedCredentials {
    PassedCredentials::new(credentials.uid, credentials.gid, credentials.pid)
}

/// Probe whether `user.*` extended attributes can be set on a fresh socket.
///
/// Errors known to mean that the kernel lacks support yield `Ok(false)`; any other error is
/// returned for the caller to judge.
///
/// The probe uses a socket of the same kind as the Varlink sockets that get tagged, since a
/// security policy confining the process grants permissions per kind of socket. A process allowed
/// to use Varlink sockets is then usually allowed to create the probe too, and setting the
/// attribute on it succeeds or fails as tagging them would.
#[cfg(target_os = "linux")]
fn probe_socket_xattr() -> io::Result<bool> {
    // SAFETY: The call takes no pointers.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The call opened `fd` for this process, and nothing else owns it.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };

    match fsetxattr(fd.as_fd(), c"user.zlink.probe", b"1") {
        Ok(()) => Ok(true),
        Err(e)
            if matches!(
                e.raw_os_error(),
                Some(libc::EPERM | libc::EOPNOTSUPP | libc::ENOSYS)
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Set the extended attribute `name` of the file that `fd` is open on to `value`.
#[cfg(target_os = "linux")]
fn fsetxattr(fd: BorrowedFd<'_>, name: &CStr, value: &[u8]) -> io::Result<()> {
    // SAFETY: `name` is a C string, `value` has the `value.len()` bytes that the call reads, and
    // `fd` stays open for as long as the call lasts.
    let ret = unsafe {
        libc::fsetxattr(
            fd.as_raw_fd(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    if ret < 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

/// Set the extended attribute `name` of the inode at `path`, without following symlinks, to
/// `value`.
#[cfg(target_os = "linux")]
fn lsetxattr(path: &Path, name: &CStr, value: &[u8]) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: `path` and `name` are C strings, and `value` has the `value.len()` bytes that the
    // call reads.
    let ret = unsafe {
        libc::lsetxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    if ret < 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

/// Set the access and modification times of the inode at `path`, without following symlinks, to
/// the current time.
#[cfg(target_os = "linux")]
fn touch(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let now = libc::timespec {
        tv_sec: 0,
        tv_nsec: libc::UTIME_NOW,
    };
    let times = [now, now];
    // SAFETY: `path` is a C string, and `times` holds the two times that the call reads.
    let ret = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if ret < 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

/// The length of the reads that don't check first how much the socket holds.
const SHORT_READ: usize = 256;

/// The extended attribute holding a Varlink socket's role or entrypoint marker.
#[cfg(target_os = "linux")]
const VARLINK_XATTR: &CStr = c"user.varlink";

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use core::mem::MaybeUninit;
    use std::os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener, UnixStream},
    };

    use super::*;
    use crate::connection::{Gid, Uid};

    /// The peer of a socket that refuses file descriptors fails to send them, where the kernel can
    /// refuse them, until the socket takes them again.
    #[test]
    fn sockets_refuse_fds_once_set_to() {
        use crate::test_utils::fds::{check_refused, send_fd};

        let (ours, theirs) = UnixStream::pair().unwrap();
        set_pass_fds(&ours, false).unwrap();
        check_refused(send_fd(&theirs));
        set_pass_fds(&ours, true).unwrap();
        send_fd(&theirs).unwrap();
    }

    #[test]
    fn socket_role_tags_round_trip() {
        let (a, b) = UnixStream::pair().unwrap();
        tag_socket(&a, SocketRole::Client);
        tag_socket(&b, SocketRole::Server);

        let a_value = read_fxattr(&a, VARLINK_XATTR);
        let b_value = read_fxattr(&b, VARLINK_XATTR);

        if socket_xattr_supported() {
            assert_eq!(a_value.unwrap(), b"client");
            assert_eq!(b_value.unwrap(), b"server");
        } else {
            assert!(a_value.is_err());
            assert!(b_value.is_err());
        }
    }

    #[test]
    fn listener_tags_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sock");
        let listener = BoundListener::new(UnixListener::bind(&path).unwrap(), Some(&path));

        let listen_value = read_fxattr(&listener, VARLINK_XATTR);
        let entrypoint_value = read_lxattr(&path, VARLINK_XATTR);

        if socket_xattr_supported() {
            assert_eq!(listen_value.unwrap(), b"listen");
            assert_eq!(entrypoint_value.unwrap(), b"entrypoint");
        } else {
            assert!(listen_value.is_err());
            assert!(entrypoint_value.is_err());
        }
    }

    #[test]
    fn listener_without_path_tags_only_the_socket() {
        let name = format!(
            "zlink-{}-listener_without_path_tags_only_the_socket",
            std::process::id()
        );
        let addr = SocketAddr::from_abstract_name(name.as_bytes()).unwrap();

        // There is no inode to tag; only the socket itself gets a role.
        let listener = BoundListener::new(UnixListener::bind_addr(&addr).unwrap(), None);

        let listen_value = read_fxattr(&listener, VARLINK_XATTR);
        if socket_xattr_supported() {
            assert_eq!(listen_value.unwrap(), b"listen");
        } else {
            assert!(listen_value.is_err());
        }
    }

    #[test]
    fn relative_path_is_never_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sock");

        // The inode exists, but a relative path could resolve elsewhere by the time it is used,
        // so the file system isn't touched with one.
        let listener = BoundListener::new(
            UnixListener::bind(&path).unwrap(),
            Some(Path::new("test.sock")),
        );
        assert!(read_lxattr(&path, VARLINK_XATTR).is_err());

        let err = listener.set_xattr("user.zlink.test", b"1").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    /// Credentials without a process ID fail the write, before anything of it goes over the socket.
    #[test]
    fn credentials_without_a_pid_are_not_passed() {
        use std::io::Read;

        let (a, mut b) = UnixStream::pair().unwrap();
        // SAFETY: `getuid` and `getgid` have no preconditions, and can't fail.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let creds = PassedCredentials::new(Uid::from_raw(uid), Gid::from_raw(gid), None);
        let err = sendmsg(&a, b"x", &[], Some(&creds)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        // Nothing went over the socket.
        b.set_nonblocking(true).unwrap();
        let err = b.read(&mut [0; 1]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    }

    /// A write to a peer that closed its end fails with `EPIPE`, and raises no `SIGPIPE`, which
    /// ends a process that doesn't ignore it.
    #[test]
    fn a_write_to_a_peer_that_is_gone_raises_no_sigpipe() {
        // The thread blocks `SIGPIPE`, so that a `SIGPIPE` that the write raises stays pending on
        // it, where `sigpending` finds it: the test harness ignores the signal, but Linux ignores
        // no signal that is blocked.
        std::thread::spawn(|| {
            let sigpipe = signal_set(libc::SIGPIPE);
            // SAFETY: `sigpipe` is a set that `sigemptyset` initialized, and the old mask isn't
            // asked for.
            let ret =
                unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &sigpipe, core::ptr::null_mut()) };
            assert_eq!(ret, 0);

            // The peer's end is dropped at the end of the statement.
            let (a, _) = UnixStream::pair().unwrap();
            let err = sendmsg(&a, b"x", &[], None).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);

            let mut pending = MaybeUninit::<libc::sigset_t>::uninit();
            // SAFETY: `pending` has room for a set, which `sigpending` fills.
            assert_eq!(unsafe { libc::sigpending(pending.as_mut_ptr()) }, 0);
            // SAFETY: `sigpending` filled the set above.
            let pending = unsafe { pending.assume_init() };
            // SAFETY: `pending` is a set that `sigpending` filled.
            let raised = unsafe { libc::sigismember(&pending, libc::SIGPIPE) } == 1;
            if raised {
                // Take the signal, so that the thread doesn't end with it pending.
                let at_once = libc::timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                };
                // SAFETY: `sigpipe` and `at_once` are initialized, and the information on the
                // signal isn't asked for.
                unsafe { libc::sigtimedwait(&sigpipe, core::ptr::null_mut(), &at_once) };
            }
            assert!(!raised, "the write raised `SIGPIPE`");
        })
        .join()
        .unwrap();
    }

    /// A read of a stream socket whose peer closed its end with bytes that it was sent unread is
    /// the end of the input once all that the peer sent was read, as it is for a peer that read
    /// them all: Linux fails that read with `ECONNRESET`.
    #[test]
    fn a_peer_that_closed_with_bytes_unread_is_the_end_of_the_input() {
        let ours = {
            let (ours, peer) = UnixStream::pair().unwrap();
            sendmsg(&ours, b"unread", &[], None).unwrap();
            sendmsg(&peer, b"last", &[], None).unwrap();

            ours
        };

        let mut buf = [0; 16];
        let result = recvmsg(&ours, &mut buf).unwrap();
        assert_eq!(&buf[..result.bytes_read()], b"last");
        // The read that Linux fails with `ECONNRESET`, and the one after it.
        for _ in 0..2 {
            assert_eq!(recvmsg(&ours, &mut buf).unwrap().bytes_read(), 0);
        }
    }

    /// A read takes what the socket holds as it starts, and leaves what the peer writes meanwhile
    /// to the next one. So it ends soon, even if the peer keeps writing and the buffer has a lot of
    /// room.
    #[test]
    fn a_read_leaves_what_comes_meanwhile_to_the_next_one() {
        /// A socket whose peer writes a message each time that something is about to use it.
        struct Busy {
            socket: UnixStream,
            peer: UnixStream,
        }

        impl AsFd for Busy {
            fn as_fd(&self) -> BorrowedFd<'_> {
                sendmsg(&self.peer, &[b'x'; MESSAGE_LEN], &[], None).unwrap();

                self.socket.as_fd()
            }
        }

        type Read = fn(Busy, &mut [u8]) -> io::Result<ReadResult>;

        const MESSAGE_LEN: usize = SHORT_READ + 1;

        let reads: [Read; 2] = [recvmsg, recvmsg_without_fds];
        for read in reads {
            let (socket, peer) = UnixStream::pair().unwrap();
            let mut buf = [0; 10 * MESSAGE_LEN];
            // The first message comes before the read looks at what there is, and the second after.
            let received = read(Busy { socket, peer }, &mut buf).unwrap();
            assert_eq!(received.bytes_read(), MESSAGE_LEN);
        }
    }

    /// A socket that holds no credentials of a peer has none to tell: one that isn't connected, or
    /// a socket of datagrams that `connect(2)` connected, which keeps none of its peer.
    #[test]
    fn a_socket_with_no_peer_has_no_credentials() {
        use std::os::unix::net::UnixDatagram;

        // SAFETY: `socket` takes no pointers.
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        assert!(fd >= 0, "{}", io::Error::last_os_error());
        // SAFETY: `socket` returned a new descriptor, which nothing else owns.
        let unconnected = unsafe { OwnedFd::from_raw_fd(fd) };
        let err = get_peer_credentials(&unconnected).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOTCONN), "{err}");

        let name = format!(
            "zlink-{}-a_socket_with_no_peer_has_no_credentials",
            std::process::id()
        );
        let addr = SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let _server = UnixDatagram::bind_addr(&addr).unwrap();
        let client = UnixDatagram::unbound().unwrap();
        client.connect_addr(&addr).unwrap();
        let err = get_peer_credentials(&client).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EINVAL), "{err}");
    }

    /// The supplementary groups of a peer are those of its process.
    ///
    /// The peer of a socket pair is this process itself, so its groups are those of this process.
    #[test]
    fn peer_groups_are_those_of_its_process() {
        let (socket, _peer) = UnixStream::pair().unwrap();

        let creds = get_peer_credentials(&socket).unwrap();

        // SAFETY: A zero size queries the group count without accessing the buffer.
        let count = unsafe { libc::getgroups(0, core::ptr::null_mut()) };
        assert!(count >= 0, "{}", io::Error::last_os_error());
        let mut groups = vec![0; count as usize];
        // SAFETY: `groups` has room for `count` IDs.
        let count = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
        assert!(count >= 0, "{}", io::Error::last_os_error());
        groups.truncate(count as usize);
        let groups: Vec<_> = groups.into_iter().map(Gid::from_raw).collect();
        assert_eq!(creds.unix_supplementary_group_ids(), groups);
    }

    #[test]
    fn listener_xattr_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sock");
        let listener = BoundListener::new(UnixListener::bind(&path).unwrap(), Some(&path));

        let result = listener.set_xattr("user.zlink.test", b"1");

        if socket_xattr_supported() {
            result.unwrap();
            assert_eq!(read_lxattr(&path, c"user.zlink.test").unwrap(), b"1");
            // A name can't hold a NUL.
            let err = listener.set_xattr("user.zlink\0nul", b"1").unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        } else {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Unsupported);
        }
    }

    /// The extended attributes of a file come back as they were set, through a file descriptor of
    /// the file or through its path, whichever they were set through.
    ///
    /// A regular file has them on any kernel, which socket inodes don't.
    #[test]
    fn xattrs_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let file = std::fs::File::create(&path).unwrap();

        match fsetxattr(file.as_fd(), c"user.zlink.fd", b"by fd") {
            Ok(()) => (),
            // The file system of the directory keeps no extended attributes.
            Err(e) if e.raw_os_error() == Some(libc::EOPNOTSUPP) => return,
            Err(e) => panic!("{e}"),
        }
        lsetxattr(&path, c"user.zlink.path", b"by path").unwrap();

        assert_eq!(read_lxattr(&path, c"user.zlink.fd").unwrap(), b"by fd");
        assert_eq!(read_fxattr(&file, c"user.zlink.path").unwrap(), b"by path");
        let err = read_fxattr(&file, c"user.zlink.unset").unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENODATA), "{err}");
        // A path can't hold a NUL.
        let err = lsetxattr(Path::new("/zlink\0nul"), c"user.zlink.path", b"1").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let err = read_lxattr("/zlink\0nul", c"user.zlink.path").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    /// The set of signals that holds `signal` alone.
    fn signal_set(signal: libc::c_int) -> libc::sigset_t {
        let mut set = MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: `set` has room for a set, which `sigemptyset` initializes.
        assert_eq!(unsafe { libc::sigemptyset(set.as_mut_ptr()) }, 0);
        // SAFETY: `sigemptyset` initialized the set above.
        let mut set = unsafe { set.assume_init() };
        // SAFETY: `set` is a set that `sigemptyset` initialized.
        assert_eq!(unsafe { libc::sigaddset(&mut set, signal) }, 0);

        set
    }
}
