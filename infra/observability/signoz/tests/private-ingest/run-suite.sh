#!/usr/bin/env bash
# Private ingest suite. On a throwaway Docker network, with per-run synthetic material, it runs:
#   - haproxy:3.2.9-alpine with the rendered base configuration and haproxy-private-ingest.cfg,
#   - otel/opentelemetry-collector-contrib:0.167.0 as the edge, with otelcol-edge.yaml,
#     otelcol-private-ingest.yaml and profiles/peppy/otelcol-edge.yaml,
#   - a stand-in SigNoz collector (network alias signoz-otel-collector) that prints what it stores,
#   - the host agent's Docker socket proxy and a docker_stats collector, when the Docker VM has
#     /var/run/docker.sock,
#   - a client container with curl that presents the synthetic client certificates.
# Nothing is published to the host. Files reach containers with docker cp; the one bind mount is
# the socket proxy configuration, read from the checkout (under $HOME, shared with Docker Desktop).
#
# Usage: tests/private-ingest/run-suite.sh <work_dir>
#   work_dir  parent of a run-<pid> scratch directory; removed when the suite passes, kept otherwise
set -euo pipefail

SUITE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STACK_DIR="$(cd "$SUITE_DIR/../.." && pwd)"
ENV_FILE="$STACK_DIR/.env.example"
HAPROXY_TEMPLATE="$STACK_DIR/haproxy.cfg.template"
HAPROXY_IMAGE="haproxy:3.2.9-alpine"
OTELCOL_IMAGE="otel/opentelemetry-collector-contrib:0.167.0"
NODE_IMAGE="node:22.14-bookworm"
HOST_DOCKER_SOCKET="/var/run/docker.sock"
LOGS_URL="https://haproxy:4320/v1/logs"
METRICS_URL="https://haproxy:4320/v1/metrics"

if [[ $# -ne 1 ]]; then
    echo "usage: run-suite.sh <work_dir>" >&2
    exit 2
fi
mkdir -p "$1"
WORK="$(cd "$1" && pwd)/run-$$"
mkdir -p "$WORK"
RUN="private-ingest-$$"
CLIENT="$RUN-client"
EDGE="$RUN-edge"
HAPROXY="$RUN-haproxy"
SINK="$RUN-sink"
NET="$RUN-net"
SOCK="$RUN-sock"
CHECKS=0

cleanup() {
    local status=$? id
    while IFS= read -r id; do
        if [[ -n "$id" ]]; then
            docker rm -f "$id" >/dev/null 2>&1 || true
        fi
    done < <(docker ps -aq --filter "name=$RUN-" 2>/dev/null || true)
    docker network rm "$NET" >/dev/null 2>&1 || true
    docker volume rm "$SOCK" >/dev/null 2>&1 || true
    if (( status == 0 )); then
        rm -rf "$WORK"
    else
        echo "scratch kept for inspection: $WORK" >&2
    fi
}
trap cleanup EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

info() { echo "==> $*"; }

expect_code() {
    local desc="$1" want="$2" got="$3"
    [[ "$got" == "$want" ]] || fail "$desc: expected HTTP $want, got ${got:-none}"
    CHECKS=$((CHECKS + 1))
    info "$desc -> $want"
}

# Reads KEY=VALUE pairs from .env.example (dummy values for the base configuration), ignoring
# comments and blank lines, as validate-config.sh does.
load_env() {
    local line key value
    while IFS= read -r line || [[ -n "$line" ]]; do
        [[ -z "$line" || "$line" == \#* ]] && continue
        key="${line%%=*}"
        value="${line#*=}"
        export "$key=$value"
    done < "$ENV_FILE"
}

render_base_haproxy() {
    python3 - "$HAPROXY_TEMPLATE" "$1" <<'PY'
import os, re, sys

src, dst = sys.argv[1], sys.argv[2]
text = open(src, encoding="utf-8").read()

def substitute(match):
    name = match.group(1)
    if name not in os.environ:
        raise SystemExit(f"render: no value for ${{{name}}}")
    return os.environ[name]

rendered = re.sub(r"\$\{([A-Z][A-Z0-9_]*)\}", substitute, text)
if re.search(r"\$\{[A-Za-z_]", rendered):
    raise SystemExit("render: unresolved placeholder remains")
open(dst, "w", encoding="utf-8").write(rendered)
PY
}

write_sink_config() {
    # Logs arrive on 4317 only, metrics on 4327 only, as in the SigNoz collector. Each receiver
    # tags what it stores with the port it listened on, so the verifier can tell them apart.
    cat > "$1" <<'YAML'
# Stand-in for signoz-otel-collector: accepts OTLP and prints every batch it stores.
receivers:
  otlp/logs:
    protocols:
      grpc:
        endpoint: 0.0.0.0:4317
      http:
        endpoint: 0.0.0.0:4318
  otlp/metrics:
    protocols:
      grpc:
        endpoint: 0.0.0.0:4327
processors:
  resource/logs_port:
    attributes:
      - key: stand_in.receiver_port
        value: "4317"
        action: upsert
  resource/metrics_port:
    attributes:
      - key: stand_in.receiver_port
        value: "4327"
        action: upsert
exporters:
  file:
    path: /dev/stdout
service:
  pipelines:
    logs:
      receivers: [otlp/logs]
      processors: [resource/logs_port]
      exporters: [file]
    metrics:
      receivers: [otlp/metrics]
      processors: [resource/metrics_port]
      exporters: [file]
YAML
}

write_stats_config() {
    cat > "$1" <<'YAML'
# docker_stats through the socket proxy, printed for the suite to count.
receivers:
  docker_stats:
    endpoint: unix:///run/otelcol-docker/docker.sock
    collection_interval: 5s
    env_vars_to_metric_labels: {}
    container_labels_to_metric_labels: {}
exporters:
  debug:
    verbosity: detailed
service:
  pipelines:
    metrics:
      receivers: [docker_stats]
      exporters: [debug]
YAML
}

prepare_material() {
    local stage="$WORK/stage"
    python3 "$SUITE_DIR/fixtures.py" certs "$WORK/material" || fail "could not generate the synthetic certificates"
    python3 "$SUITE_DIR/fixtures.py" payloads "$WORK/payload" || fail "could not generate the synthetic payloads"
    mkdir -p "$stage/haproxy" "$stage/edge/profiles" "$stage/sink" "$stage/stats"

    render_base_haproxy "$stage/haproxy/haproxy.cfg" || fail "could not render haproxy.cfg.template"
    info "haproxy.cfg.template renders"
    cp -R "$WORK/material/haproxy-tls" "$stage/haproxy/tls"
    cp "$STACK_DIR/haproxy-private-ingest.cfg" "$stage/haproxy/private-ingest.cfg"
    printf 'replica-a peppy\nreplica-b peppy\norphan-host orphan\n' > "$stage/haproxy/identities.map"

    # The edge directory mirrors the container's /etc/otelcol-contrib, as the compose overlays mount it.
    cp "$STACK_DIR/otelcol-edge.yaml" "$stage/edge/config.yaml"
    cp "$STACK_DIR/otelcol-private-ingest.yaml" "$stage/edge/private-ingest.yaml"
    cp "$STACK_DIR/profiles/peppy/otelcol-edge.yaml" "$stage/edge/profiles/peppy.yaml"
    write_sink_config "$stage/sink/sink.yaml"
    write_stats_config "$stage/stats/docker-stats.yaml"
}

# Tests the merged configurations with the same files and environment as the runtime.
check_static_configs() {
    local name="$RUN-check-haproxy"
    docker create --name "$name" --add-host otelcol-edge:127.0.0.1 -e PRIVATE_INGEST_HOP_TOKEN \
        --entrypoint haproxy "$HAPROXY_IMAGE" -c -f /usr/local/etc/haproxy/haproxy.cfg \
        -f /usr/local/etc/haproxy/private-ingest.cfg >/dev/null
    docker cp "$WORK/stage/haproxy/." "$name:/usr/local/etc/haproxy/"
    if ! docker start -a "$name" > "$WORK/check-haproxy.out" 2>&1; then
        tail -20 "$WORK/check-haproxy.out" >&2
        fail "haproxy -c rejected the merged private ingest configuration"
    fi
    info "merged HAProxy configuration passes haproxy -c"

    name="$RUN-check-edge"
    docker create --name "$name" -e PRIVATE_INGEST_HOP_TOKEN -e DIAGNOSTICS_OIDC_ISSUER_URL \
        -e DIAGNOSTICS_OIDC_AUDIENCE -e DIAGNOSTICS_OIDC_JWKS_URL "$OTELCOL_IMAGE" validate \
        --config /etc/otelcol-contrib/config.yaml --config /etc/otelcol-contrib/private-ingest.yaml \
        --config /etc/otelcol-contrib/profiles/peppy.yaml >/dev/null
    docker cp "$WORK/stage/edge/." "$name:/etc/otelcol-contrib/"
    if ! docker start -a "$name" > "$WORK/check-edge.out" 2>&1; then
        tail -20 "$WORK/check-edge.out" >&2
        fail "merged edge configuration failed collector validation"
    fi
    info "merged edge configuration passes collector validation"
}

start_runtime() {
    docker network create "$NET" >/dev/null
    docker volume create "$SOCK" >/dev/null

    docker create --name "$SINK" --network "$NET" --network-alias signoz-otel-collector --dns-search . \
        "$OTELCOL_IMAGE" --config /etc/otelcol-contrib/sink.yaml >/dev/null
    docker cp "$WORK/stage/sink/sink.yaml" "$SINK:/etc/otelcol-contrib/sink.yaml"
    docker start "$SINK" >/dev/null

    docker create --name "$EDGE" --network "$NET" --network-alias otelcol-edge --dns-search . \
        -e PRIVATE_INGEST_HOP_TOKEN -e DIAGNOSTICS_OIDC_ISSUER_URL -e DIAGNOSTICS_OIDC_AUDIENCE \
        -e DIAGNOSTICS_OIDC_JWKS_URL "$OTELCOL_IMAGE" \
        --config /etc/otelcol-contrib/config.yaml \
        --config /etc/otelcol-contrib/private-ingest.yaml \
        --config /etc/otelcol-contrib/profiles/peppy.yaml >/dev/null
    docker cp "$WORK/stage/edge/." "$EDGE:/etc/otelcol-contrib/"
    docker start "$EDGE" >/dev/null

    docker create --name "$HAPROXY" --network "$NET" --network-alias haproxy --dns-search . \
        -e PRIVATE_INGEST_HOP_TOKEN "$HAPROXY_IMAGE" \
        -f /usr/local/etc/haproxy/haproxy.cfg -f /usr/local/etc/haproxy/private-ingest.cfg >/dev/null
    docker cp "$WORK/stage/haproxy/." "$HAPROXY:/usr/local/etc/haproxy/"
    docker start "$HAPROXY" >/dev/null

    docker run -d --name "$CLIENT" --network "$NET" --dns-search . -v "$SOCK:/run/otelcol-docker" \
        "$NODE_IMAGE" sleep 3600 >/dev/null
    docker exec "$CLIENT" mkdir -p /tmp/kit /tmp/payload
    docker cp "$WORK/material/client-kit/." "$CLIENT:/tmp/kit/"
    docker cp "$WORK/payload/." "$CLIENT:/tmp/payload/"
}

# Polls a command until it prints the wanted status; the command's arguments come after the wanted status.
wait_status() {
    local desc="$1" want="$2" got="" i
    shift 2
    for i in $(seq 1 60); do
        got="$("$@")"
        if [[ "$got" == "$want" ]]; then
            info "$desc ready"
            return 0
        fi
        sleep 1
    done
    fail "$desc did not become ready (last status: ${got:-none})"
}

health_status() {
    docker exec "$CLIENT" curl -s --max-time 5 -o /dev/null -w '%{http_code}' \
        http://otelcol-edge:13133/ 2>/dev/null || true
}

# HTTP status of one request from the client container. The first argument is the client identity
# ("none" presents no certificate); the remaining arguments are curl's, the URL last. A failed
# handshake prints 000.
status_as() {
    local identity="$1"
    shift
    if [[ "$identity" == none ]]; then
        docker exec "$CLIENT" curl -s --max-time 10 -o /dev/null -w '%{http_code}' \
            --cacert /tmp/kit/server-ca.pem "$@" 2>/dev/null || true
    else
        docker exec "$CLIENT" curl -s --max-time 10 -o /dev/null -w '%{http_code}' \
            --cacert /tmp/kit/server-ca.pem --cert "/tmp/kit/$identity.pem" \
            --key "/tmp/kit/$identity.key" "$@" 2>/dev/null || true
    fi
}

# POST of a payload file with an explicit Content-Type: IDENTITY URL CTYPE FILE [curl args...]
post_typed() {
    local identity="$1" url="$2" ctype="$3" file="$4"
    shift 4
    status_as "$identity" -X POST -H "Content-Type: $ctype" --data-binary "@/tmp/payload/$file" "$@" "$url"
}

# JSON POST: IDENTITY URL FILE [curl args...]
post() {
    local identity="$1" url="$2" file="$3"
    shift 3
    post_typed "$identity" "$url" application/json "$file" "$@"
}

# DESC WANT IDENTITY URL FILE [curl args...]
expect_post() {
    local desc="$1" want="$2"
    shift 2
    expect_code "$desc" "$want" "$(post "$@")"
}

# DESC WANT IDENTITY URL CTYPE FILE
expect_post_typed() {
    local desc="$1" want="$2"
    shift 2
    expect_code "$desc" "$want" "$(post_typed "$@")"
}

# DESC WANT IDENTITY [curl args...]
expect_request() {
    local desc="$1" want="$2"
    shift 2
    expect_code "$desc" "$want" "$(status_as "$@")"
}

# Pair of direct OTLP posts to the edge receivers, which must refuse a peer without the hop token.
direct_refusal() {
    local port="$1" path="$2" code
    code="$(docker exec "$CLIENT" curl -s --max-time 5 -o /dev/null -w '%{http_code}' \
        -H 'Content-Type: application/json' --data-binary @/tmp/payload/batch.json \
        "http://otelcol-edge:$port$path" 2>/dev/null || true)"
    [[ "$code" == 401 || "$code" == 403 ]] || fail "direct POST to port $port without the hop token: expected 401 or 403, got ${code:-none}"
    CHECKS=$((CHECKS + 1))
    info "direct OTLP POST without the hop token refused on port $port -> $code"
}

# Status of a request to the Docker socket proxy: METHOD PATH [curl args...]
socket_status() {
    local method="$1" path="$2"
    shift 2
    docker exec "$CLIENT" curl -s --max-time 5 --unix-socket /run/otelcol-docker/docker.sock \
        -X "$method" -o /dev/null -w '%{http_code}' "$@" "http://localhost$path" 2>/dev/null || true
}

# Status of a HEAD request to the Docker socket proxy: PATH [curl args...]. curl's --head sends no
# body expectation, so the answer returns at once.
socket_head_status() {
    local path="$1"
    shift
    docker exec "$CLIENT" curl -s --max-time 5 --unix-socket /run/otelcol-docker/docker.sock \
        --head -o /dev/null -w '%{http_code}' "$@" "http://localhost$path" 2>/dev/null || true
}

scrape_edge_metrics() {
    # The collector's metrics listen on loopback inside the edge, so the scrape shares its namespace.
    docker run --rm --network "container:$EDGE" "$NODE_IMAGE" \
        curl -s --max-time 10 http://127.0.0.1:8888/metrics > "$WORK/edge-metrics.txt" \
        || fail "could not scrape the edge metrics on loopback"
    python3 "$SUITE_DIR/verify.py" metrics "$WORK/edge-metrics.txt" \
        || fail "edge metrics failed the drop-counter or canary check"
    CHECKS=$((CHECKS + 1))
}

run_listener_checks() {
    info "waiting for the edge and the private listener"
    wait_status "otelcol-edge health" 200 health_status
    wait_status "private listener with replica-a" 200 post replica-a "$LOGS_URL" empty.json

    info "client identities"
    expect_post "approved replica-b certificate" 200 replica-b "$LOGS_URL" empty.json
    expect_post "unmapped CN (unmapped-host) refused" 403 unmapped-host "$LOGS_URL" probe-unmapped.json
    expect_post "two CN entries in one certificate refused" 403 dual-cn "$LOGS_URL" probe-dual-cn.json
    expect_post "lookalike CN (replica-a.example) refused: match is exact" 403 lookalike "$LOGS_URL" probe-lookalike.json
    expect_post "approved CN from an untrusted CA refused at the handshake" 000 rogue-a "$LOGS_URL" probe-rogue.json
    expect_post "no client certificate refused at the handshake" 000 none "$LOGS_URL" empty.json
    expect_post "orphan-host (tenant orphan, no pipeline) accepted by HAProxy" 200 orphan-host "$LOGS_URL" probe-orphan.json

    info "direct edge receivers"
    direct_refusal 4331 /v1/logs
    direct_refusal 4332 /v1/metrics

    info "methods, paths, framing, and content type"
    expect_request "GET on the logs path refused" 405 replica-a -X GET "$LOGS_URL"
    expect_request "GET on the metrics path refused" 405 replica-a -X GET "$METRICS_URL"
    expect_request "public report path not routed privately" 404 replica-a -X POST \
        -H 'Content-Type: application/json' --data-binary @/tmp/payload/empty.json \
        https://haproxy:4320/report/v1/logs
    expect_request "unknown logs sub-path refused" 404 replica-a -X POST \
        -H 'Content-Type: application/json' --data-binary @/tmp/payload/empty.json \
        https://haproxy:4320/v1/logs/extra
    expect_request "logs path with a CANARY query string refused" 404 replica-a -X POST \
        -H 'Content-Type: application/json' --data-binary @/tmp/payload/empty.json \
        'https://haproxy:4320/v1/logs?CANARY-query-string'
    expect_post "traces route not provided (out of scope)" 404 replica-a \
        "https://haproxy:4320/v1/traces" empty.json
    expect_post_typed "text/plain body refused" 415 replica-a "$LOGS_URL" text/plain empty.json
    expect_post "unsupported Content-Encoding refused" 415 replica-a "$LOGS_URL" empty.json \
        -H 'Content-Encoding: br'
    expect_post "chunked upload refused (Content-Length required)" 411 replica-a "$LOGS_URL" empty.json \
        -H 'Transfer-Encoding: chunked'
    expect_post "logs body above 256 KiB refused" 413 replica-a "$LOGS_URL" oversize-logs.bin
    expect_post "metrics body above 512 KiB refused" 413 replica-a "$METRICS_URL" metrics-oversize.bin

    info "accepted batches"
    expect_post "approved batch from replica-a" 200 replica-a "$LOGS_URL" batch.json
    expect_post "approved batch from replica-b, with credential canaries that must be stripped" 200 \
        replica-b "$LOGS_URL" batch.json -H 'Authorization: Bearer CANARY-auth-header' -H 'Cookie: CANARY-cookie-header'
    expect_post "gzip batch from replica-b" 200 replica-b "$LOGS_URL" gzip.bin -H 'Content-Encoding: gzip'

    info "metrics"
    local spoof_headers=(
        -H 'X-Ingest-Identity: replica-b' -H 'X-Ingest-Identity: replica-c'
        -H 'x-INGEST-identity: replica-b' -H 'X-Ingest-Tenant: other'
        -H 'x-ingest-tenant: orphan' -H 'X-Ingest-Extra: spoofed'
    )
    expect_post "metrics from replica-a with spoofed identity headers" 200 replica-a \
        "$METRICS_URL" metrics-valid.json "${spoof_headers[@]}"
    expect_post "metrics from orphan-host accepted by HAProxy" 200 orphan-host \
        "$METRICS_URL" metrics-probe-orphan.json

    info "spoofed identity is ignored"
    expect_post "client identity headers from replica-a ignored" 200 replica-a \
        "$LOGS_URL" spoof-headers.json "${spoof_headers[@]}"
    expect_post "body host.name, peppy.replica and tenant from replica-a ignored" 200 replica-a \
        "$LOGS_URL" spoof-body.json

    # Scraped before the outage: the collector's counters reset when it restarts.
    scrape_edge_metrics

    info "edge outage and recovery"
    docker stop "$EDGE" >/dev/null
    local down_code="" attempt
    for attempt in $(seq 1 15); do
        down_code="$(post replica-a "$LOGS_URL" empty.json)"
        if [[ "$down_code" == 503 ]]; then
            break
        fi
        sleep 2
    done
    expect_code "edge stopped: listener refuses with 503 (after $attempt attempt(s))" 503 "$down_code"
    docker start "$EDGE" >/dev/null
    wait_status "replica-a after the edge restarts" 200 post replica-a "$LOGS_URL" empty.json
    wait_status "replica-b after the edge restarts" 200 post replica-b "$LOGS_URL" empty.json
    expect_post "post-restart batch from replica-a" 200 replica-a "$LOGS_URL" post.json

    info "per-identity rate limits"
    local first=0 i code
    for i in $(seq 1 80); do
        code="$(post replica-a "$LOGS_URL" empty.json)"
        if [[ "$code" == 429 ]]; then
            first=$i
            break
        fi
        [[ "$code" == 200 ]] || fail "replica-a logs request $i: expected 200 or 429, got $code"
    done
    [[ $first -gt 0 ]] || fail "replica-a was not rate limited within 80 log requests"
    CHECKS=$((CHECKS + 1))
    info "replica-a log requests limited (first 429 at request $first of this loop)"
    expect_post "replica-b still admitted after replica-a is rate limited" 200 replica-b "$LOGS_URL" empty.json
    expect_code "public report route answers under private rate limiting" 200 "$(docker exec "$CLIENT" \
        curl -sS --max-time 5 -o /dev/null -w '%{http_code}' -H "Host: $DIAGNOSTICS_HOST" \
        -H 'Content-Type: application/json' --data-binary '{"resourceLogs":[]}' \
        http://haproxy:8080/report/v1/logs 2>/dev/null || true)"

    # Metrics: 120 per minute per identity. The 121st request is the first refusal, and the
    # identity's logs stay admitted: the two signals have separate buckets.
    first=0
    for i in $(seq 1 140); do
        code="$(post replica-b "$METRICS_URL" metrics-empty.json)"
        if [[ "$code" == 429 ]]; then
            first=$i
            break
        fi
        [[ "$code" == 200 ]] || fail "replica-b metrics request $i: expected 200 or 429, got $code"
    done
    expect_code "replica-b metrics: first refusal at request 121 (120 per minute)" 121 "$first"
    expect_post "replica-b logs still admitted while its metrics are limited" 200 replica-b "$LOGS_URL" empty.json
}

verify_storage() {
    local i ok=0
    for i in $(seq 1 60); do
        docker logs "$SINK" > "$WORK/sink.log" 2>&1 || true
        if python3 "$SUITE_DIR/verify.py" sink "$WORK/sink.log" "$WORK/payload/expect.json" \
                > "$WORK/verify-logs.out" 2>&1 \
            && python3 "$SUITE_DIR/verify.py" sink-metrics "$WORK/sink.log" "$WORK/payload/expect-metrics.json" \
                > "$WORK/verify-metrics.out" 2>&1; then
            ok=1
            break
        fi
        sleep 1
    done
    cat "$WORK/verify-logs.out" "$WORK/verify-metrics.out" 2>/dev/null || true
    [[ $ok -eq 1 ]] || fail "stored records or datapoints differ from the approved set"
    CHECKS=$((CHECKS + 2))

    docker logs "$EDGE" > "$WORK/edge.log" 2>&1 || true
    docker logs "$HAPROXY" > "$WORK/haproxy.log" 2>&1 || true
    python3 "$SUITE_DIR/verify.py" canaries "$WORK/edge.log" "$WORK/haproxy.log" "$WORK/sink.log" \
        "$WORK/edge-metrics.txt" || fail "forbidden canary text reached a storage surface"
    CHECKS=$((CHECKS + 1))
}

run_docker_stats_checks() {
    if ! docker run --rm -v "$HOST_DOCKER_SOCKET:/probe/docker.sock:ro" --entrypoint sh "$HAPROXY_IMAGE" \
            -c 'test -S /probe/docker.sock' >/dev/null 2>&1; then
        info "docker_stats checks skipped: the Docker VM has no $HOST_DOCKER_SOCKET socket"
        return 0
    fi

    local proxy="$RUN-proxy" stats="$RUN-stats" cid i points
    docker create --name "$proxy" --network none --user 0:0 --read-only --dns-search . --memory 32m \
        -e OTELCOL_DOCKER_GID=0 \
        -v "$HOST_DOCKER_SOCKET:/var/run/docker.sock:ro" \
        -v "$SOCK:/run/otelcol-docker" \
        -v "$STACK_DIR/host-agent/docker-socket-proxy.cfg:/usr/local/etc/haproxy/haproxy.cfg:ro" \
        "$HAPROXY_IMAGE" >/dev/null
    docker start "$proxy" >/dev/null
    wait_status "socket proxy answers GET /containers/json" 200 socket_status GET /containers/json

    cid="$(docker inspect --format '{{.Id}}' "$CLIENT")"
    expect_code "socket proxy: container list allowed" 200 "$(socket_status GET /containers/json)"
    expect_code "socket proxy: container inspect allowed" 200 "$(socket_status GET "/containers/$cid/json")"
    expect_code "socket proxy: container stats allowed" 200 "$(socket_status GET "/containers/$cid/stats?stream=false")"
    expect_code "socket proxy: container create refused" 403 "$(socket_status POST /containers/create \
        -H 'Content-Type: application/json' -d '{"Image":"example.com/none"}')"
    expect_code "socket proxy: container archive refused" 403 "$(socket_status GET "/containers/$cid/archive?path=/")"
    expect_code "socket proxy: image list refused" 403 "$(socket_status GET /images/json)"

    # Path tricks: a dot-segment or percent-encoded traversal must never reach the Docker API.
    # --path-as-is stops curl from resolving the dot segments before they are sent.
    expect_code "socket proxy: dot-segment traversal refused" 403 \
        "$(socket_status GET "/containers/x/../../images/json" --path-as-is)"
    expect_code "socket proxy: percent-encoded traversal refused" 403 \
        "$(socket_status GET "/containers/%2e%2e/json" --path-as-is)"

    # Upgrade requests would turn the proxied connection into a raw tunnel.
    expect_code "socket proxy: Upgrade header refused" 403 \
        "$(socket_status GET "/containers/$cid/json" -H 'Connection: Upgrade' -H 'Upgrade: tcp')"
    expect_code "socket proxy: Connection: upgrade without Upgrade refused" 403 \
        "$(socket_status GET "/containers/$cid/json" -H 'Connection: upgrade')"

    # Only GET is allowed; HEAD is refused too, though the Docker client falls back from HEAD to GET.
    expect_code "socket proxy: HEAD on the ping path refused" 403 "$(socket_head_status /containers/json)"

    # Stats must ask for one sample in the exact query shape docker_stats 0.167.0 sends.
    expect_code "socket proxy: stats without stream=false refused" 403 \
        "$(socket_status GET "/containers/$cid/stats")"
    expect_code "socket proxy: stats with stream=true refused" 403 \
        "$(socket_status GET "/containers/$cid/stats?stream=true")"
    expect_code "socket proxy: stats with a repeated stream parameter refused" 403 \
        "$(socket_status GET "/containers/$cid/stats?stream=false&stream=true")"
    expect_code "socket proxy: stats with a differently spelled stream value refused" 403 \
        "$(socket_status GET "/containers/$cid/stats?stream=0&stream=false")"
    expect_code "socket proxy: stats with one-shot=true and stream=false allowed" 200 \
        "$(socket_status GET "/containers/$cid/stats?one-shot=true&stream=false")"

    docker create --name "$stats" --network none --user 0 --dns-search . -v "$SOCK:/run/otelcol-docker" \
        "$OTELCOL_IMAGE" --config /etc/otelcol-contrib/docker-stats.yaml >/dev/null
    docker cp "$WORK/stage/stats/docker-stats.yaml" "$stats:/etc/otelcol-contrib/docker-stats.yaml"
    docker start "$stats" >/dev/null
    points=0
    for i in $(seq 1 60); do
        points="$(docker logs "$stats" 2>&1 | grep -c 'Name: container\.' || true)"
        if [[ "$points" -gt 0 ]]; then
            break
        fi
        sleep 1
    done
    [[ "$points" -gt 0 ]] || fail "docker_stats produced no container metrics through the socket proxy"
    CHECKS=$((CHECKS + 1))
    info "docker_stats: $points container metric descriptors through the socket proxy"
}

main() {
    local started=$SECONDS
    command -v python3 >/dev/null || fail "python3 is required"
    command -v openssl >/dev/null || fail "openssl is required"
    docker info >/dev/null 2>&1 || fail "the Docker daemon is not reachable"
    [[ -f "$ENV_FILE" ]] || fail "missing $ENV_FILE"

    load_env
    export PRIVATE_INGEST_HOP_TOKEN
    PRIVATE_INGEST_HOP_TOKEN="$(openssl rand -hex 24)"
    local image
    for image in "$HAPROXY_IMAGE" "$OTELCOL_IMAGE" "$NODE_IMAGE"; do
        docker image inspect "$image" >/dev/null 2>&1 || docker pull "$image" >/dev/null \
            || fail "could not pull $image"
    done

    prepare_material
    check_static_configs
    start_runtime
    run_listener_checks
    verify_storage
    run_docker_stats_checks
    info "private ingest suite passed: $CHECKS checks in $((SECONDS - started))s"
}

main "$@"
