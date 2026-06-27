use std::collections::HashMap;
use std::io;
use std::os::unix::io::RawFd;

use libc;

use crate::cgi::{self, CgiJob};
use crate::config::ServerConfig;
use crate::connection::{ConnState, Connection};
use crate::handler::{self, HandlerResult};
use crate::request::ParseState;
use crate::response::Response;
use crate::session::SessionStore;

const CONN_TIMEOUT_SECS: u64 = 30;
const CGI_TIMEOUT_SECS: u64 = 60;
const MAX_EVENTS: usize = 1024;
const EPOLL_WAIT_MS: i32 = 1000;

struct Listener {
    fd: RawFd,
    config_idx: usize,
}

struct CgiState {
    job: CgiJob,
    client_fd: RawFd,
    keep_alive: bool,
    started: std::time::Instant,
}

pub fn run(configs: Vec<ServerConfig>) -> Result<(), String> {
    let epoll_fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
    if epoll_fd < 0 {
        return Err(format!("epoll_create1: {}", io::Error::last_os_error()));
    }

    let mut listeners: Vec<Listener> = Vec::new();
    let mut connections: HashMap<RawFd, Connection> = HashMap::new();
    let mut cgi_jobs: HashMap<RawFd, CgiState> = HashMap::new(); // pipe_rd → CgiState
    let mut cgi_write_fds: HashMap<RawFd, RawFd> = HashMap::new(); // pipe_wr → pipe_rd
    let mut sessions = SessionStore::new();

    // Bind listening sockets (deduplicate host:port pairs)
    let mut seen: HashMap<(String, u16), ()> = HashMap::new();
    for (idx, cfg) in configs.iter().enumerate() {
        for &port in &cfg.ports {
            let key = (cfg.host.clone(), port);
            if seen.contains_key(&key) {
                continue;
            }
            seen.insert(key, ());
            let fd = create_listener(&cfg.host, port)?;
            epoll_add(epoll_fd, fd, libc::EPOLLIN as u32)?;
            listeners.push(Listener { fd, config_idx: idx });
            eprintln!("[server] Listening on {}:{}", cfg.host, port);
        }
    }

    let mut events = vec![libc::epoll_event { events: 0, u64: 0 }; MAX_EVENTS];

    loop {
        // ── Housekeeping ────────────────────────────────────────────────────
        cgi::reap_children();
        sessions.purge_expired();

        let now = std::time::Instant::now();

        // Collect timed-out clients
        let timed_out: Vec<RawFd> = connections
            .values()
            .filter(|c| c.is_timed_out(CONN_TIMEOUT_SECS))
            .map(|c| c.fd)
            .collect();
        for fd in timed_out {
            close_connection(fd, epoll_fd, &mut connections);
        }

        // Collect timed-out CGI jobs
        let timed_out_cgi: Vec<RawFd> = cgi_jobs
            .iter()
            .filter(|(_, s)| now.duration_since(s.started).as_secs() >= CGI_TIMEOUT_SECS)
            .map(|(k, _)| *k)
            .collect();
        for pipe_rd in timed_out_cgi {
            kill_cgi_job(pipe_rd, epoll_fd, &mut cgi_jobs, &mut cgi_write_fds, &mut connections);
        }

        // ── epoll_wait ──────────────────────────────────────────────────────
        let n = unsafe {
            libc::epoll_wait(epoll_fd, events.as_mut_ptr(), MAX_EVENTS as i32, EPOLL_WAIT_MS)
        };

        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            eprintln!("[server] epoll_wait: {}", err);
            continue;
        }

        // ── Dispatch ────────────────────────────────────────────────────────
        for i in 0..n as usize {
            let ev_fd = events[i].u64 as RawFd;
            let ev_flags = events[i].events;

            // Listener: accept new connections
            if let Some(l) = listeners.iter().find(|l| l.fd == ev_fd) {
                accept_connections(ev_fd, l.config_idx, epoll_fd, &mut connections);
                continue;
            }

            // CGI stdin write pipe
            if let Some(&rd_fd) = cgi_write_fds.get(&ev_fd) {
                if ev_flags & libc::EPOLLOUT as u32 != 0 {
                    flush_cgi_stdin(rd_fd, epoll_fd, &mut cgi_jobs, &mut cgi_write_fds);
                }
                if ev_flags & (libc::EPOLLERR | libc::EPOLLHUP) as u32 != 0 {
                    close_cgi_write_pipe(ev_fd, rd_fd, epoll_fd, &mut cgi_jobs, &mut cgi_write_fds);
                }
                continue;
            }

            // CGI stdout read pipe
            if cgi_jobs.contains_key(&ev_fd) {
                let pipe_rd = ev_fd;
                let mut got_eof = false;

                if ev_flags & libc::EPOLLIN as u32 != 0 {
                    got_eof = drain_cgi_pipe(pipe_rd, &mut cgi_jobs);
                }

                if got_eof || ev_flags & (libc::EPOLLHUP | libc::EPOLLERR) as u32 != 0 {
                    finalise_cgi(
                        pipe_rd,
                        epoll_fd,
                        &mut cgi_jobs,
                        &mut cgi_write_fds,
                        &mut connections,
                    );
                }
                continue;
            }

            // Client connection
            if ev_flags & (libc::EPOLLHUP | libc::EPOLLERR) as u32 != 0 {
                close_connection(ev_fd, epoll_fd, &mut connections);
                continue;
            }

            if ev_flags & libc::EPOLLIN as u32 != 0 {
                handle_client_read(
                    ev_fd,
                    epoll_fd,
                    &mut connections,
                    &mut cgi_jobs,
                    &mut cgi_write_fds,
                    &configs,
                    &mut sessions,
                );
            }

            if ev_flags & libc::EPOLLOUT as u32 != 0 {
                handle_client_write(ev_fd, epoll_fd, &mut connections);
            }
        }
    }
}

// ─────────────────────────── Accept ─────────────────────────────────────────

fn accept_connections(
    listener_fd: RawFd,
    config_idx: usize,
    epoll_fd: RawFd,
    connections: &mut HashMap<RawFd, Connection>,
) {
    loop {
        let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        let mut addrlen = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;

        let client_fd = unsafe {
            libc::accept4(
                listener_fd,
                &mut addr as *mut _ as *mut libc::sockaddr,
                &mut addrlen,
                libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            )
        };

        if client_fd < 0 {
            let errno = unsafe { *libc::__errno_location() };
            if errno == libc::EAGAIN || errno == libc::EWOULDBLOCK {
                break;
            }
            eprintln!("[accept] error: {}", io::Error::last_os_error());
            break;
        }

        let peer = format!(
            "{}.{}.{}.{}:{}",
            (addr.sin_addr.s_addr) & 0xff,
            (addr.sin_addr.s_addr >> 8) & 0xff,
            (addr.sin_addr.s_addr >> 16) & 0xff,
            (addr.sin_addr.s_addr >> 24) & 0xff,
            u16::from_be(addr.sin_port)
        );

        if epoll_add(
            epoll_fd,
            client_fd,
            (libc::EPOLLIN | libc::EPOLLERR | libc::EPOLLHUP) as u32,
        )
        .is_ok()
        {
            connections.insert(client_fd, Connection::new(client_fd, config_idx, peer));
        } else {
            unsafe { libc::close(client_fd); }
        }
    }
}

// ─────────────────────────── Read ───────────────────────────────────────────

fn handle_client_read(
    fd: RawFd,
    epoll_fd: RawFd,
    connections: &mut HashMap<RawFd, Connection>,
    cgi_jobs: &mut HashMap<RawFd, CgiState>,
    cgi_write_fds: &mut HashMap<RawFd, RawFd>,
    configs: &[ServerConfig],
    sessions: &mut SessionStore,
) {
    let mut tmp_buf = [0u8; 16384];

    loop {
        let n = unsafe {
            libc::read(fd, tmp_buf.as_mut_ptr() as *mut libc::c_void, tmp_buf.len())
        };

        if n < 0 {
            let errno = unsafe { *libc::__errno_location() };
            if errno == libc::EAGAIN || errno == libc::EWOULDBLOCK {
                break;
            }
            close_connection(fd, epoll_fd, connections);
            return;
        }

        if n == 0 {
            close_connection(fd, epoll_fd, connections);
            return;
        }

        // Feed data to parser — borrow ends here
        let state = match connections.get_mut(&fd) {
            Some(c) => c.feed(&tmp_buf[..n as usize]),
            None => return,
        };

        match state {
            ParseState::Incomplete => {}

            ParseState::Complete => {
                // Extract parsed request — short mutable borrow
                let req = {
                    let opt = connections.get_mut(&fd).and_then(|c| c.parser.take_request());
                    match opt {
                        Some(r) => r,
                        None => {
                            close_connection(fd, epoll_fd, connections);
                            return;
                        }
                    }
                };

                // Resolve virtual host — short immutable borrow
                let default_idx = connections.get(&fd).map(|c| c.config_idx).unwrap_or(0);
                let config_idx = resolve_config(&req, default_idx, configs);

                // Store resolved index — short mutable borrow
                if let Some(c) = connections.get_mut(&fd) {
                    c.config_idx = config_idx;
                }

                let config = &configs[config_idx];
                let result = handler::handle(&req, config, sessions);

                match result {
                    HandlerResult::Response(resp, keep_alive) => {
                        let bytes = resp.to_bytes(keep_alive);
                        if let Some(c) = connections.get_mut(&fd) {
                            c.queue_response(bytes, keep_alive);
                        }
                        epoll_mod(
                            epoll_fd,
                            fd,
                            (libc::EPOLLIN | libc::EPOLLOUT | libc::EPOLLERR | libc::EPOLLHUP) as u32,
                        );
                    }

                    HandlerResult::Cgi(mut job, keep_alive) => {
                        let pipe_rd = job.pipe_read;
                        let pipe_wr = job.pipe_write;
                        job.client_fd = fd;

                        let _ = epoll_add(
                            epoll_fd,
                            pipe_rd,
                            (libc::EPOLLIN | libc::EPOLLHUP | libc::EPOLLERR) as u32,
                        );

                        if !job.body.is_empty() && pipe_wr >= 0 {
                            let _ = epoll_add(
                                epoll_fd,
                                pipe_wr,
                                (libc::EPOLLOUT | libc::EPOLLERR | libc::EPOLLHUP) as u32,
                            );
                            cgi_write_fds.insert(pipe_wr, pipe_rd);
                        } else {
                            // No body to send: close write end immediately
                            unsafe { libc::close(pipe_wr); }
                            job.pipe_write = -1;
                            job.write_done = true;
                        }

                        cgi_jobs.insert(pipe_rd, CgiState {
                            job,
                            client_fd: fd,
                            keep_alive,
                            started: std::time::Instant::now(),
                        });

                        // Suspend reading from client while CGI runs
                        if let Some(c) = connections.get_mut(&fd) {
                            c.state = ConnState::WaitingCgi;
                        }
                        epoll_mod(epoll_fd, fd, (libc::EPOLLERR | libc::EPOLLHUP) as u32);
                    }
                }
                return;
            }

            ParseState::Error(code) => {
                let body = crate::response::build_error_page(code);
                let resp = Response::new(code).with_body(body, "text/html; charset=utf-8");
                let bytes = resp.to_bytes(false);
                if let Some(c) = connections.get_mut(&fd) {
                    c.queue_response(bytes, false);
                }
                epoll_mod(
                    epoll_fd,
                    fd,
                    (libc::EPOLLOUT | libc::EPOLLERR | libc::EPOLLHUP) as u32,
                );
                return;
            }
        }
    }
}

// ─────────────────────────── Write ──────────────────────────────────────────

fn handle_client_write(fd: RawFd, epoll_fd: RawFd, connections: &mut HashMap<RawFd, Connection>) {
    loop {
        // Get current write position and buffer info — short immutable borrow
        let (done, write_pos, buf_len) = match connections.get(&fd) {
            Some(c) => (c.write_done(), c.write_pos, c.write_buf.len()),
            None => return,
        };

        if done {
            break;
        }

        // Obtain raw pointer to unwritten slice — borrow ends after this block
        let (buf_ptr, to_write) = {
            let c = match connections.get(&fd) {
                Some(c) => c,
                None => return,
            };
            (&c.write_buf[write_pos] as *const u8, buf_len - write_pos)
        };

        let n = unsafe { libc::write(fd, buf_ptr as *const libc::c_void, to_write) };

        if n < 0 {
            let errno = unsafe { *libc::__errno_location() };
            if errno == libc::EAGAIN || errno == libc::EWOULDBLOCK {
                return;
            }
            close_connection(fd, epoll_fd, connections);
            return;
        }

        // Update write position — short mutable borrow
        if let Some(c) = connections.get_mut(&fd) {
            c.write_pos += n as usize;
            c.touch();
        }
    }

    // All bytes sent — keep-alive or close
    let keep_alive = connections.get(&fd).map(|c| c.keep_alive).unwrap_or(false);
    if keep_alive {
        if let Some(c) = connections.get_mut(&fd) {
            c.reset_for_next_request();
        }
        epoll_mod(epoll_fd, fd, (libc::EPOLLIN | libc::EPOLLERR | libc::EPOLLHUP) as u32);
    } else {
        close_connection(fd, epoll_fd, connections);
    }
}

// ─────────────────────────── CGI I/O ────────────────────────────────────────

fn flush_cgi_stdin(
    rd_fd: RawFd,
    epoll_fd: RawFd,
    cgi_jobs: &mut HashMap<RawFd, CgiState>,
    cgi_write_fds: &mut HashMap<RawFd, RawFd>,
) {
    loop {
        // Short immutable borrow to read current state
        let (write_done, pipe_wr, written, body_len) = match cgi_jobs.get(&rd_fd) {
            Some(s) => (s.job.write_done, s.job.pipe_write, s.job.body_written, s.job.body.len()),
            None => return,
        };

        if write_done {
            return;
        }

        if written >= body_len {
            close_cgi_write_pipe(pipe_wr, rd_fd, epoll_fd, cgi_jobs, cgi_write_fds);
            return;
        }

        // Get pointer to unwritten data — borrow ends after this block
        let (buf_ptr, to_write) = {
            let s = cgi_jobs.get(&rd_fd).unwrap();
            (&s.job.body[written] as *const u8, body_len - written)
        };

        let n = unsafe {
            libc::write(pipe_wr, buf_ptr as *const libc::c_void, to_write)
        };

        if n < 0 {
            let errno = unsafe { *libc::__errno_location() };
            if errno == libc::EAGAIN || errno == libc::EWOULDBLOCK {
                return;
            }
            close_cgi_write_pipe(pipe_wr, rd_fd, epoll_fd, cgi_jobs, cgi_write_fds);
            return;
        }

        // Update written count — short mutable borrow
        if let Some(s) = cgi_jobs.get_mut(&rd_fd) {
            s.job.body_written += n as usize;
        }
    }
}

fn close_cgi_write_pipe(
    wr_fd: RawFd,
    rd_fd: RawFd,
    epoll_fd: RawFd,
    cgi_jobs: &mut HashMap<RawFd, CgiState>,
    cgi_write_fds: &mut HashMap<RawFd, RawFd>,
) {
    epoll_del(epoll_fd, wr_fd);
    unsafe { libc::close(wr_fd); }
    cgi_write_fds.remove(&wr_fd);
    if let Some(s) = cgi_jobs.get_mut(&rd_fd) {
        s.job.pipe_write = -1;
        s.job.write_done = true;
    }
}

/// Drain all currently available bytes from the CGI stdout pipe.
/// Returns `true` if EOF was reached (CGI exited and wrote all output).
fn drain_cgi_pipe(pipe_rd: RawFd, cgi_jobs: &mut HashMap<RawFd, CgiState>) -> bool {
    let mut tmp = [0u8; 16384];
    loop {
        let n = unsafe {
            libc::read(pipe_rd, tmp.as_mut_ptr() as *mut libc::c_void, tmp.len())
        };
        if n == 0 {
            return true; // EOF
        }
        if n < 0 {
            let errno = unsafe { *libc::__errno_location() };
            return errno != libc::EAGAIN && errno != libc::EWOULDBLOCK;
        }
        if let Some(s) = cgi_jobs.get_mut(&pipe_rd) {
            s.job.output.extend_from_slice(&tmp[..n as usize]);
        }
    }
}

fn finalise_cgi(
    pipe_rd: RawFd,
    epoll_fd: RawFd,
    cgi_jobs: &mut HashMap<RawFd, CgiState>,
    cgi_write_fds: &mut HashMap<RawFd, RawFd>,
    connections: &mut HashMap<RawFd, Connection>,
) {
    // Final drain (return value not needed here)
    let _ = drain_cgi_pipe(pipe_rd, cgi_jobs);

    let state = match cgi_jobs.remove(&pipe_rd) {
        Some(s) => s,
        None => return,
    };

    epoll_del(epoll_fd, pipe_rd);
    unsafe { libc::close(pipe_rd); }

    if state.job.pipe_write >= 0 {
        epoll_del(epoll_fd, state.job.pipe_write);
        unsafe { libc::close(state.job.pipe_write); }
        cgi_write_fds.remove(&state.job.pipe_write);
    }

    unsafe { libc::waitpid(state.job.pid, std::ptr::null_mut(), libc::WNOHANG); }

    let client_fd = state.client_fd;
    let keep_alive = state.keep_alive;

    let (status, cgi_headers, body) = cgi::parse_cgi_output(&state.job.output);
    let mut resp = Response::new(status);
    for (k, v) in cgi_headers {
        resp.headers.insert(k, v);
    }
    resp.headers.insert("Content-Length".to_string(), body.len().to_string());
    resp.body = body;

    let bytes = resp.to_bytes(keep_alive);
    if let Some(c) = connections.get_mut(&client_fd) {
        c.queue_response(bytes, keep_alive);
        epoll_mod(
            epoll_fd,
            client_fd,
            (libc::EPOLLIN | libc::EPOLLOUT | libc::EPOLLERR | libc::EPOLLHUP) as u32,
        );
    }
}

fn kill_cgi_job(
    pipe_rd: RawFd,
    epoll_fd: RawFd,
    cgi_jobs: &mut HashMap<RawFd, CgiState>,
    cgi_write_fds: &mut HashMap<RawFd, RawFd>,
    connections: &mut HashMap<RawFd, Connection>,
) {
    let (pid, client_fd, pipe_wr) = match cgi_jobs.get(&pipe_rd) {
        Some(s) => (s.job.pid, s.client_fd, s.job.pipe_write),
        None => return,
    };

    unsafe { libc::kill(pid, libc::SIGKILL); }

    // Send 504 Gateway Timeout to client
    let body = crate::response::build_error_page(504);
    let resp = Response::new(504).with_body(body, "text/html; charset=utf-8");
    let bytes = resp.to_bytes(false);
    if let Some(c) = connections.get_mut(&client_fd) {
        c.queue_response(bytes, false);
        epoll_mod(epoll_fd, client_fd, (libc::EPOLLOUT | libc::EPOLLERR | libc::EPOLLHUP) as u32);
    }

    cgi_jobs.remove(&pipe_rd);
    epoll_del(epoll_fd, pipe_rd);
    unsafe { libc::close(pipe_rd); }

    if pipe_wr >= 0 {
        epoll_del(epoll_fd, pipe_wr);
        unsafe { libc::close(pipe_wr); }
        cgi_write_fds.remove(&pipe_wr);
    }

    unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0); }
}

// ─────────────────────────── Utilities ──────────────────────────────────────

fn close_connection(fd: RawFd, epoll_fd: RawFd, connections: &mut HashMap<RawFd, Connection>) {
    epoll_del(epoll_fd, fd);
    unsafe { libc::close(fd); }
    connections.remove(&fd);
}

fn resolve_config(req: &crate::request::Request, default_idx: usize, configs: &[ServerConfig]) -> usize {
    let host = req.host();
    let host = host.split(':').next().unwrap_or(host).trim();
    if host.is_empty() {
        return default_idx;
    }
    for (i, cfg) in configs.iter().enumerate() {
        if cfg.server_names.iter().any(|n| n == host) {
            return i;
        }
    }
    default_idx
}

fn create_listener(host: &str, port: u16) -> Result<RawFd, String> {
    let fd = unsafe {
        libc::socket(
            libc::AF_INET,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(format!("socket: {}", io::Error::last_os_error()));
    }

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

fn epoll_add(epoll_fd: RawFd, fd: RawFd, events: u32) -> Result<(), String> {
    let mut ev = libc::epoll_event { events, u64: fd as u64 };
    if unsafe { libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_ADD, fd, &mut ev) } < 0 {
        return Err(format!("epoll_ctl ADD fd={}: {}", fd, io::Error::last_os_error()));
    }
    Ok(())
}

fn epoll_mod(epoll_fd: RawFd, fd: RawFd, events: u32) {
    let mut ev = libc::epoll_event { events, u64: fd as u64 };
    unsafe { libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_MOD, fd, &mut ev); }
}

fn epoll_del(epoll_fd: RawFd, fd: RawFd) {
    unsafe { libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_DEL, fd, std::ptr::null_mut()); }
}
