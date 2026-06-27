use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub enum ParseState {
    Incomplete,
    Complete,
    Error(u16), // HTTP error code
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub version: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub raw_path: String, // path before URL decoding
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_lowercase()).map(|s| s.as_str())
    }

    pub fn content_length(&self) -> Option<usize> {
        self.header("content-length")
            .and_then(|v| v.trim().parse().ok())
    }

    pub fn is_chunked(&self) -> bool {
        self.header("transfer-encoding")
            .map(|v| v.to_lowercase().contains("chunked"))
            .unwrap_or(false)
    }

    pub fn keep_alive(&self) -> bool {
        if self.version == "HTTP/1.0" {
            self.header("connection")
                .map(|v| v.to_lowercase() == "keep-alive")
                .unwrap_or(false)
        } else {
            // HTTP/1.1: keep-alive by default unless Connection: close
            self.header("connection")
                .map(|v| v.to_lowercase() != "close")
                .unwrap_or(true)
        }
    }

    pub fn host(&self) -> &str {
        self.header("host").unwrap_or("")
    }
}

pub struct RequestParser {
    buf: Vec<u8>,
    headers_done: bool,
    request: Option<Request>,
    body_remaining: BodyState,
}

#[derive(Debug)]
enum BodyState {
    None,
    Fixed(usize),   // total bytes expected
    Chunked,
    Done,
}

impl RequestParser {
    pub fn new() -> Self {
        RequestParser {
            buf: Vec::with_capacity(4096),
            headers_done: false,
            request: None,
            body_remaining: BodyState::None,
        }
    }

    pub fn feed(&mut self, data: &[u8]) -> ParseState {
        self.buf.extend_from_slice(data);
        self.try_parse()
    }

    fn try_parse(&mut self) -> ParseState {
        if !self.headers_done {
            // Look for end of headers
            if let Some(header_end) = find_header_end(&self.buf) {
                let header_bytes = self.buf[..header_end].to_vec();
                let body_start = header_end + 4; // skip \r\n\r\n

                match parse_headers(&header_bytes) {
                    Ok(mut req) => {
                        self.headers_done = true;
                        // Move any bytes after headers into body
                        let body_bytes = self.buf[body_start..].to_vec();
                        self.buf = body_bytes;

                        // Determine body reading mode
                        if req.is_chunked() {
                            self.body_remaining = BodyState::Chunked;
                        } else if let Some(len) = req.content_length() {
                            if len == 0 {
                                self.body_remaining = BodyState::Done;
                            } else {
                                self.body_remaining = BodyState::Fixed(len);
                            }
                        } else {
                            // No body expected (GET, HEAD, DELETE without Content-Length)
                            self.body_remaining = BodyState::Done;
                        }

                        self.request = Some(req);
                    }
                    Err(code) => return ParseState::Error(code),
                }
            } else {
                // Guard against excessively large headers
                if self.buf.len() > 16 * 1024 {
                    return ParseState::Error(431); // Request Header Fields Too Large
                }
                return ParseState::Incomplete;
            }
        }

        // Headers parsed — now handle body
        match &self.body_remaining {
            BodyState::Done => {
                return ParseState::Complete;
            }
            BodyState::Fixed(total) => {
                let total = *total;
                if self.buf.len() >= total {
                    let body = self.buf[..total].to_vec();
                    if let Some(req) = self.request.as_mut() {
                        req.body = body;
                    }
                    self.body_remaining = BodyState::Done;
                    return ParseState::Complete;
                }
                return ParseState::Incomplete;
            }
            BodyState::Chunked => {
                match parse_chunked_body(&self.buf) {
                    Ok(Some(body)) => {
                        if let Some(req) = self.request.as_mut() {
                            req.body = body;
                        }
                        self.body_remaining = BodyState::Done;
                        return ParseState::Complete;
                    }
                    Ok(None) => return ParseState::Incomplete,
                    Err(_) => return ParseState::Error(400),
                }
            }
            BodyState::None => unreachable!(),
        }
    }

    pub fn take_request(&mut self) -> Option<Request> {
        self.request.take()
    }

    pub fn reset(&mut self) {
        self.buf.clear();
        self.headers_done = false;
        self.request = None;
        self.body_remaining = BodyState::None;
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    // Find \r\n\r\n
    for i in 0..buf.len().saturating_sub(3) {
        if buf[i] == b'\r' && buf[i + 1] == b'\n' && buf[i + 2] == b'\r' && buf[i + 3] == b'\n' {
            return Some(i);
        }
    }
    None
}

fn parse_headers(data: &[u8]) -> Result<Request, u16> {
    let text = std::str::from_utf8(data).map_err(|_| 400u16)?;
    let mut lines = text.split("\r\n");

    // Request line
    let request_line = lines.next().ok_or(400u16)?;
    let mut parts = request_line.splitn(3, ' ');
    let method = parts.next().ok_or(400u16)?.to_string();
    let raw_path = parts.next().ok_or(400u16)?.to_string();
    let version = parts.next().ok_or(400u16)?.to_string();

    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(505); // HTTP Version Not Supported
    }

    // Split path and query
    let (path_part, query) = match raw_path.find('?') {
        Some(pos) => (raw_path[..pos].to_string(), raw_path[pos + 1..].to_string()),
        None => (raw_path.clone(), String::new()),
    };

    let path = url_decode(&path_part);

    // Headers
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some(colon) = line.find(':') {
            let name = line[..colon].trim().to_lowercase();
            let value = line[colon + 1..].trim().to_string();
            // If duplicate header, last value wins (simple strategy)
            headers.insert(name, value);
        }
    }

    // HTTP/1.1 requires Host header
    if version == "HTTP/1.1" && !headers.contains_key("host") {
        return Err(400);
    }

    Ok(Request {
        method,
        path,
        query,
        version,
        headers,
        body: Vec::new(),
        raw_path,
    })
}

fn parse_chunked_body(buf: &[u8]) -> Result<Option<Vec<u8>>, ()> {
    let mut body = Vec::new();
    let mut pos = 0;

    loop {
        // Read chunk size line (hex digits followed by \r\n)
        let line_end = find_crlf(&buf[pos..]).ok_or(())?;
        let size_str =
            std::str::from_utf8(&buf[pos..pos + line_end]).map_err(|_| ())?;
        // Strip any chunk extensions (after semicolon)
        let size_str = size_str.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(size_str, 16).map_err(|_| ())?;
        pos += line_end + 2; // skip size line + \r\n

        if chunk_size == 0 {
            // Last chunk — need trailing \r\n
            if buf.len() < pos + 2 {
                return Ok(None); // incomplete
            }
            return Ok(Some(body));
        }

        // Ensure we have chunk_size bytes + trailing \r\n
        if buf.len() < pos + chunk_size + 2 {
            return Ok(None); // incomplete
        }

        body.extend_from_slice(&buf[pos..pos + chunk_size]);
        pos += chunk_size + 2; // skip data + \r\n
    }
}

fn find_crlf(buf: &[u8]) -> Option<usize> {
    for i in 0..buf.len().saturating_sub(1) {
        if buf[i] == b'\r' && buf[i + 1] == b'\n' {
            return Some(i);
        }
    }
    None
}

pub fn url_decode(s: &str) -> String {
    let mut result = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    result.push(byte);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            result.push(b' ');
            i += 1;
            continue;
        }
        result.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&result).into_owned()
}

pub fn parse_query(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        let mut kv = pair.splitn(2, '=');
        if let Some(key) = kv.next() {
            let key = url_decode(key);
            let val = url_decode(kv.next().unwrap_or(""));
            map.insert(key, val);
        }
    }
    map
}
