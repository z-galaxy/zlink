//! Helper functions for Unix sockets: FD passing, peer credentials and Varlink xattr tagging.
//!
//! These are public but hidden from documentation as they're implementation details shared between
//! runtime-specific socket implementations.

use core::mem::MaybeUninit;
use std::{
    io,
    os::fd::{AsFd, BorrowedFd},
};
#[cfg(target_os = "linux")]
use std::{os::fd::OwnedFd, path::Path};

use crate::connection::{Credentials, PassedCredentials, socket::ReadResult};

/// Receive a message from a Unix socket, including any file descriptors.
///
/// This is a low-level helper that performs the `recvmsg` syscall. The file descriptors are
/// close-on-exec, so that no program that the process executes inherits them.
///
/// On a stream socket, 0 bytes, with room for some in `buf`, is the end of the input: the peer
/// closed its end, and all that it sent was read. On Linux and Android, a peer that closes its end
/// without reading all that it was sent makes a read of a stream socket fail with `ECONNRESET` once
/// all that it sent was read, which this returns as 0 bytes too.
#[doc(hidden)]
pub fn recvmsg(fd: impl AsFd, buf: &mut [u8]) -> io::Result<ReadResult> {
    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, recvmsg};
    use std::io::IoSliceMut;

    #[cfg(target_os = "linux")]
    let mut cmsg_buf =
        [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS), ScmCredentials(1))];
    #[cfg(not(target_os = "linux"))]
    let mut cmsg_buf = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
    let mut control = RecvAncillaryBuffer::new(&mut cmsg_buf);

    let mut iov = [IoSliceMut::new(buf)];
    let msg = match recvmsg(fd.as_fd(), &mut iov, &mut control, RECV_FLAGS) {
        Ok(msg) => msg,
        // On Linux, a peer that closes its socket while bytes that it was sent are still unread in
        // it makes a read fail with `ECONNRESET`, but on a stream socket only once the reads before
        // it took all that the peer sent, and the reads after it read nothing: that is the end of
        // the input, with nothing lost. A socket of datagrams fails so before its datagrams are
        // read, which the reads after it take.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        Err(rustix::io::Errno::CONNRESET)
            if rustix::net::sockopt::socket_type(fd.as_fd())
                == Ok(rustix::net::SocketType::STREAM) =>
        {
            return Ok(ReadResult::new(0));
        }
        Err(e) => return Err(e.into()),
    };

    // Extract file descriptors and credentials from ancillary data.
    let mut fds = alloc::vec::Vec::new();
    #[cfg(target_os = "linux")]
    let mut creds = None;
    for m in control.drain() {
        match m {
            RecvAncillaryMessage::ScmRights(rights) => fds.extend(rights),
            #[cfg(target_os = "linux")]
            RecvAncillaryMessage::ScmCredentials(ucreds) => {
                creds = Some(PassedCredentials::new(
                    ucreds.uid,
                    ucreds.gid,
                    Some(ucreds.pid),
                ));
            }
            // Ignore the rest (currently non on Linux).
            _ => (),
        }
    }
    // Where the read can't make them close-on-exec, they are made so right after it: a program that
    // another thread executes in between still inherits them.
    if RECV_FLAGS.is_empty() {
        for fd in &fds {
            // This fails only for a descriptor that isn't open, and these are.
            let _ = rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC);
        }
    }
    let result = ReadResult::new(msg.bytes);
    #[cfg(feature = "std")]
    let result = result.set_fds(fds);
    #[cfg(all(feature = "std", target_os = "linux"))]
    let result = result.set_credentials(creds);

    Ok(result)
}

/// Enable receiving of peer credentials (`SO_PASSCRED`) on the given unix socket.
///
/// Without this, the kernel discards any `SCM_CREDENTIALS` ancillary data sent by the peer.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn enable_passcred(fd: impl AsFd) -> io::Result<()> {
    rustix::net::sockopt::set_socket_passcred(fd.as_fd(), true).map_err(io::Error::from)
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
/// otherwise ignored, since tagging is purely informational. Errors are logged by number because
/// `defmt` can only format values implementing its `Format` trait.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn tag_socket(fd: impl AsFd, role: SocketRole) {
    use rustix::fs::{XattrFlags, fsetxattr};

    if !socket_xattr_supported() {
        return;
    }

    if let Err(e) = fsetxattr(
        fd.as_fd(),
        VARLINK_XATTR,
        role.as_str().as_bytes(),
        XattrFlags::empty(),
    ) {
        debug!(
            "Failed to set {} to {} (errno {})",
            VARLINK_XATTR,
            role.as_str(),
            e.raw_os_error()
        );
    }
}

/// Tag a listening socket as `listen` and, when `path` is an absolute path, the socket inode at
/// `path` as `entrypoint`.
///
/// `path` must be the very path that was handed to `bind()`: a path recovered through
/// `getsockname()` may be stale or belong to another namespace, so it must never be used for file
/// system operations. Only an absolute path is used, since a relative one is resolved against the
/// working directory at the time of each call, which may differ from the one `bind()` saw.
/// Listeners adopted from a file descriptor therefore pass `None` and only get the `listen` tag.
///
/// Unlike systemd, which tags the inode between `bind()` and `listen()`, this runs once the socket
/// is already listening, since the standard library performs both steps in one call. Consumers
/// enumerate listening sockets first and read the tag afterwards, so the microsecond-long window
/// at startup is of no practical consequence. Best effort, like [`tag_socket`].
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn tag_listener(fd: impl AsFd, path: Option<&Path>) {
    use rustix::fs::{XattrFlags, lsetxattr};

    if !socket_xattr_supported() {
        return;
    }

    tag_socket(fd, SocketRole::Listen);
    let Some(path) = path.filter(|path| path.is_absolute()) else {
        return;
    };

    if let Err(e) = lsetxattr(path, VARLINK_XATTR, b"entrypoint", XattrFlags::empty()) {
        debug!(
            "Failed to set {} to entrypoint (errno {})",
            VARLINK_XATTR,
            e.raw_os_error()
        );
    }
}

/// Set an extended attribute on the entrypoint socket inode at `path`.
///
/// `path` is the one handed to `bind()`. Like [`tag_listener`], this only ever writes through an
/// absolute path. This backs
/// [`Listener::set_xattr`] for Unix socket listeners; see there for the errors reported.
///
/// [`Listener::set_xattr`]: crate::Listener::set_xattr
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn set_entrypoint_xattr(path: &Path, name: &str, value: &[u8]) -> io::Result<()> {
    use rustix::fs::{XattrFlags, lsetxattr};

    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the entrypoint inode of this listener is not known",
        ));
    }
    if !socket_xattr_supported() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the kernel does not support extended attributes on socket inodes",
        ));
    }

    lsetxattr(path, name, value, XattrFlags::empty()).map_err(io::Error::from)
}

/// The value of the extended attribute `name` of the open file descriptor `fd`.
///
/// Meant for tests to read tags back; the buffer suffices for the values zlink writes.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn read_fxattr(fd: impl AsFd, name: &str) -> io::Result<Vec<u8>> {
    let mut buf = [0u8; 32];
    let len = rustix::fs::fgetxattr(fd.as_fd(), name, &mut buf).map_err(io::Error::from)?;

    Ok(buf[..len].to_vec())
}

/// The value of the extended attribute `name` of the inode at `path`, without following symlinks.
///
/// Meant for tests to read tags back; the buffer suffices for the values zlink writes.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn read_lxattr(path: impl AsRef<Path>, name: &str) -> io::Result<Vec<u8>> {
    let mut buf = [0u8; 32];
    let len = rustix::fs::lgetxattr(path.as_ref(), name, &mut buf).map_err(io::Error::from)?;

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
    use rustix::io::Errno;
    use std::sync::OnceLock;

    static SUPPORTED: OnceLock<bool> = OnceLock::new();

    if let Some(supported) = SUPPORTED.get() {
        return *supported;
    }

    let supported = match probe_socket_xattr() {
        Ok(supported) => supported,
        // Linux keeps the attributes of all sockets in one hash table, and setting one can fail
        // with `EBUSY` while that table is being resized.
        Err(e @ (Errno::MFILE | Errno::NFILE | Errno::NOBUFS | Errno::NOMEM | Errno::BUSY)) => {
            debug!(
                "Failed to probe socket xattr support (errno {}), will retry",
                e.raw_os_error()
            );

            return false;
        }
        Err(e) => {
            debug!(
                "Failed to probe socket xattr support (errno {}), assuming none",
                e.raw_os_error()
            );

            false
        }
    };

    // A concurrent probe reaching the same answer is harmless, so ignore a losing `set`.
    let _ = SUPPORTED.set(supported);

    supported
}

/// Send a message to a Unix socket, including any file descriptors.
///
/// This is a low-level helper that performs the `sendmsg` syscall.
#[doc(hidden)]
pub fn sendmsg(
    fd: impl AsFd,
    buf: &[u8],
    fds: &[BorrowedFd<'_>],
    #[cfg(target_os = "linux")] creds: Option<&crate::connection::PassedCredentials>,
) -> io::Result<usize> {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, sendmsg};
    use std::io::IoSlice;

    #[cfg(target_os = "linux")]
    let mut cmsg_buf =
        [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS), ScmCredentials(1))];
    #[cfg(not(target_os = "linux"))]
    let mut cmsg_buf = [MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
    let mut control = SendAncillaryBuffer::new(&mut cmsg_buf);

    if !fds.is_empty() && !control.push(SendAncillaryMessage::ScmRights(fds)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many file descriptors to send",
        ));
    }

    #[cfg(target_os = "linux")]
    if let Some(creds) = creds {
        // The kernel only passes credentials with a process ID on.
        let Some(pid) = creds.process_id() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "credentials without a process ID can't be passed",
            ));
        };
        let ucred = rustix::net::UCred {
            pid,
            uid: creds.unix_user_id(),
            gid: creds.unix_primary_group_id(),
        };
        if !control.push(SendAncillaryMessage::ScmCredentials(ucred)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "failed to push credentials",
            ));
        }
    }

    let iov = [IoSlice::new(buf)];
    sendmsg(fd.as_fd(), &iov, &mut control, SEND_FLAGS).map_err(io::Error::from)
}

/// Get the peer credentials from a Unix socket.
///
/// This is a low-level helper that fetches credentials using platform-specific APIs.
///
/// # Platform Support
///
/// - **Linux/Android**: Uses `SO_PEERCRED` to get uid and pid. The pid is missing when the peer is
///   invisible in the caller's PID namespace. On Linux, also gets `SO_PEERPIDFD` for process FD,
///   and `SO_PEERGROUPS` for the supplementary groups, from Linux 4.13 on.
/// - **macOS/iOS**: Uses `getpeereid()` for uid and `LOCAL_PEERPID` for pid. The pid is missing
///   once the peer closed its end.
/// - **OpenBSD**: Uses `getpeereid()` for uid and `SO_PEERCRED` for pid.
/// - **NetBSD**: Uses `getpeereid()` for uid and `LOCAL_PEEREID` for pid.
/// - **FreeBSD/DragonFly**: Uses `getpeereid()` for uid. No PID (FIXME: use `LOCAL_PEERCRED`).
pub(crate) fn get_peer_credentials(fd: impl AsFd) -> io::Result<Credentials> {
    use std::os::fd::AsRawFd;

    let fd = fd.as_fd();

    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        use std::os::fd::FromRawFd;

        // Get SO_PEERCRED (uid, gid, pid).
        let ucred = peer_ucred(fd)?;
        // Where the socket holds no credentials of a peer, the kernel tells a user ID of -1, which
        // no process has, rather than fail.
        if ucred.uid == libc::uid_t::MAX {
            return Err(no_peer(fd));
        }
        let uid = rustix::process::Uid::from_raw(ucred.uid);
        // Linux returns a PID of 0 when the peer is invisible in the caller's PID namespace.
        let pid = rustix::process::Pid::from_raw(ucred.pid);
        let primary_gid = rustix::process::Gid::from_raw(ucred.gid);

        // Get SO_PEERGROUPS if available (Linux-only).
        #[cfg(target_os = "linux")]
        let supplementary_gids = peer_groups(fd)?;

        // Get SO_PEERPIDFD if available (Linux-only).
        #[cfg(target_os = "linux")]
        let process_fd = {
            // FIXME: Replace `libc` usage with `rustix` API when it provides SO_PEERPIDFD
            // sockopt: https://github.com/bytecodealliance/rustix/pull/1474
            use core::mem::{MaybeUninit, size_of};

            let mut pidfd = MaybeUninit::<libc::c_int>::zeroed();
            let mut len = size_of::<libc::c_int>() as libc::socklen_t;

            let ret = unsafe {
                libc::getsockopt(
                    fd.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERPIDFD,
                    pidfd.as_mut_ptr().cast(),
                    &mut len,
                )
            };

            // `getsockopt` returns `0` on success or `-1` on error.
            if ret == 0 {
                assert_eq!(
                    len as usize,
                    size_of::<libc::c_int>(),
                    "unexpected getsockopt size"
                );
                let pidfd = unsafe { pidfd.assume_init() };
                Some(unsafe { OwnedFd::from_raw_fd(pidfd) })
            } else {
                let err = io::Error::last_os_error();
                // Leave the FD out where the kernel has none to give: Linux before 6.5 lacks the
                // option (ENOPROTOOPT), and Linux before 6.16 has none for a process that has
                // exited and been reaped (EINVAL or ESRCH).
                if !matches!(
                    err.raw_os_error(),
                    Some(libc::ENOPROTOOPT | libc::EINVAL | libc::ESRCH)
                ) {
                    return Err(err);
                }

                None
            }
        };

        #[cfg(target_os = "android")]
        let creds = Credentials::new(PassedCredentials::new(uid, primary_gid, pid));
        #[cfg(target_os = "linux")]
        let creds = Credentials::new(
            PassedCredentials::new(uid, primary_gid, pid),
            supplementary_gids,
            process_fd,
        );

        Ok(creds)
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        // FIXME: Replace with rustix API when it provides the required API:
        // https://github.com/bytecodealliance/rustix/issues/1533
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;

        let ret = unsafe { libc::getpeereid(fd.as_raw_fd(), &mut uid, &mut gid) };
        if ret != 0 {
            return Err(io::Error::last_os_error());
        }

        let uid = rustix::process::Uid::from_raw(uid);
        let gid = rustix::process::Gid::from_raw(gid);

        // Platform-specific PID fetching.
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let pid = {
            let mut pid: libc::pid_t = 0;
            let mut len = core::mem::size_of::<libc::pid_t>() as libc::socklen_t;

            let ret = unsafe {
                libc::getsockopt(
                    fd.as_raw_fd(),
                    libc::SOL_LOCAL,
                    libc::LOCAL_PEERPID,
                    (&raw mut pid).cast(),
                    &mut len,
                )
            };

            if ret == 0 {
                rustix::process::Pid::from_raw(pid)
            } else {
                let err = io::Error::last_os_error();
                // The socket tells the process of its peer only while it is connected to it,
                // whereas `getpeereid()` tells the user and the group from what the socket kept of
                // them.
                if err.raw_os_error() != Some(libc::ENOTCONN) {
                    return Err(err);
                }

                None
            }
        };

        #[cfg(target_os = "openbsd")]
        let pid = {
            // OpenBSD's SO_PEERCRED returns struct sockpeercred { uid, gid, pid }.
            #[repr(C)]
            struct sockpeercred {
                uid: libc::uid_t,
                gid: libc::gid_t,
                pid: libc::pid_t,
            }

            let mut creds = core::mem::MaybeUninit::<sockpeercred>::zeroed();
            let mut len = core::mem::size_of::<sockpeercred>() as libc::socklen_t;

            let ret = unsafe {
                libc::getsockopt(
                    fd.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    creds.as_mut_ptr().cast(),
                    &mut len,
                )
            };

            if ret != 0 {
                return Err(io::Error::last_os_error());
            }

            let creds = unsafe { creds.assume_init() };
            rustix::process::Pid::from_raw(creds.pid)
        };

        #[cfg(target_os = "netbsd")]
        let pid = {
            // NetBSD's LOCAL_PEEREID returns struct unpcbid { pid, euid, egid }.
            #[repr(C)]
            struct unpcbid {
                unp_pid: libc::pid_t,
                unp_euid: libc::uid_t,
                unp_egid: libc::gid_t,
            }

            const LOCAL_PEEREID: libc::c_int = 3;

            let mut creds = core::mem::MaybeUninit::<unpcbid>::zeroed();
            let mut len = core::mem::size_of::<unpcbid>() as libc::socklen_t;

            let ret = unsafe {
                libc::getsockopt(
                    fd.as_raw_fd(),
                    0, // SOL_LOCAL
                    LOCAL_PEEREID,
                    creds.as_mut_ptr().cast(),
                    &mut len,
                )
            };

            if ret != 0 {
                return Err(io::Error::last_os_error());
            }

            let creds = unsafe { creds.assume_init() };
            rustix::process::Pid::from_raw(creds.unp_pid)
        };

        // FIXME: FreeBSD 13+ has cr_pid in xucred, DragonFly status unknown.
        #[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
        let pid = None;

        Ok(Credentials::new(PassedCredentials::new(uid, gid, pid)))
    }

    #[cfg(not(any(
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "peer credentials not supported on this platform",
        ))
    }
}

/// Read the connection-time credentials of the peer of the socket `fd`, using `SO_PEERCRED`.
///
/// rustix stores the PID in a nonzero type, but Linux returns zero when the peer is invisible in
/// the caller's PID namespace. Constructing rustix's `UCred` with that zero causes undefined
/// behavior (bytecodealliance/rustix#1698).
#[cfg(any(target_os = "android", target_os = "linux"))]
fn peer_ucred(fd: BorrowedFd<'_>) -> io::Result<libc::ucred> {
    use std::os::fd::AsRawFd;

    let mut ucred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `ucred` holds the `len` bytes that the call writes at most, and `fd` stays open for
    // as long as the call lasts.
    let ret = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut ucred).cast(),
            &mut len,
        )
    };
    if ret != 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(ucred)
}

/// The error of the credentials of the peer of `fd`, which holds none: `ENOTCONN` for a socket of
/// a connection, as the BSDs fail `getpeereid(3)` with, and `EINVAL` for a socket of datagrams.
#[cfg(any(target_os = "android", target_os = "linux"))]
fn no_peer(fd: BorrowedFd<'_>) -> io::Error {
    use rustix::net::{SocketType, sockopt::socket_type};

    let errno = match socket_type(fd) {
        Ok(SocketType::STREAM | SocketType::SEQPACKET) => libc::ENOTCONN,
        _ => libc::EINVAL,
    };

    io::Error::from_raw_os_error(errno)
}

/// The supplementary groups that the process of the peer of the socket `fd` had as it connected,
/// from `SO_PEERGROUPS`: none on Linux before 4.13, which has no such option.
///
/// The kernel writes them to a buffer on the stack with a capacity of [`STACK_GROUPS`] groups, from
/// where they are copied to a vector of their size: the lookup allocates once, and not at all for a
/// peer with no supplementary groups. Only a peer with more groups than the buffer holds gets a
/// buffer on the heap.
#[cfg(target_os = "linux")]
fn peer_groups(fd: BorrowedFd<'_>) -> io::Result<Vec<rustix::fs::Gid>> {
    use rustix::fs::Gid;

    let mut buffer: [libc::gid_t; STACK_GROUPS] = [0; STACK_GROUPS];
    let count = match read_peer_groups(fd, &mut buffer) {
        Ok(count) => count,
        Err(e) if e.raw_os_error() == Some(libc::ENOPROTOOPT) => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    if count > buffer.len() {
        return peer_groups_on_heap(fd, count);
    }

    Ok(buffer[..count].iter().copied().map(Gid::from_raw).collect())
}

/// The supplementary groups of the peer of the socket `fd`, read into a buffer on the heap with a
/// capacity of `count` groups, or of as many groups as the peer has, if it has more.
#[cfg(target_os = "linux")]
fn peer_groups_on_heap(fd: BorrowedFd<'_>, mut count: usize) -> io::Result<Vec<rustix::fs::Gid>> {
    use rustix::fs::Gid;

    loop {
        let mut buffer: Vec<libc::gid_t> = vec![0; count];
        count = read_peer_groups(fd, &mut buffer)?;
        if count <= buffer.len() {
            buffer.truncate(count);

            return Ok(buffer.into_iter().map(Gid::from_raw).collect());
        }
    }
}

/// Read the supplementary groups of the peer of the socket `fd` into the buffer `groups`, and
/// return how many groups the peer has. If the buffer is too small for them, read none of them,
/// and return a count larger than the capacity of the buffer.
#[cfg(target_os = "linux")]
fn read_peer_groups(fd: BorrowedFd<'_>, groups: &mut [libc::gid_t]) -> io::Result<usize> {
    use std::os::fd::AsRawFd;

    let size = size_of_val(groups);
    let mut len = libc::socklen_t::try_from(size).unwrap_or(libc::socklen_t::MAX);
    // SAFETY: The buffer `groups` holds the `len` bytes that the call writes at most, and `fd`
    // stays open for as long as the call lasts.
    let ret = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERGROUPS,
            groups.as_mut_ptr().cast(),
            &mut len,
        )
    };
    // The kernel tells the size of the groups, whether they fit in the buffer or not.
    let count = usize::try_from(len).unwrap_or(usize::MAX) / size_of::<libc::gid_t>();
    if ret == 0 {
        return Ok(count);
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::ERANGE) if count > groups.len() => Ok(count),
        _ => Err(err),
    }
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
fn probe_socket_xattr() -> rustix::io::Result<bool> {
    use rustix::{
        fs::{XattrFlags, fsetxattr},
        io::Errno,
        net::{AddressFamily, SocketFlags, SocketType, socket_with},
    };

    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )?;

    match fsetxattr(&fd, "user.zlink.probe", b"1", XattrFlags::empty()) {
        Ok(()) => Ok(true),
        Err(Errno::PERM | Errno::OPNOTSUPP | Errno::NOSYS) => Ok(false),
        Err(e) => Err(e),
    }
}

/// The extended attribute holding a Varlink socket's role or entrypoint marker.
#[cfg(target_os = "linux")]
const VARLINK_XATTR: &str = "user.varlink";

/// The maximum number of file descriptors that can be sent in a single message.
///
/// The value is based on what is used in `zbus`, which comes from sdbus.
const MAX_FDS: usize = 1024;

/// The flags of each [`recvmsg`]: the file descriptors that come along with the bytes are
/// close-on-exec where the platform can receive them so.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd"
))]
const RECV_FLAGS: rustix::net::RecvFlags = rustix::net::RecvFlags::CMSG_CLOEXEC;
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd"
)))]
const RECV_FLAGS: rustix::net::RecvFlags = rustix::net::RecvFlags::empty();

/// The flags of each [`sendmsg`]: a write to a peer that closed its end fails with `EPIPE` rather
/// than raise `SIGPIPE`, which ends a process that doesn't ignore it, where the platform has the
/// flag for that.
#[cfg(not(any(target_vendor = "apple", target_os = "redox", target_os = "vita")))]
const SEND_FLAGS: rustix::net::SendFlags = rustix::net::SendFlags::NOSIGNAL;
// Apple's platforms have the flag from macOS 11 and iOS 14 on, and their earlier releases ignore
// it, but rustix doesn't name it for them.
#[cfg(target_vendor = "apple")]
const SEND_FLAGS: rustix::net::SendFlags =
    rustix::net::SendFlags::from_bits_retain(libc::MSG_NOSIGNAL as u32);
#[cfg(any(target_os = "redox", target_os = "vita"))]
const SEND_FLAGS: rustix::net::SendFlags = rustix::net::SendFlags::empty();

/// The capacity of the buffer on the stack that [`peer_groups`] reads the supplementary groups of a
/// peer into.
///
/// Linux allows a process up to `NGROUPS_MAX` groups, 65536, but most users are in a few, and a
/// buffer for 128 takes 512 bytes.
#[cfg(target_os = "linux")]
const STACK_GROUPS: usize = 128;

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener, UnixStream},
    };

    use super::*;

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
        let listener = UnixListener::bind(&path).unwrap();
        tag_listener(&listener, Some(&path));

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
        let listener = UnixListener::bind_addr(&addr).unwrap();

        // There is no inode to tag; only the socket itself gets a role.
        tag_listener(&listener, None);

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
        let listener = UnixListener::bind(&path).unwrap();

        // The inode exists, but a relative path could resolve elsewhere by the time it is used,
        // so neither helper touches the file system with one.
        tag_listener(&listener, Some(Path::new("test.sock")));
        assert!(read_lxattr(&path, VARLINK_XATTR).is_err());

        let err =
            set_entrypoint_xattr(Path::new("test.sock"), "user.zlink.test", b"1").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    /// Credentials without a process ID fail the write, before anything of it goes over the socket.
    #[test]
    fn credentials_without_a_pid_are_not_passed() {
        use std::io::Read;

        let (a, mut b) = UnixStream::pair().unwrap();
        let uid = rustix::process::getuid();
        let creds = PassedCredentials::new(uid, rustix::process::getgid(), None);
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

    /// A socket that holds no credentials of a peer has none to tell: one that isn't connected, or
    /// a socket of datagrams that `connect(2)` connected, which keeps none of its peer.
    #[test]
    fn a_socket_with_no_peer_has_no_credentials() {
        use rustix::net::{AddressFamily, SocketFlags, SocketType, socket_with};
        use std::os::unix::net::UnixDatagram;

        let unconnected = socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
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

    /// The supplementary groups of a peer are those of its process, read into the buffer on the
    /// stack.
    ///
    /// The peer of a socket pair is this process itself, so its groups are those of this process,
    /// which has fewer of them than the buffer on the stack holds.
    #[test]
    fn peer_groups_are_those_of_its_process() {
        let (socket, _peer) = UnixStream::pair().unwrap();

        let groups = peer_groups(socket.as_fd()).unwrap();

        assert_eq!(groups, rustix::process::getgroups().unwrap());
    }

    /// The lookup of the groups of a peer on the heap reads them all, whatever the capacity of its
    /// buffer at first: with too little, it grows the buffer to fit them all, rather than asking
    /// for them again with the same buffer, forever.
    ///
    /// The peer of a socket pair is this process itself, so its groups are those of this process.
    /// The lookup starts with each capacity from none to one more than the number of groups of the
    /// process, so in a process with two groups or more, as that of the user that CI runs the tests
    /// as, some of the lookups have to grow their buffer.
    #[test]
    fn peer_groups_grow_the_buffer_to_fit_all_of_them() {
        use core::time::Duration;
        use std::{sync::mpsc, thread};

        let groups = rustix::process::getgroups().unwrap();
        let capacities = 0..=groups.len() + 1;
        let (socket, _peer) = UnixStream::pair().unwrap();
        let (sender, receiver) = mpsc::channel();
        // The lookups run on a thread of their own, so that one that never ends fails the test.
        thread::spawn({
            let capacities = capacities.clone();
            move || {
                for capacity in capacities {
                    let found = peer_groups_on_heap(socket.as_fd(), capacity).unwrap();
                    sender.send(found).unwrap();
                }
            }
        });

        for capacity in capacities {
            let found = receiver
                .recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|_| panic!("the lookup from a capacity of {capacity} never ended"));
            assert_eq!(
                found, groups,
                "the groups found from a capacity of {capacity}"
            );
        }
    }

    #[test]
    fn set_entrypoint_xattr_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sock");
        let _listener = UnixListener::bind(&path).unwrap();

        let result = set_entrypoint_xattr(&path, "user.zlink.test", b"1");

        if socket_xattr_supported() {
            result.unwrap();
            assert_eq!(read_lxattr(&path, "user.zlink.test").unwrap(), b"1");
        } else {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Unsupported);
        }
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
