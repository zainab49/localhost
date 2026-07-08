use std::collections::HashMap;
use std::fs;

#[derive(Debug, Clone)]
pub struct Route {
    pub path: String,
    pub methods: Vec<String>,
    pub root: Option<String>,
    pub index: Option<String>,
    pub directory_listing: bool,
    pub redirect: Option<(u16, String)>,
    pub cgi_handlers: HashMap<String, String>, // ".ext" -> "/path/to/interpreter"
    pub max_body_size: Option<usize>,
    pub upload_store: Option<String>,
}

impl Default for Route {
    fn default() -> Self {
        Route {
            path: "/".to_string(),
            methods: vec!["GET".to_string()],
            root: None,
            index: None,
            directory_listing: false,
            redirect: None,
            cgi_handlers: HashMap::new(),
            max_body_size: None,
            upload_store: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub ports: Vec<u16>,
    pub server_names: Vec<String>,
    pub error_pages: HashMap<u16, String>,
    pub max_body_size: usize,
    /// Idle connection timeout in seconds.
    pub timeout: u64,
    pub routes: Vec<Route>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            host: "0.0.0.0".to_string(),
            ports: vec![8080],
            server_names: Vec::new(),
            error_pages: HashMap::new(),
            max_body_size: 10 * 1024 * 1024, // 10 MB
            timeout: 30,
            routes: Vec::new(),
        }
    }
}

pub fn parse(path: &str) -> Result<Vec<ServerConfig>, String> {
    let content = fs::read_to_string(path)
        .map_err(|e| format!("Cannot read '{}': {}", path, e))?;
    parse_content(&content)
}

fn tokenize(content: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for line in content.lines() {
        // Strip inline comments
        let line = match line.find('#') {
            Some(pos) => &line[..pos],
            None => line,
        };
        let mut chars = line.chars().peekable();
        loop {
            while chars.peek().map_or(false, |c| c.is_whitespace()) {
                chars.next();
            }
            match chars.peek() {
                None => break,
                Some(&'{') => {
                    tokens.push("{".to_string());
                    chars.next();
                }
                Some(&'}') => {
                    tokens.push("}".to_string());
                    chars.next();
                }
                Some(_) => {
                    let mut tok = String::new();
                    while let Some(&c) = chars.peek() {
                        if c.is_whitespace() || c == '{' || c == '}' {
                            break;
                        }
                        tok.push(c);
                        chars.next();
                    }
                    if !tok.is_empty() {
                        tokens.push(tok);
                    }
                }
            }
        }
    }
    tokens
}

fn parse_content(content: &str) -> Result<Vec<ServerConfig>, String> {
    let tokens = tokenize(content);
    let mut pos = 0;
    let mut servers = Vec::new();

    while pos < tokens.len() {
        if tokens[pos] == "server" {
            pos += 1;
            let (srv, new_pos) = parse_server_block(&tokens, pos)?;
            servers.push(srv);
            pos = new_pos;
        } else {
            return Err(format!("Unexpected token '{}' at top level", tokens[pos]));
        }
    }

    Ok(servers)
}

fn expect_token<'a>(tokens: &'a [String], pos: usize, expected: &str) -> Result<usize, String> {
    if pos >= tokens.len() {
        return Err(format!("Expected '{}' but reached end of file", expected));
    }
    if tokens[pos] != expected {
        return Err(format!("Expected '{}', got '{}'", expected, tokens[pos]));
    }
    Ok(pos + 1)
}

fn parse_server_block(tokens: &[String], mut pos: usize) -> Result<(ServerConfig, usize), String> {
    pos = expect_token(tokens, pos, "{")?;
    let mut cfg = ServerConfig::default();

    while pos < tokens.len() && tokens[pos] != "}" {
        match tokens[pos].as_str() {
            "listen" => {
                pos += 1;
                if pos >= tokens.len() {
                    return Err("Missing port after 'listen'".to_string());
                }
                let port: u16 = tokens[pos]
                    .parse()
                    .map_err(|_| format!("Invalid port: '{}'", tokens[pos]))?;
                if !cfg.ports.contains(&port) {
                    cfg.ports.push(port);
                }
                pos += 1;
            }
            "host" => {
                pos += 1;
                if pos >= tokens.len() {
                    return Err("Missing value after 'host'".to_string());
                }
                cfg.host = tokens[pos].clone();
                pos += 1;
            }
            "server_name" => {
                pos += 1;
                // Consume all server names until next directive or block end
                while pos < tokens.len() && tokens[pos] != "}" && tokens[pos] != "{" {
                    if is_directive(&tokens[pos]) {
                        break;
                    }
                    cfg.server_names.push(tokens[pos].clone());
                    pos += 1;
                }
            }
            "error_page" => {
                pos += 1;
                if pos + 1 >= tokens.len() {
                    return Err("'error_page' requires code and path".to_string());
                }
                let code: u16 = tokens[pos]
                    .parse()
                    .map_err(|_| format!("Invalid error code: '{}'", tokens[pos]))?;
                pos += 1;
                let path = tokens[pos].clone();
                pos += 1;
                cfg.error_pages.insert(code, path);
            }
            "client_max_body_size" => {
                pos += 1;
                if pos >= tokens.len() {
                    return Err("Missing value after 'client_max_body_size'".to_string());
                }
                cfg.max_body_size = parse_size(&tokens[pos])?;
                pos += 1;
            }
            "timeout" => {
                pos += 1;
                if pos >= tokens.len() {
                    return Err("Missing value after 'timeout'".to_string());
                }
                cfg.timeout = tokens[pos]
                    .parse()
                    .map_err(|_| format!("Invalid timeout: '{}'", tokens[pos]))?;
                pos += 1;
            }
            "location" => {
                pos += 1;
                if pos >= tokens.len() {
                    return Err("Missing path after 'location'".to_string());
                }
                let location_path = tokens[pos].clone();
                pos += 1;
                let (route, new_pos) = parse_location_block(tokens, pos, location_path, &cfg)?;
                cfg.routes.push(route);
                pos = new_pos;
            }
            other => {
                return Err(format!("Unknown server directive: '{}'", other));
            }
        }
    }

    pos = expect_token(tokens, pos, "}")?;

    // If no routes, add a default catch-all
    if cfg.routes.is_empty() {
        cfg.routes.push(Route {
            path: "/".to_string(),
            methods: vec!["GET".to_string(), "POST".to_string(), "DELETE".to_string()],
            root: Some("./www".to_string()),
            index: Some("index.html".to_string()),
            ..Default::default()
        });
    }

    // Sort routes by path length descending (longest first for best-match)
    cfg.routes.sort_by(|a, b| b.path.len().cmp(&a.path.len()));

    Ok((cfg, pos))
}

fn parse_location_block(
    tokens: &[String],
    mut pos: usize,
    location_path: String,
    parent: &ServerConfig,
) -> Result<(Route, usize), String> {
    pos = expect_token(tokens, pos, "{")?;
    let mut route = Route {
        path: location_path,
        max_body_size: Some(parent.max_body_size),
        ..Default::default()
    };

    while pos < tokens.len() && tokens[pos] != "}" {
        match tokens[pos].as_str() {
            "methods" => {
                pos += 1;
                route.methods.clear();
                while pos < tokens.len() && tokens[pos] != "}" && tokens[pos] != "{" {
                    if is_directive(&tokens[pos]) {
                        break;
                    }
                    route.methods.push(tokens[pos].to_uppercase());
                    pos += 1;
                }
            }
            "root" => {
                pos += 1;
                if pos >= tokens.len() {
                    return Err("Missing value after 'root'".to_string());
                }
                route.root = Some(tokens[pos].clone());
                pos += 1;
            }
            "index" => {
                pos += 1;
                if pos >= tokens.len() {
                    return Err("Missing value after 'index'".to_string());
                }
                route.index = Some(tokens[pos].clone());
                pos += 1;
            }
            "directory_listing" => {
                pos += 1;
                if pos >= tokens.len() {
                    return Err("Missing value after 'directory_listing'".to_string());
                }
                route.directory_listing = match tokens[pos].as_str() {
                    "on" | "true" | "yes" => true,
                    _ => false,
                };
                pos += 1;
            }
            "redirect" => {
                pos += 1;
                if pos + 1 >= tokens.len() {
                    return Err("'redirect' requires code and URL".to_string());
                }
                let code: u16 = tokens[pos]
                    .parse()
                    .map_err(|_| format!("Invalid redirect code: '{}'", tokens[pos]))?;
                pos += 1;
                let url = tokens[pos].clone();
                pos += 1;
                route.redirect = Some((code, url));
            }
            "cgi" => {
                pos += 1;
                if pos + 1 >= tokens.len() {
                    return Err("'cgi' requires extension and interpreter path".to_string());
                }
                let ext = tokens[pos].clone(); // e.g. ".py"
                pos += 1;
                let interpreter = tokens[pos].clone();
                pos += 1;
                route.cgi_handlers.insert(ext, interpreter);
            }
            "client_max_body_size" => {
                pos += 1;
                if pos >= tokens.len() {
                    return Err("Missing value after 'client_max_body_size'".to_string());
                }
                route.max_body_size = Some(parse_size(&tokens[pos])?);
                pos += 1;
            }
            "upload_store" => {
                pos += 1;
                if pos >= tokens.len() {
                    return Err("Missing value after 'upload_store'".to_string());
                }
                route.upload_store = Some(tokens[pos].clone());
                pos += 1;
            }
            other => {
                return Err(format!("Unknown location directive: '{}'", other));
            }
        }
    }

    pos = expect_token(tokens, pos, "}")?;
    Ok((route, pos))
}

fn parse_size(s: &str) -> Result<usize, String> {
    if s.ends_with('k') || s.ends_with('K') {
        let n: usize = s[..s.len() - 1]
            .parse()
            .map_err(|_| format!("Invalid size: '{}'", s))?;
        Ok(n * 1024)
    } else if s.ends_with('m') || s.ends_with('M') {
        let n: usize = s[..s.len() - 1]
            .parse()
            .map_err(|_| format!("Invalid size: '{}'", s))?;
        Ok(n * 1024 * 1024)
    } else if s.ends_with('g') || s.ends_with('G') {
        let n: usize = s[..s.len() - 1]
            .parse()
            .map_err(|_| format!("Invalid size: '{}'", s))?;
        Ok(n * 1024 * 1024 * 1024)
    } else {
        s.parse().map_err(|_| format!("Invalid size: '{}'", s))
    }
}

// Heuristic: known top-level directives that signal the end of a multi-value list
fn is_directive(tok: &str) -> bool {
    matches!(
        tok,
        "listen"
            | "host"
            | "server_name"
            | "error_page"
            | "client_max_body_size"
            | "location"
            | "methods"
            | "root"
            | "index"
            | "directory_listing"
            | "redirect"
            | "cgi"
            | "upload_store"
    )
}
