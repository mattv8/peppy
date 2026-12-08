# syntax=docker/dockerfile:1.7

# One image holds both connector processes. Compose runs them as two containers with separate
# UIDs: peppy-connector (Rust runtime, entrypoint) and peppy-connector-bridge (Go host, the only
# process with egress). A companion image replaces only the bridge binary.

FROM rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc AS rust-build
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
FROM golang:1.27.4-bookworm@sha256:ce59b41415e2524ae99926fe1f37ce48ba8c194dcbd2a56a65436cdcefa2bd34 AS bridge-build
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

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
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
