# syntax=docker/dockerfile:1

##############################
# Build stage
##############################
FROM rust:1-slim-bookworm AS builder

WORKDIR /build

# Cache dependencies separately from source for faster rebuilds.
COPY Cargo.toml Cargo.lock* ./
RUN mkdir src && echo "fn main() {}" > src/main.rs \
    && cargo build --release \
    && rm -rf src

# Build the real binary.
COPY src ./src
RUN touch src/main.rs && cargo build --release

##############################
# Runtime stage
##############################
FROM debian:bookworm-slim AS runtime

# python3 is required for CGI scripts (see config.conf -> /usr/bin/python3).
RUN apt-get update \
    && apt-get install -y --no-install-recommends python3 ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && ln -sf /usr/bin/python3 /usr/local/bin/python3

WORKDIR /app

# Server binary.
COPY --from=builder /build/target/release/localhost /usr/local/bin/localhost

# Runtime assets the server serves / executes at the configured relative paths.
COPY config.conf ./config.conf
COPY www ./www
COPY cgi-bin ./cgi-bin

# Virtual servers defined in config.conf.
EXPOSE 8080 8081

# config.conf uses relative paths (./www, ./cgi-bin), so run from /app.
ENTRYPOINT ["localhost"]
CMD ["config.conf"]
