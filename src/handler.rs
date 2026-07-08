use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use crate::cgi::{self, CgiJob};
use crate::config::{Route, ServerConfig};
use crate::request::Request;
use crate::response::{self, Response};
use crate::session::{self, SessionStore};

pub enum HandlerResult {
    Response(Response, bool /* keep_alive */),
    Cgi(CgiJob, bool /* keep_alive */),
}

pub fn handle(
    req: &Request,
    config: &ServerConfig,
    sessions: &mut SessionStore,
) -> HandlerResult {
    let keep_alive = req.keep_alive();

    // Validate path (no directory traversal)
    if req.path.contains("..") {
        return HandlerResult::Response(
            error_response(400, config, sessions),
            keep_alive,
        );
    }

    // Find matching route (routes are sorted longest-first in config parser)
    let route = match find_route(&config.routes, &req.path) {
        Some(r) => r,
        None => {
            return HandlerResult::Response(
                error_response(404, config, sessions),
                keep_alive,
            );
        }
    };

    // Handle redirect
    if let Some((code, ref location)) = route.redirect {
        return HandlerResult::Response(
            Response::redirect(code, location),
            keep_alive,
        );
    }

    // Method check
    let method_upper = req.method.to_uppercase();
    if !route.methods.iter().any(|m| m == &method_upper) {
        let allow = route.methods.join(", ");
        let mut resp = error_response(405, config, sessions);
        resp.headers.insert("Allow".to_string(), allow);
        return HandlerResult::Response(resp, false);
    }

    // Body size check
    let max_body = route
        .max_body_size
        .unwrap_or(config.max_body_size);
    if req.body.len() > max_body {
        return HandlerResult::Response(
            error_response(413, config, sessions),
            false,
        );
    }

    let root = match &route.root {
        Some(r) => r.clone(),
        None => {
            return HandlerResult::Response(
                error_response(404, config, sessions),
                keep_alive,
            );
        }
    };

    // Strip the route prefix from the request path to get the relative part
    let rel = strip_prefix(&req.path, &route.path);
    let file_path = build_path(&root, rel);

    // Check if there is a CGI handler for this file extension
    if let Some((interpreter, script)) =
        find_cgi_handler(&file_path, &route.cgi_handlers)
    {
        let server_name = config
            .server_names
            .first()
            .map(|s| s.as_str())
            .unwrap_or(&config.host);
        let port = config.ports.first().copied().unwrap_or(8080);

        match cgi::spawn(&interpreter, &script, req, server_name, port) {
            Ok(job) => {
                return HandlerResult::Cgi(job, keep_alive);
            }
            Err(code) => {
                return HandlerResult::Response(
                    error_response(code, config, sessions),
                    keep_alive,
                );
            }
        }
    }

    // Session handling for regular requests
    let sid = sessions.get_or_create(req.header("cookie"));
    let set_cookie = session::set_cookie_header(&sid);

    match method_upper.as_str() {
        "GET" | "HEAD" => serve_static(
            &file_path,
            route,
            &method_upper,
            config,
            sessions,
            Some(set_cookie),
            keep_alive,
        ),
        "POST" => handle_post(req, &file_path, route, config, sessions, set_cookie, keep_alive),
        "DELETE" => handle_delete(&file_path, config, sessions, set_cookie, keep_alive),
        _ => HandlerResult::Response(error_response(405, config, sessions), false),
    }
}

// ─────────────────────────────── Static files ────────────────────────────────

fn serve_static(
    path: &Path,
    route: &Route,
    method: &str,
    config: &ServerConfig,
    sessions: &mut SessionStore,
    set_cookie: Option<String>,
    keep_alive: bool,
) -> HandlerResult {
    if path.is_dir() {
        // Try index file first
        if let Some(ref idx) = route.index {
            let index_path = path.join(idx);
            if index_path.is_file() {
                return serve_file(&index_path, method, set_cookie, keep_alive, config, sessions);
            }
        }
        // Directory listing
        if route.directory_listing {
            let html = build_directory_listing(path);
            let mut resp = Response::new(200).with_body(html, "text/html; charset=utf-8");
            if let Some(cookie) = set_cookie {
                resp.headers.insert("Set-Cookie".to_string(), cookie);
            }
            return HandlerResult::Response(resp, keep_alive);
        }
        return HandlerResult::Response(error_response(403, config, sessions), keep_alive);
    }

    if path.is_file() {
        return serve_file(path, method, set_cookie, keep_alive, config, sessions);
    }

    HandlerResult::Response(error_response(404, config, sessions), keep_alive)
}

fn serve_file(
    path: &Path,
    method: &str,
    set_cookie: Option<String>,
    keep_alive: bool,
    config: &ServerConfig,
    sessions: &mut SessionStore,
) -> HandlerResult {
    match fs::read(path) {
        Ok(data) => {
            let mime = response::mime_type(&path.to_string_lossy());
            let body = if method == "HEAD" { Vec::new() } else { data.clone() };
            let content_len = data.len();
            let mut resp = Response::new(200);
            resp.headers.insert("Content-Type".to_string(), mime.to_string());
            resp.headers.insert("Content-Length".to_string(), content_len.to_string());
            resp.body = body;

            if let Some(cookie) = set_cookie {
                resp.headers.insert("Set-Cookie".to_string(), cookie);
            }
            HandlerResult::Response(resp, keep_alive)
        }
        Err(e) => {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                HandlerResult::Response(error_response(403, config, sessions), keep_alive)
            } else {
                HandlerResult::Response(error_response(404, config, sessions), keep_alive)
            }
        }
    }
}

// ─────────────────────────────── POST / DELETE ───────────────────────────────

fn handle_post(
    req: &Request,
    path: &Path,
    route: &Route,
    config: &ServerConfig,
    sessions: &mut SessionStore,
    set_cookie: String,
    keep_alive: bool,
) -> HandlerResult {
    // If upload_store is configured, save the body as a file there
    if let Some(ref store) = route.upload_store {
        return handle_upload(req, store, set_cookie, config, sessions, keep_alive);
    }

    // If path points to a directory (and there's no upload_store), 403
    if path.is_dir() {
        return HandlerResult::Response(error_response(403, config, sessions), keep_alive);
    }

    // Generic POST: write body to file (creates or overwrites)
    if let Some(parent) = path.parent() {
        if let Err(_) = fs::create_dir_all(parent) {
            return HandlerResult::Response(error_response(500, config, sessions), keep_alive);
        }
    }
    match fs::write(path, &req.body) {
        Ok(_) => {
            let mut resp = Response::new(200);
            resp.headers.insert("Content-Length".to_string(), "0".to_string());
            resp.headers.insert("Set-Cookie".to_string(), set_cookie);
            HandlerResult::Response(resp, keep_alive)
        }
        Err(_) => HandlerResult::Response(error_response(500, config, sessions), keep_alive),
    }
}

fn handle_upload(
    req: &Request,
    store: &str,
    set_cookie: String,
    config: &ServerConfig,
    sessions: &mut SessionStore,
    keep_alive: bool,
) -> HandlerResult {
    if let Err(_) = fs::create_dir_all(store) {
        return HandlerResult::Response(error_response(500, config, sessions), keep_alive);
    }

    // Determine filename: prefer Content-Disposition, fall back to timestamp
    let filename = extract_filename(req).unwrap_or_else(|| {
        use std::time::{SystemTime, UNIX_EPOCH};
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        format!("upload_{}", ts)
    });

    // Sanitise filename
    let safe_name: String = filename
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '.' || *c == '_' || *c == '-')
        .collect();
    if safe_name.is_empty() {
        return HandlerResult::Response(error_response(400, config, sessions), keep_alive);
    }

    let dest = Path::new(store).join(&safe_name);
    match fs::write(&dest, &req.body) {
        Ok(_) => {
            let body = format!("Uploaded: {}", safe_name).into_bytes();
            let mut resp = Response::new(200).with_body(body, "text/plain");
            resp.headers.insert("Set-Cookie".to_string(), set_cookie);
            HandlerResult::Response(resp, keep_alive)
        }
        Err(_) => HandlerResult::Response(error_response(500, config, sessions), keep_alive),
    }
}

fn handle_delete(
    path: &Path,
    config: &ServerConfig,
    sessions: &mut SessionStore,
    set_cookie: String,
    keep_alive: bool,
) -> HandlerResult {
    if !path.exists() {
        return HandlerResult::Response(error_response(404, config, sessions), keep_alive);
    }
    let remove_result = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match remove_result {
        Ok(_) => {
            let mut resp = Response::new(200).with_body(b"Deleted".to_vec(), "text/plain");
            resp.headers.insert("Set-Cookie".to_string(), set_cookie);
            HandlerResult::Response(resp, keep_alive)
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            HandlerResult::Response(error_response(403, config, sessions), keep_alive)
        }
        Err(_) => HandlerResult::Response(error_response(500, config, sessions), keep_alive),
    }
}

// ─────────────────────────────── Helpers ────────────────────────────────────

pub fn find_route<'a>(routes: &'a [Route], path: &str) -> Option<&'a Route> {
    for route in routes {
        // routes are sorted longest-first, so first match is best match
        let rpath = route.path.as_str();
        if path == rpath {
            return Some(route);
        }
        // prefix match: route "/api" matches "/api/foo" but not "/apifoo"
        let prefix = if rpath.ends_with('/') { rpath.to_string() } else { format!("{}/", rpath) };
        if path.starts_with(prefix.as_str()) || rpath == "/" {
            return Some(route);
        }
    }
    None
}

fn strip_prefix<'a>(path: &'a str, prefix: &str) -> &'a str {
    if prefix == "/" {
        return path;
    }
    path.strip_prefix(prefix).unwrap_or(path)
}

fn build_path(root: &str, rel: &str) -> PathBuf {
    let rel = rel.trim_start_matches('/');
    let base = PathBuf::from(root);
    if rel.is_empty() {
        base
    } else {
        base.join(rel)
    }
}

fn find_cgi_handler(
    path: &Path,
    handlers: &HashMap<String, String>,
) -> Option<(String, String)> {
    let ext = path.extension()?.to_string_lossy();
    let key = format!(".{}", ext);
    let interp = handlers.get(&key)?;
    // Only treat the request as CGI if the script actually exists as a regular
    // file. Otherwise fall through so the request gets a proper 404 instead of
    // exec'ing the interpreter on a missing path (which yields empty output → 200).
    if !path.is_file() {
        return None;
    }
    Some((interp.clone(), path.to_string_lossy().into_owned()))
}

fn extract_filename(req: &Request) -> Option<String> {
    // Try Content-Disposition: attachment; filename="foo.txt"
    if let Some(cd) = req.header("content-disposition") {
        for part in cd.split(';') {
            let part = part.trim();
            if let Some(rest) = part.strip_prefix("filename=") {
                let name = rest.trim_matches('"').to_string();
                if !name.is_empty() {
                    return Some(name);
                }
            }
        }
    }
    // Try last segment of path
    let last = req.path.split('/').filter(|s| !s.is_empty()).last();
    last.map(|s| s.to_string())
}

fn build_directory_listing(dir: &Path) -> Vec<u8> {
    let dir_str = dir.to_string_lossy();
    let mut html = format!(
        "<!DOCTYPE html>\n\
         <html lang=\"en\">\n\
         <head>\n\
         <meta charset=\"UTF-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n\
         <title>Index of {0}</title>\n\
         <link rel=\"stylesheet\" href=\"/style.css\">\n\
         </head>\n\
         <body>\n\
         <div class=\"wrap\">\n\
         <div class=\"hero\"><span class=\"badge\">📁</span>\
         <span class=\"status-pill\"><span class=\"dot\"></span> Directory</span></div>\n\
         <h1>Index of {0}</h1>\n\
         <ul class=\"dir-list\">\n",
        dir_str
    );

    // Parent link
    html.push_str("<li><a href=\"../\"><span class=\"ico\">↰</span>../</a></li>\n");

    if let Ok(entries) = fs::read_dir(dir) {
        let mut names: Vec<_> = entries
            .filter_map(|e| e.ok())
            .map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let is_dir = e.path().is_dir();
                (name, is_dir)
            })
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));

        for (name, is_dir) in names {
            if is_dir {
                html.push_str(&format!(
                    "<li><a href=\"{0}/\"><span class=\"ico\">📁</span>{0}/</a></li>\n",
                    name
                ));
            } else {
                html.push_str(&format!(
                    "<li><a href=\"{0}\"><span class=\"ico\">📄</span>{0}</a></li>\n",
                    name
                ));
            }
        }
    }

    html.push_str(
        "</ul>\n\
         <div class=\"footer\"><span>localhost-rs</span><span>directory listing</span></div>\n\
         </div>\n</body>\n</html>\n",
    );
    html.into_bytes()
}

// ────────────────────────── Error response helper ────────────────────────────

pub fn error_response(code: u16, config: &ServerConfig, _sessions: &mut SessionStore) -> Response {
    // Try custom error page first
    if let Some(page_path) = config.error_pages.get(&code) {
        if let Ok(data) = fs::read(page_path) {
            return Response::new(code).with_body(data, "text/html; charset=utf-8");
        }
        // Also try relative to cwd
        if let Ok(data) = fs::read(page_path.trim_start_matches('/')) {
            return Response::new(code).with_body(data, "text/html; charset=utf-8");
        }
    }
    // Fall back to built-in error page
    let body = response::build_error_page(code);
    Response::new(code).with_body(body, "text/html; charset=utf-8")
}
