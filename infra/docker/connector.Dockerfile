# syntax=docker/dockerfile:1.7

# One image holds both connector processes. Compose runs them as two containers with separate
# UIDs: peppy-connector (Rust runtime, entrypoint) and peppy-connector-bridge (Go host, the only
# process with egress). A companion image replaces only the bridge binary.

FROM rust:1.100.1-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS rust-build
ARG TARGETPLATFORM
WORKDIR /src
RUN apt-get update \
    && apt-get install --yes --no-install-recommends build-essential pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY vendor ./vendor
COPY crates ./crates
COPY services ./services
RUN --mount=type=cache,id=peppy-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=peppy-connector-target-${TARGETPLATFORM},target=/src/target \
    cargo build --release --locked -p peppy-connector \
    && mkdir -p /out \
    && cp /src/target/release/peppy-connector /out/peppy-connector

# The bridge uses cgo (SQLCipher), so it builds with the Debian toolchain of the golang image.
FROM golang:1.27.5-bookworm@sha256:d545147393d9f53226bb60624f0f53a6173493c9d3eb456ec800e15b9152036e AS bridge-build
ARG TARGETPLATFORM
WORKDIR /src/bridge
COPY services/connector/bridge/go.mod services/connector/bridge/go.sum ./
RUN --mount=type=cache,id=peppy-connector-go-mod-${TARGETPLATFORM},target=/go/pkg/mod \
    go mod download
COPY services/connector/bridge ./
RUN --mount=type=cache,id=peppy-connector-go-mod-${TARGETPLATFORM},target=/go/pkg/mod \
    --mount=type=cache,id=peppy-connector-go-build-${TARGETPLATFORM},target=/root/.cache/go-build \
    sh ./check-licenses.sh \
    && CGO_ENABLED=1 go build -trimpath -ldflags="-s -w" -o /out/peppy-connector-bridge ./cmd/peppy-connector-bridge
RUN mkdir -p /out && test -x /out/peppy-connector-bridge

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
# The shell and coreutils run the state-init step; curl runs the worker health check.
RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates curl libssl3 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=rust-build /out/peppy-connector /usr/local/bin/peppy-connector
COPY --from=bridge-build /out/peppy-connector-bridge /usr/local/bin/peppy-connector-bridge
# Mount point for the read-only plugin folder in infra/compose/compose.connector.yml.
RUN mkdir -p /opt/peppy-connector/plugins
# Numeric IDs match infra/compose/compose.connector.yml: the worker is 10001 and the bridge 10002.
# Both share group 10100 for the socket and boot-token directories.
USER 10001:10100
ENTRYPOINT ["/usr/local/bin/peppy-connector"]
