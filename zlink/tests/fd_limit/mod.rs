//! The limit on the file descriptors that the process can open, for the tests that lower it.
//!
//! It's the limit of the whole process, so each of these tests has a binary of its own.

use std::{fs::File, io, mem, os::fd::AsRawFd};

/// The number of the next file descriptor that the process opens.
pub fn lowest_free_fd() -> libc::rlim_t {
    // The kernel gives a file descriptor the lowest number that no other has.
    File::open("/dev/null").unwrap().as_raw_fd() as libc::rlim_t
}

/// Set the limit on the file descriptors that the process can open, and give the old one back.
pub fn set_fd_limit(new: libc::rlim_t) -> libc::rlim_t {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is an `rlimit` for `getrlimit` to fill.
    let ret = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) };
    assert_eq!(ret, 0, "{}", io::Error::last_os_error());
    let old = mem::replace(&mut limit.rlim_cur, new);
    // SAFETY: `limit` is an `rlimit`, which `setrlimit` only reads.
    let ret = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) };
    assert_eq!(ret, 0, "{}", io::Error::last_os_error());

    old
}
