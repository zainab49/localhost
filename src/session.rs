use std::collections::HashMap;
use std::time::{Duration, Instant};

const SESSION_COOKIE: &str = "session_id";
const SESSION_TTL: Duration = Duration::from_secs(3600); // 1 hour

pub struct Session {
    pub data: HashMap<String, String>,
    last_access: Instant,
}

pub struct SessionStore {
    sessions: HashMap<String, Session>,
    counter: u64, // for generating unique IDs without external crates
}

impl SessionStore {
    pub fn new() -> Self {
        SessionStore {
            sessions: HashMap::new(),
            counter: 0,
        }
    }

    /// Return the session ID from the Cookie header, or create a new one.
    pub fn get_or_create(&mut self, cookie_header: Option<&str>) -> String {
        // Try to find existing valid session
        if let Some(cookies) = cookie_header {
            if let Some(sid) = extract_session_cookie(cookies) {
                if self.sessions.contains_key(sid) {
                    let session = self.sessions.get_mut(sid).unwrap();
                    session.last_access = Instant::now();
                    return sid.to_string();
                }
            }
        }

        // Create new session
        let sid = self.new_id();
        self.sessions.insert(
            sid.clone(),
            Session {
                data: HashMap::new(),
                last_access: Instant::now(),
            },
        );
        sid
    }

    pub fn get(&self, sid: &str) -> Option<&Session> {
        self.sessions.get(sid)
    }

    pub fn get_mut(&mut self, sid: &str) -> Option<&mut Session> {
        self.sessions.get_mut(sid)
    }

    pub fn set(&mut self, sid: &str, key: &str, value: &str) {
        if let Some(session) = self.sessions.get_mut(sid) {
            session.data.insert(key.to_string(), value.to_string());
        }
    }

    /// Remove sessions that haven't been accessed within SESSION_TTL.
    pub fn purge_expired(&mut self) {
        let now = Instant::now();
        self.sessions
            .retain(|_, s| now.duration_since(s.last_access) < SESSION_TTL);
    }

    fn new_id(&mut self) -> String {
        use std::time::{SystemTime, UNIX_EPOCH};
        self.counter += 1;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        // Mix timestamp and counter into a hex string
        format!("{:032x}", (ts ^ (self.counter as u128 * 0xdeadbeef_cafebabe)))
    }
}

/// Extract the value of SESSION_COOKIE from a Cookie header value.
fn extract_session_cookie<'a>(cookies: &'a str) -> Option<&'a str> {
    for cookie in cookies.split(';') {
        let cookie = cookie.trim();
        if let Some(rest) = cookie.strip_prefix(SESSION_COOKIE) {
            if let Some(rest) = rest.strip_prefix('=') {
                return Some(rest.trim());
            }
        }
    }
    None
}

/// Build a Set-Cookie header value for the session.
pub fn set_cookie_header(sid: &str) -> String {
    format!(
        "{}={}; Path=/; HttpOnly; SameSite=Lax",
        SESSION_COOKIE, sid
    )
}

/// Parse all cookies from the Cookie header value into a map.
pub fn parse_cookies(header: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for part in header.split(';') {
        let part = part.trim();
        if let Some(eq) = part.find('=') {
            let name = part[..eq].trim().to_string();
            let value = part[eq + 1..].trim().to_string();
            map.insert(name, value);
        }
    }
    map
}
