use std::os::unix::io::RawFd;
use std::time::Instant;

use crate::request::{ParseState, RequestParser};

#[derive(Debug, Clone, PartialEq)]
pub enum ConnState {
    ReadingRequest,
    WaitingCgi,
    WritingResponse,
    Closing,
}

pub struct Connection {
    pub fd: RawFd,
    pub state: ConnState,
    pub parser: RequestParser,
    /// Serialised HTTP response bytes waiting to be written.
    pub write_buf: Vec<u8>,
    /// How many bytes of write_buf have been sent.
    pub write_pos: usize,
    /// Whether to keep the connection alive after the current response.
    pub keep_alive: bool,
    pub last_activity: Instant,
    /// Index into the server's config list — identifies which ServerConfig
    /// owns this connection (for virtual hosting).
    pub config_idx: usize,
    /// Peer address string (for logging).
    pub peer_addr: String,
}

impl Connection {
    pub fn new(fd: RawFd, config_idx: usize, peer_addr: String) -> Self {
        Connection {
            fd,
            state: ConnState::ReadingRequest,
            parser: RequestParser::new(),
            write_buf: Vec::new(),
            write_pos: 0,
            keep_alive: true,
            last_activity: Instant::now(),
            config_idx,
            peer_addr,
        }
    }

    pub fn touch(&mut self) {
        self.last_activity = Instant::now();
    }

    /// Feed newly received bytes into the request parser.
    pub fn feed(&mut self, data: &[u8]) -> ParseState {
        self.touch();
        self.parser.feed(data)
    }

    /// Queue a serialised response for sending.
    pub fn queue_response(&mut self, bytes: Vec<u8>, keep_alive: bool) {
        self.write_buf = bytes;
        self.write_pos = 0;
        self.keep_alive = keep_alive;
        self.state = ConnState::WritingResponse;
    }

    /// Returns true if the write buffer is fully sent.
    pub fn write_done(&self) -> bool {
        self.write_pos >= self.write_buf.len()
    }

    /// Reset to accept the next pipelined request.
    pub fn reset_for_next_request(&mut self) {
        self.write_buf.clear();
        self.write_pos = 0;
        self.parser.reset();
        self.state = ConnState::ReadingRequest;
        self.touch();
    }

    pub fn is_timed_out(&self, timeout_secs: u64) -> bool {
        self.last_activity.elapsed().as_secs() >= timeout_secs
    }
}
