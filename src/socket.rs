//! Listening-socket setup: create a non-blocking TCP listener bound to a
//! host:port pair.

use std::io;
use std::os::unix::io::RawFd;

use libc;

/// Put a file descriptor into non-blocking mode via `O_NONBLOCK`, so all I/O
/// is driven cooperatively by epoll rather than blocking the event loop.
pub fn set_nonblocking(fd: RawFd) -> Result<(), String> {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL, 0);
        if flags < 0 {
            return Err(format!("fcntl F_GETFL: {}", io::Error::last_os_error()));
        }
        if libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(format!("fcntl F_SETFL O_NONBLOCK: {}", io::Error::last_os_error()));
        }
    }
    Ok(())
}

/// Create, bind and listen on a non-blocking TCP socket for `host:port`.
pub fn create_listener(host: &str, port: u16) -> Result<RawFd, String> {
    let fd = unsafe {
        libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0)
    };
    if fd < 0 {
        return Err(format!("socket: {}", io::Error::last_os_error()));
    }

    // Non-blocking listener so accept() never blocks the event loop.
    set_nonblocking(fd)?;

    let optval: libc::c_int = 1;
    unsafe {
        libc::setsockopt(
            fd, libc::SOL_SOCKET, libc::SO_REUSEADDR,
            &optval as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        libc::setsockopt(
            fd, libc::SOL_SOCKET, libc::SO_REUSEPORT,
            &optval as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }

    let addr = build_sockaddr(host, port)
        .ok_or_else(|| format!("Invalid address: '{}'", host))?;

    if unsafe {
        libc::bind(
            fd,
            &addr as *const _ as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    } < 0
    {
        unsafe { libc::close(fd); }
        return Err(format!("bind {}:{}: {}", host, port, io::Error::last_os_error()));
    }

    if unsafe { libc::listen(fd, 1024) } < 0 {
        unsafe { libc::close(fd); }
        return Err(format!("listen: {}", io::Error::last_os_error()));
    }

    Ok(fd)
}

fn build_sockaddr(host: &str, port: u16) -> Option<libc::sockaddr_in> {
    let ip: u32 = if host == "0.0.0.0" || host.is_empty() {
        libc::INADDR_ANY
    } else {
        let parts: Vec<u8> = host.split('.').filter_map(|p| p.parse().ok()).collect();
        if parts.len() != 4 {
            return None;
        }
        u32::from_be_bytes([parts[0], parts[1], parts[2], parts[3]])
    };

    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    addr.sin_family = libc::AF_INET as libc::sa_family_t;
    addr.sin_port = port.to_be();
    addr.sin_addr = libc::in_addr { s_addr: ip.to_be() };
    Some(addr)
}
