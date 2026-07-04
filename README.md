# localhost

A single-threaded, non-blocking **HTTP/1.1 server** written in Rust from scratch — no web frameworks, no async runtime. It is built directly on Linux `epoll` and raw syscalls (via `libc`), handling many concurrent connections in one process on one thread.

The server supports virtual hosts, static file serving, file uploads, directory listings, CGI execution, cookie-based sessions, configurable routes, and custom error pages — all driven by an nginx-style configuration file.

---

## Features

- **Event-driven I/O** — a single `epoll` loop multiplexes all listeners, client sockets, and CGI pipes. No threads, no blocking calls.
- **HTTP/1.1** — persistent connections (keep-alive), chunked request handling, and per-connection idle timeouts.
- **Virtual servers** — multiple `server { }` blocks, each with its own host, ports, and `server_name`. Requests are routed to the right virtual host by the `Host` header.
- **Route-based configuration** — per-`location` methods, roots, index files, body-size limits, and more. Longest-prefix matching.
- **Static file serving** — automatic MIME-type detection, `GET`/`HEAD` support.
- **Directory listing** — optional auto-generated index pages per route.
- **File uploads** — `POST` bodies saved to a configurable `upload_store`, with filename sanitisation.
- **HTTP methods** — `GET`, `HEAD`, `POST`, `DELETE`, configurable per route.
- **CGI** — execute scripts (e.g. Python) via forked interpreters with a full CGI environment; non-blocking stdin/stdout streaming and per-job timeouts.
- **Sessions & cookies** — in-memory session store with `HttpOnly` cookies and TTL-based expiry.
- **Redirects** — configurable per-route HTTP redirects.
- **Custom error pages** — map status codes to your own HTML.
- **Robustness** — connection timeouts (30s), CGI timeouts (60s → `504`), and graceful cleanup of dead sockets and child processes.

---

## Requirements

- **Linux** — the server uses `epoll`, `fork`, and other Linux-specific syscalls. It will not compile on other platforms (`compile_error!` guards this). On Windows, use **WSL**.
- **Rust** — stable toolchain (2021 edition). Install via [rustup](https://rustup.rs/).
- **Python 3** — only if you use the CGI example (`/cgi-bin`).

The only Rust dependency is [`libc`](https://crates.io/crates/libc).

---

## Building

```bash
cargo build --release
```

The optimized binary is produced at `target/release/localhost`.

---

## Running

```bash
# Uses ./config.conf by default
cargo run --release

# Or run the binary with an explicit config file
./target/release/localhost config.conf
```

With the bundled [`config.conf`](config.conf), the server listens on:

- `http://localhost:8080` — primary virtual server (static files, uploads, CGI, redirects)
- `http://localhost:8081` — secondary virtual server (`server_name secondary.localhost`)

Open <http://localhost:8080> in a browser to see the default page.

### Docker

A multi-stage [`Dockerfile`](Dockerfile) builds the release binary and packages it with the runtime assets and Python 3 (for CGI):

```bash
docker build -t localhost .
docker run --rm -p 8080:8080 -p 8081:8081 localhost
```

---

## Configuration

The server is configured with an nginx-inspired file. Each `server { }` block defines one virtual server; each `location { }` inside it defines a route.

### Server directives

| Directive | Description | Example |
| --- | --- | --- |
| `host` | Bind address | `host 0.0.0.0` |
| `listen` | Port to listen on (repeatable) | `listen 8080` |
| `server_name` | Host name(s) for virtual-host routing | `server_name localhost` |
| `client_max_body_size` | Default max request body (`k`/`m`/`g` suffixes) | `client_max_body_size 10M` |
| `error_page` | Map a status code to a custom page | `error_page 404 /errors/404.html` |
| `location` | Begin a route block | `location /upload { … }` |

### Location directives

| Directive | Description | Example |
| --- | --- | --- |
| `methods` | Allowed HTTP methods | `methods GET POST DELETE` |
| `root` | Filesystem root for this route | `root ./www` |
| `index` | Index file for directories | `index index.html` |
| `directory_listing` | Auto-generated listing (`on`/`off`) | `directory_listing on` |
| `redirect` | HTTP redirect (code + target) | `redirect 301 /` |
| `cgi` | Extension → interpreter mapping | `cgi .py /usr/bin/python3` |
| `upload_store` | Directory to save uploaded files | `upload_store ./www/upload` |
| `client_max_body_size` | Per-route body limit override | `client_max_body_size 50M` |

### Example

```nginx
server {
    host        0.0.0.0
    listen      8080
    server_name localhost

    client_max_body_size 10M
    error_page 404 /errors/404.html

    location / {
        methods     GET POST DELETE
        root        ./www
        index       index.html
        directory_listing off
    }

    location /upload {
        methods      GET POST DELETE
        root         ./www/upload
        upload_store ./www/upload
        client_max_body_size 50M
        directory_listing on
    }

    location /cgi-bin {
        methods GET POST
        root    ./cgi-bin
        cgi     .py /usr/bin/python3
    }

    location /old {
        redirect 301 /
    }
}
```

See [`config.conf`](config.conf) for the full annotated example.

---

## Usage examples

```bash
# Fetch the home page
curl http://localhost:8080/

# Browse a directory listing
curl http://localhost:8080/files/

# Upload a file
curl -X POST --data-binary @photo.jpg \
     -H 'Content-Disposition: attachment; filename="photo.jpg"' \
     http://localhost:8080/upload

# Delete it
curl -X DELETE http://localhost:8080/upload/photo.jpg

# Run the CGI script
curl http://localhost:8080/cgi-bin/hello.py

# Follow a redirect
curl -iL http://localhost:8080/old

# Virtual-host routing by Host header
curl -H 'Host: secondary.localhost' http://localhost:8081/
```

---

## Project structure

```
.
├── src/
│   ├── main.rs         # Entry point: parse config, launch server
│   ├── server.rs       # epoll event loop, accept/read/write, CGI I/O plumbing
│   ├── config.rs       # Configuration file tokenizer & parser
│   ├── connection.rs   # Per-connection state and buffers
│   ├── request.rs      # HTTP request parsing
│   ├── response.rs     # Response building, MIME types, error pages
│   ├── handler.rs      # Routing, static files, uploads, DELETE, redirects
│   ├── cgi.rs          # CGI process spawning & output parsing
│   └── session.rs      # Cookie-based session store
├── www/                # Default document root (static site, error pages)
├── cgi-bin/            # Example CGI scripts
├── config.conf         # Example configuration
├── Dockerfile          # Multi-stage container build
└── test_comprehensive.sh  # End-to-end test suite
```

---

## How it works

The core is a single `epoll` loop in [`server.rs`](src/server.rs):

1. **Listeners** are bound for each unique `host:port` and registered with `epoll` (edge-friendly, non-blocking sockets via `accept4`).
2. On each iteration the loop reaps finished CGI children, purges expired sessions, closes idle connections, and then blocks in `epoll_wait`.
3. Ready file descriptors are dispatched: listener FDs accept new clients; client FDs are read/parsed and written; CGI pipe FDs stream request bodies to and responses from child processes.
4. Requests are parsed incrementally, matched to a virtual host by `Host` header, routed to a `location`, and handled — served as a static file, saved as an upload, deleted, redirected, or handed to a CGI process.
5. Responses are queued and written non-blockingly; keep-alive connections are reset for the next request, others are closed.

Everything runs cooperatively on **one thread** — slow clients or long-running CGI jobs never block other connections.

---

## Testing

An end-to-end test script exercises the server's behaviour over real HTTP:

```bash
# Start the server in one terminal
cargo run --release

# Run the tests in another
./test_comprehensive.sh
```

---

## License

This project was built for educational purposes. Add a license of your choice before distributing.
