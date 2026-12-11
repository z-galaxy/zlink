//! Shared utilities for peer credentials verification in tests.

#![cfg(feature = "server")]

use zlink::connection::{Credentials, Gid, Pid, Uid};

/// Verify that the given credentials match the current process.
///
/// Returns `Ok(())` if all checks pass, or `Err(message)` describing the failure.
pub fn verify_credentials(creds: &Credentials) -> Result<(), &'static str> {
    verify_uid(creds)?;
    verify_pid(creds)?;
    verify_gid(creds)?;
    #[cfg(target_os = "linux")]
    verify_pidfd(creds)?;
    Ok(())
}

/// Verify UID matches current process.
pub fn verify_uid(creds: &Credentials) -> Result<(), &'static str> {
    if creds.unix_user_id() != own_uid() {
        return Err("UID does not match current process");
    }
    Ok(())
}

/// Verify GID matches current process.
pub fn verify_gid(creds: &Credentials) -> Result<(), &'static str> {
    if creds.unix_primary_group_id() != own_gid() {
        return Err("GID does not match current process");
    }
    Ok(())
}

/// Verify PID matches current process.
///
/// On FreeBSD before 13, and on DragonFly BSD, the PID is missing.
pub fn verify_pid(creds: &Credentials) -> Result<(), &'static str> {
    let expected_pid = Pid::from_raw(std::process::id()).unwrap();
    let pid_ok = is_pid_valid(creds.process_id(), expected_pid);
    if !pid_ok {
        return Err("PID does not match current process");
    }
    Ok(())
}

/// Check if the credential PID matches expected, accounting for platform quirks.
fn is_pid_valid(actual: Option<Pid>, expected: Pid) -> bool {
    #[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
    {
        // FreeBSD tells the PID of a peer from 13 on, and DragonFly BSD not at all.
        actual.is_none() || actual == Some(expected)
    }
    #[cfg(not(any(target_os = "freebsd", target_os = "dragonfly")))]
    {
        actual == Some(expected)
    }
}

/// Verify pidfd refers to the current process (Linux only).
#[cfg(target_os = "linux")]
pub fn verify_pidfd(creds: &Credentials) -> Result<(), &'static str> {
    use std::os::fd::{AsFd, AsRawFd};

    let fd_num = creds
        .process_fd()
        .ok_or("No Process FD")?
        .as_fd()
        .as_raw_fd();
    if fd_num < 0 {
        return Err("Process FD is invalid");
    }

    // Read /proc/self/fdinfo to verify pidfd refers to correct process.
    let fdinfo_path = format!("/proc/self/fdinfo/{}", fd_num);
    let fdinfo =
        std::fs::read_to_string(&fdinfo_path).map_err(|_| "Failed to read fdinfo for pidfd")?;

    let expected_pid = Pid::from_raw(std::process::id()).unwrap();
    let pid_matches = fdinfo
        .lines()
        .find(|line| line.starts_with("Pid:"))
        .and_then(|line| line.strip_prefix("Pid:"))
        .and_then(|s| s.trim().parse::<u32>().ok())
        .and_then(Pid::from_raw)
        .is_some_and(|pid| pid == expected_pid);

    if !pid_matches {
        return Err("pidfd does not refer to the current process");
    }
    Ok(())
}

/// The ID of the user of the current process.
pub fn own_uid() -> Uid {
    // SAFETY: `getuid` has no preconditions, and can't fail.
    Uid::from_raw(unsafe { libc::getuid() })
}

/// The ID of the group of the current process.
pub fn own_gid() -> Gid {
    // SAFETY: `getgid` has no preconditions, and can't fail.
    Gid::from_raw(unsafe { libc::getgid() })
}
