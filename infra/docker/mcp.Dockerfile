# syntax=docker/dockerfile:1.7

FROM rust:1.100.1-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS build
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
    --mount=type=cache,id=peppy-mcp-target-${TARGETPLATFORM},target=/src/target \
    cargo build --release --locked -p peppy-mcp \
    && mkdir -p /out \
    && cp /src/target/release/peppy-mcp /out/peppy-mcp

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates curl libssl3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home peppy
COPY --from=build /out/peppy-mcp /usr/local/bin/peppy-mcp
USER peppy
ENTRYPOINT ["/usr/local/bin/peppy-mcp"]
