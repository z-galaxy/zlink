//! A watch of the entries of a directory through `inotify(7)`, for the tests of the listeners of
//! the runtime crates.

use std::{
    ffi::{CString, OsString},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::{OsStrExt, OsStringExt},
    },
    path::Path,
};

/// A watch of the entries of a directory being created and of changes to their attributes.
///
/// It's meant for tests: it reads the changes without waiting for any (see [`DirWatch::changes`]).
#[derive(Debug)]
pub struct DirWatch {
    fd: OwnedFd,
}

impl DirWatch {
    /// Watch the entries of `dir`.
    pub fn new(dir: &Path) -> io::Result<Self> {
        // SAFETY: The call takes no pointers.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: The call opened `fd` for this process, and nothing else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let dir = CString::new(dir.as_os_str().as_bytes())?;
        // SAFETY: `dir` is a C string, and `fd` stays open for as long as the call lasts.
        let ret = unsafe {
            libc::inotify_add_watch(
                fd.as_raw_fd(),
                dir.as_ptr(),
                libc::IN_CREATE | libc::IN_ATTRIB,
            )
        };
        if ret < 0 {
            return Err(io::Error::last_os_error());
        }

        Ok(Self { fd })
    }

    /// The changes to the entries since the last call, in their order, each with the name of its
    /// entry.
    ///
    /// The kernel queues the events of a change before the call that made it returns, so this
    /// doesn't wait for any.
    pub fn changes(&self) -> io::Result<Vec<(OsString, Change)>> {
        // Room for many events, with names up to `NAME_MAX` bytes.
        let mut buf = vec![0u8; 32 * 1024];
        let mut changes = Vec::new();
        loop {
            // SAFETY: `buf` has room for the `buf.len()` bytes that the call writes at most, and
            // `fd` stays open for as long as the call lasts.
            let len =
                unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            // The call returns -1 if it fails.
            let Ok(len) = usize::try_from(len) else {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::WouldBlock {
                    return Ok(changes);
                }

                return Err(e);
            };
            let bytes = &buf[..len];
            let mut pos = 0;
            while pos < len {
                // SAFETY: The call writes whole events, each a header followed by `len` bytes of
                // its name, padded with NUL bytes, so a header starts at `pos`. It isn't
                // necessarily aligned in `bytes`, so it's read unaligned.
                let header = unsafe {
                    bytes[pos..]
                        .as_ptr()
                        .cast::<libc::inotify_event>()
                        .read_unaligned()
                };
                let name_start = pos + size_of::<libc::inotify_event>();
                let name = &bytes[name_start..name_start + header.len as usize];
                let name_len = name.iter().position(|b| *b == 0).unwrap_or(name.len());
                let name = OsString::from_vec(name[..name_len].to_vec());
                pos = name_start + header.len as usize;
                // The other events are about the watch itself, such as its removal.
                if header.mask & libc::IN_CREATE != 0 {
                    changes.push((name, Change::Created));
                } else if header.mask & libc::IN_ATTRIB != 0 {
                    changes.push((name, Change::Attributes));
                }
            }
        }
    }
}

/// A change to an entry of a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The entry was created (`IN_CREATE`).
    Created,
    /// The attributes of the entry changed (`IN_ATTRIB`), such as its timestamps or its extended
    /// attributes.
    Attributes,
}
