//! HTTP/1.1 server — single-process, single-thread, epoll-driven.
//! Requires Linux (uses epoll, fork, etc.).

#[cfg(not(target_os = "linux"))]
compile_error!("This server only supports Linux (epoll). Use WSL on Windows.");

mod cgi;
mod config;
mod connection;
mod handler;
mod request;
mod response;
mod server;
mod session;

use std::env;
use std::process;

fn main() {
    let args: Vec<String> = env::args().collect();
    let config_path = args.get(1).map(String::as_str).unwrap_or("config.conf");

    let configs = match config::parse(config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Configuration error: {}", e);
            process::exit(1);
        }
    };

    if configs.is_empty() {
        eprintln!("No server blocks found in '{}'", config_path);
        process::exit(1);
    }

    if let Err(e) = server::run(configs) {
        eprintln!("Fatal server error: {}", e);
        process::exit(1);
    }
}
