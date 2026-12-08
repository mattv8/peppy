# syntax=docker/dockerfile:1.7

# Browser assets are portable, but their build toolchain must run natively on
# the BuildKit builder platform.
FROM --platform=$BUILDPLATFORM rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc AS web-build
ARG BUILDARCH
ARG BUILDPLATFORM
ARG EMSDK_VERSION=6.0.11
ARG EMSDK_REVISION=dd8e25632640cfc1fb570c7fa4cc374e8a5e5a72
ARG NODE_VERSION=26.12.0
ARG PNPM_VERSION=12.8.1
WORKDIR /src
RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates curl git python3 tar xz-utils build-essential cmake pkg-config libssl-dev libsodium-dev libsqlite3-dev \
    && rm -rf /var/lib/apt/lists/* \
    && git init /opt/emsdk \
    && cd /opt/emsdk \
    && git remote add origin https://github.com/emscripten-core/emsdk.git \
    && git fetch --depth 1 origin "refs/tags/$EMSDK_VERSION" \
    && git checkout --detach FETCH_HEAD \
    && test "$(git rev-parse HEAD)" = "$EMSDK_REVISION" \
    && ./emsdk install "$EMSDK_VERSION" \
    && ./emsdk activate "$EMSDK_VERSION" \
    && case "$(dpkg --print-architecture)" in amd64) node_arch=x64 ;; arm64) node_arch=arm64 ;; *) echo "unsupported Node architecture" >&2; exit 1 ;; esac \
    && cd /tmp && node_archive="node-v${NODE_VERSION}-linux-${node_arch}.tar.xz" \
    && curl --fail --location --silent --show-error -O "https://nodejs.org/dist/v${NODE_VERSION}/SHASUMS256.txt" \
    && curl --fail --location --silent --show-error -O "https://nodejs.org/dist/v${NODE_VERSION}/${node_archive}" \
    && grep "  ${node_archive}$" SHASUMS256.txt | sha256sum -c - \
    && tar -xJf "$node_archive" --strip-components=1 -C /usr/local \
    && rm -f SHASUMS256.txt "$node_archive" \
    && npm install --global corepack@0.36.0 \
    && COREPACK_HOME=/root/.cache/corepack corepack enable \
    && COREPACK_HOME=/root/.cache/corepack corepack prepare "pnpm@${PNPM_VERSION}" --activate \
    && rustup target add wasm32-unknown-emscripten wasm32-wasip1
ENV EMSDK=/opt/emsdk \
    EM_CONFIG=/opt/emsdk/.emscripten \
    EM_CACHE=/opt/emsdk/upstream/emscripten/cache \
    PATH=/opt/emsdk:/opt/emsdk/upstream/emscripten:/usr/local/bin:/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

COPY Cargo.toml Cargo.lock rust-toolchain.toml package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY vendor ./vendor
COPY crates ./crates
COPY services ./services
COPY infra/build/build-browser-core.sh infra/build/build-web-client.sh ./infra/build/
COPY apps/desktop ./apps/desktop
COPY apps/web ./apps/web
COPY packages/browser-runtime ./packages/browser-runtime
COPY packages/contracts ./packages/contracts
COPY packages/desktop-ui ./packages/desktop-ui
COPY packages/generated ./packages/generated
COPY packages/mobile-design ./packages/mobile-design
COPY packages/plugin-sdk ./packages/plugin-sdk
COPY packages/typescript-ast ./packages/typescript-ast
# The plugin worker compiles its locked WASI guest offline.
RUN --mount=type=cache,id=peppy-browser-core-${BUILDARCH},target=/src/target/browser-core \
    --mount=type=cache,id=peppy-pnpm-${BUILDARCH},target=/root/.cache/pnpm \
    cargo fetch --locked --manifest-path crates/plugin-runtime/guest/Cargo.toml \
    && CARGO_TARGET_DIR=/src/target/browser-core \
    bash infra/build/build-web-client.sh

FROM --platform=$BUILDPLATFORM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS web-assets
COPY infra/dev/copy-web-assets.sh /usr/local/bin/copy-web-assets
COPY --from=web-build /src/apps/web/dist /web
ENTRYPOINT ["/usr/local/bin/copy-web-assets"]

FROM rust:1.100.1-slim-bookworm@sha256:e7e97f5b70b6b2ddad4aa07a235d2cf56863618ea254483aebf9e93fbac6f3bc AS build
ARG TARGETPLATFORM
WORKDIR /src
RUN apt-get update \
    && apt-get install --yes --no-install-recommends build-essential \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY vendor ./vendor
COPY crates ./crates
COPY services ./services
RUN --mount=type=cache,id=peppy-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=peppy-server-target-${TARGETPLATFORM},target=/src/target \
    cargo build --release --locked -p peppy-server \
    && mkdir -p /out \
    && cp /src/target/release/peppy-server /out/peppy-server

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home peppy
COPY --from=build /out/peppy-server /usr/local/bin/peppy-server
COPY --from=web-build /src/apps/web/dist /usr/share/peppy/web
ENV PEPPY_WEB_CLIENT_DIR=/usr/share/peppy/web \
    RUNNING_IN_CONTAINER=1 \
    BIND_ADDR=0.0.0.0:8080
USER peppy
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/peppy-server"]
