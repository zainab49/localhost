use std::collections::HashMap;
use std::ffi::CString;
use std::os::unix::io::RawFd;

use libc;

use crate::request::Request;

/// Everything the event loop needs to track an in-flight CGI process.
pub struct CgiJob {
    pub client_fd: RawFd,
    pub pid: libc::pid_t,
    /// Read end of the CGI stdout pipe — added to epoll.
    pub pipe_read: RawFd,
    /// Write end of the CGI stdin pipe — we write request body here.
    /// Set to -1 once we have finished writing.
    pub pipe_write: RawFd,
    /// Buffered output from the CGI (grows as we read).
    pub output: Vec<u8>,
    /// How many bytes of the request body we have written so far.
    pub body_written: usize,
    /// Full request body to send to CGI stdin.
    pub body: Vec<u8>,
    /// Did we close the write end?
    pub write_done: bool,
}

/// Spawn a CGI child process.
///
/// Returns the `CgiJob` on success.  On failure we return the HTTP error code
/// that the caller should send back to the client.
pub fn spawn(
    interpreter: &str,
    script_path: &str,
    req: &Request,
    server_name: &str,
    server_port: u16,
) -> Result<CgiJob, u16> {
    // pipe[0] = read end, pipe[1] = write end
    let mut stdin_pipe = [0i32; 2];
    let mut stdout_pipe = [0i32; 2];

    unsafe {
        if libc::pipe(stdin_pipe.as_mut_ptr()) != 0 {
            return Err(500);
        }
        if libc::pipe(stdout_pipe.as_mut_ptr()) != 0 {
            libc::close(stdin_pipe[0]);
            libc::close(stdin_pipe[1]);
            return Err(500);
        }
    }

    // Set stdout_pipe[0] (read end) non-blocking so epoll can drive it.
    set_nonblocking(stdout_pipe[0]);

    // Prepare environment variables
    let env = build_env(req, script_path, server_name, server_port);

    let pid = unsafe { libc::fork() };
    match pid {
        -1 => {
            unsafe {
                libc::close(stdin_pipe[0]);
                libc::close(stdin_pipe[1]);
                libc::close(stdout_pipe[0]);
                libc::close(stdout_pipe[1]);
            }
            Err(500)
        }
        0 => {
            // ---- Child process ----
            unsafe {
                // Redirect stdin ← stdin_pipe[0]
                libc::dup2(stdin_pipe[0], libc::STDIN_FILENO);
                // Redirect stdout → stdout_pipe[1]
                libc::dup2(stdout_pipe[1], libc::STDOUT_FILENO);
                // Redirect stderr → /dev/null to avoid cluttering the parent
                let devnull = libc::open(
                    b"/dev/null\0".as_ptr() as *const libc::c_char,
                    libc::O_WRONLY,
                );
                if devnull >= 0 {
                    libc::dup2(devnull, libc::STDERR_FILENO);
                    libc::close(devnull);
                }

                // Close all pipe ends we no longer need
                libc::close(stdin_pipe[0]);
                libc::close(stdin_pipe[1]);
                libc::close(stdout_pipe[0]);
                libc::close(stdout_pipe[1]);

                // Build argv: [interpreter, script_file]
                // We chdir into the script's directory below, so exec with just
                // the file name — passing the full (relative) path would resolve
                // it against the new cwd and fail to find the script.
                let interp_c = CString::new(interpreter).unwrap_or_default();
                let script_file = std::path::Path::new(script_path)
                    .file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_else(|| script_path.to_string());
                let script_c = CString::new(script_file).unwrap_or_default();
                let argv: Vec<*const libc::c_char> = vec![
                    interp_c.as_ptr(),
                    script_c.as_ptr(),
                    std::ptr::null(),
                ];

                // Build envp
                let env_cstrings: Vec<CString> = env
                    .iter()
                    .map(|(k, v)| {
                        CString::new(format!("{}={}", k, v)).unwrap_or_default()
                    })
                    .collect();
                let mut envp: Vec<*const libc::c_char> =
                    env_cstrings.iter().map(|s| s.as_ptr()).collect();
                envp.push(std::ptr::null());

                // Change to the directory containing the script
                if let Some(dir) = std::path::Path::new(script_path).parent() {
                    let dir_c =
                        CString::new(dir.to_string_lossy().as_bytes()).unwrap_or_default();
                    libc::chdir(dir_c.as_ptr());
                }

                libc::execve(interp_c.as_ptr(), argv.as_ptr(), envp.as_ptr());
                // execve only returns on error
                libc::_exit(1);
            }
        }
        child_pid => {
            // ---- Parent process ----
            unsafe {
                // Close the ends the parent doesn't use
                libc::close(stdin_pipe[0]); // child reads from this
                libc::close(stdout_pipe[1]); // child writes to this
            }

            // Make stdin write end non-blocking too
            set_nonblocking(stdin_pipe[1]);

            Ok(CgiJob {
                client_fd: -1, // caller sets this
                pid: child_pid,
                pipe_read: stdout_pipe[0],
                pipe_write: stdin_pipe[1],
                output: Vec::new(),
                body_written: 0,
                body: req.body.clone(),
                write_done: req.body.is_empty(),
            })
        }
    }
}

/// Parse the raw CGI output (headers + body) into an HTTP response tuple.
/// Returns (status, headers_map, body_bytes).
pub fn parse_cgi_output(raw: &[u8]) -> (u16, HashMap<String, String>, Vec<u8>) {
    // Find the blank line separating CGI headers from body
    let sep = find_double_crlf(raw).or_else(|| find_double_lf(raw));

    let (header_section, body) = match sep {
        Some((header_end, body_start)) => {
            (&raw[..header_end], raw[body_start..].to_vec())
        }
        None => {
            // No header section — treat entire output as body
            return (200, HashMap::new(), raw.to_vec());
        }
    };

    let header_str = String::from_utf8_lossy(header_section);
    let mut status = 200u16;
    let mut headers = HashMap::new();

    for line in header_str.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(colon) = line.find(':') {
            let name = line[..colon].trim().to_string();
            let value = line[colon + 1..].trim().to_string();
            // CGI "Status:" pseudo-header sets the HTTP status code
            if name.to_lowercase() == "status" {
                if let Ok(s) = value.split_whitespace().next().unwrap_or("").parse::<u16>() {
                    status = s;
                }
            } else {
                headers.insert(name, value);
            }
        }
    }

    (status, headers, body)
}

fn find_double_crlf(buf: &[u8]) -> Option<(usize, usize)> {
    for i in 0..buf.len().saturating_sub(3) {
        if &buf[i..i + 4] == b"\r\n\r\n" {
            return Some((i, i + 4));
        }
    }
    None
}

fn find_double_lf(buf: &[u8]) -> Option<(usize, usize)> {
    for i in 0..buf.len().saturating_sub(1) {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, i + 2));
        }
    }
    None
}

fn build_env(
    req: &Request,
    script_path: &str,
    server_name: &str,
    server_port: u16,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();

    env.push(("GATEWAY_INTERFACE".into(), "CGI/1.1".into()));
    env.push(("SERVER_PROTOCOL".into(), req.version.clone()));
    env.push(("SERVER_SOFTWARE".into(), "localhost-rs/1.0".into()));
    env.push(("SERVER_NAME".into(), server_name.to_string()));
    env.push(("SERVER_PORT".into(), server_port.to_string()));
    env.push(("REQUEST_METHOD".into(), req.method.clone()));
    env.push(("SCRIPT_NAME".into(), req.path.clone()));
    env.push(("PATH_INFO".into(), script_path.to_string()));
    env.push(("QUERY_STRING".into(), req.query.clone()));

    if let Some(ct) = req.header("content-type") {
        env.push(("CONTENT_TYPE".into(), ct.to_string()));
    }
    env.push(("CONTENT_LENGTH".into(), req.body.len().to_string()));

    // Forward HTTP headers as HTTP_* env vars
    for (name, value) in &req.headers {
        let env_name = format!(
            "HTTP_{}",
            name.to_uppercase().replace('-', "_")
        );
        env.push((env_name, value.clone()));
    }

    // Always include PATH so the interpreter can find its stdlib
    env.push(("PATH".into(), "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into()));

    env
}

pub fn set_nonblocking(fd: RawFd) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL, 0);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

/// Reap finished child processes without blocking.
pub fn reap_children() {
    unsafe {
        loop {
            let ret = libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG);
            if ret <= 0 {
                break;
            }
        }
    }
}
