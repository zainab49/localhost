//! Thin wrappers around the Linux `epoll` syscalls.
//!
//! The whole server multiplexes every listener, client socket and CGI pipe
//! through a *single* epoll instance created by [`create_epoll`].

use std::io;
use std::os::unix::io::RawFd;

use libc;

/// Create the single epoll instance used by the entire server.
pub fn create_epoll() -> Result<RawFd, String> {
    let fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
    if fd < 0 {
        return Err(format!("epoll_create1: {}", io::Error::last_os_error()));
    }
    Ok(fd)
}

/// Register a file descriptor with the epoll instance.
pub fn add(epoll_fd: RawFd, fd: RawFd, events: u32) -> Result<(), String> {
    let mut ev = libc::epoll_event { events, u64: fd as u64 };
    if unsafe { libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_ADD, fd, &mut ev) } < 0 {
        return Err(format!("epoll_ctl ADD fd={}: {}", fd, io::Error::last_os_error()));
    }
    Ok(())
}

/// Change the interest set of an already-registered file descriptor.
pub fn modify(epoll_fd: RawFd, fd: RawFd, events: u32) {
    let mut ev = libc::epoll_event { events, u64: fd as u64 };
    unsafe { libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_MOD, fd, &mut ev); }
}

/// Remove a file descriptor from the epoll instance (used on client cleanup).
pub fn remove_fd(epoll_fd: RawFd, fd: RawFd) {
    unsafe { libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_DEL, fd, std::ptr::null_mut()); }
}
