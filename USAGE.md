# Usage

A practical, task-oriented guide to running **localhost** and interacting with it
over HTTP. For a feature overview and configuration reference, see the
[README](README.md).

> **Platform note:** the server relies on Linux `epoll`/`fork` syscalls and will
> not compile on other platforms. On Windows, run everything below inside **WSL**
> or the provided [Docker](#running-with-docker) image.

---

## 1. Quick start

```bash
# Build the optimized binary
cargo build --release

# Run with the bundled config (./config.conf)
cargo run --release
```

The server starts two virtual hosts:

| URL                       | Virtual server                          |
| ------------------------- | --------------------------------------- |
| <http://localhost:8080>   | primary — static files, uploads, CGI    |
| <http://localhost:8081>   | secondary (`server_name secondary.localhost`) |

Open <http://localhost:8080> in a browser, or use `curl` (below). Stop the server
with `Ctrl-C`.

### Running a custom config

```bash
./target/release/localhost /path/to/your.conf
```

If no path is given, the server looks for `./config.conf` in the current
directory.

---

## 2. Running with Docker

```bash
# Build the image (multi-stage: compiles the binary, ships runtime assets + Python 3)
docker build -t localhost .

# Run, mapping both virtual-host ports
docker run --rm -p 8080:8080 -p 8081:8081 localhost
```

The container runs from `/app`, where `config.conf` and its relative paths
(`./www`, `./cgi-bin`) live. To serve your own config or content, mount them:

```bash
docker run --rm -p 8080:8080 \
  -v "$PWD/my.conf:/app/config.conf" \
  -v "$PWD/site:/app/www" \
  localhost
```

---

## 3. Common requests

All examples target the primary server on port 8080.

### Fetch a static file

```bash
curl http://localhost:8080/            # home page (index.html)
curl -I http://localhost:8080/         # headers only (HEAD)
curl http://localhost:8080/style.css   # any file under the route root
```

### Browse a directory listing

Routes with `directory_listing on` return an auto-generated index:

```bash
curl http://localhost:8080/files/
```

### Upload a file

`POST` to a route with an `upload_store`. The filename is taken from the
`Content-Disposition` header and sanitised before saving:

```bash
curl -X POST --data-binary @photo.jpg \
     -H 'Content-Disposition: attachment; filename="photo.jpg"' \
     http://localhost:8080/upload
```

Uploads larger than the route's `client_max_body_size` are rejected with
`413 Payload Too Large`.

### Delete a file

```bash
curl -X DELETE http://localhost:8080/upload/photo.jpg
```

### Run a CGI script

Requests to a route with a `cgi` mapping are executed by the configured
interpreter:

```bash
curl http://localhost:8080/cgi-bin/hello.py

# POST a body to a script (available to the script on stdin)
curl -X POST --data 'name=world' http://localhost:8080/cgi-bin/hello.py
```

### Follow a redirect

```bash
curl -iL http://localhost:8080/old      # 301 -> /
```

### Route by Host header (virtual hosts)

The `Host` header selects the virtual server, independent of the port:

```bash
curl -H 'Host: secondary.localhost' http://localhost:8081/
```

---

## 4. Sessions & cookies

The server issues an `HttpOnly` session cookie and keeps an in-memory session
store with a TTL. Persist the cookie across requests with a cookie jar:

```bash
# First request receives a Set-Cookie
curl -c cookies.txt http://localhost:8080/

# Subsequent requests reuse the session
curl -b cookies.txt http://localhost:8080/
```

Expired sessions are purged automatically on each event-loop iteration.

---

## 5. HTTP methods

Methods are allowed per route via the `methods` directive. A disallowed method
returns `405 Method Not Allowed`:

```bash
curl -X DELETE http://localhost:8080/        # 405 if / only allows GET/POST
```

Supported methods: `GET`, `HEAD`, `POST`, `DELETE`.

---

## 6. Timeouts & limits

| Behaviour              | Value                                                    |
| ---------------------- | ------------------------------------------------------- |
| Idle connection        | closed after **30s** of inactivity                      |
| CGI execution          | killed after **60s** → responds `504 Gateway Timeout`   |
| Request body size      | capped by `client_max_body_size` → `413` when exceeded  |

Keep-alive connections are reused; the server resets per-request state after each
response on a persistent connection.

---

## 7. Testing

An end-to-end script exercises the server over real HTTP:

```bash
# Terminal 1 — start the server
cargo run --release

# Terminal 2 — run the suite
./test_comprehensive.sh
```

---

## 8. Troubleshooting

| Symptom                                   | Likely cause / fix                                                        |
| ----------------------------------------- | ------------------------------------------------------------------------- |
| `compile_error!` on `cargo build`         | Building on non-Linux. Use WSL or Docker.                                 |
| `Address already in use`                  | Another process holds the port. Change `listen` or free the port.        |
| CGI request returns `500`/`502`           | Interpreter path in `cgi` is wrong, or the script isn't executable.       |
| CGI request returns `504`                 | Script ran longer than the 60s CGI timeout.                               |
| Upload returns `413`                      | Body exceeds `client_max_body_size` for that route.                       |
| Request returns `404`                     | No matching `location`, or file missing under the route `root`.           |
| Wrong virtual host served                 | Check the `Host` header matches a `server_name`.                          |
