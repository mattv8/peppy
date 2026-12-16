#!/usr/bin/env bash
# Real host, proxy and edge configurations against a disposable OTLP sink.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/peppy-apm-test.XXXXXX")"
PREFIX="peppy-apm-test-$$-$RANDOM"
NET="$PREFIX-net"
COLLECTOR="otel/opentelemetry-collector-contrib:0.167.0"
HAPROXY="haproxy:3.2.9-alpine"
CLIENT="node:22.14-bookworm"
TOKEN="synthetic-hosted-token"
HOP="synthetic-hop-token"

cleanup() {
    local name
    if [[ ${result:-1} != 0 ]]; then
        for name in host edge proxy sink; do
            echo "--- $name logs ---" >&2
            docker logs "$PREFIX-$name" 2>&1 >&2 || true
        done
    fi
    for name in client host edge proxy sink; do
        docker rm -f "$PREFIX-$name" >/dev/null 2>&1 || true
    done
    docker network rm "$NET" >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

for file in otelcol-edge.yaml otelcol-server-logs.yaml otelcol-server-apm.yaml \
    otelcol-shipper.example.yaml otelcol-shipper-apm.yaml haproxy-server.cfg.template; do
    [[ -f "$ROOT/$file" ]] || fail "required configuration is missing: $file"
done
docker info >/dev/null 2>&1 || fail "Docker daemon is unavailable"
python3 "$ROOT/tests/server-logs/fixtures.py" certs "$WORK"
python3 "$ROOT/tests/server-logs/fixtures.py" payloads "$WORK/log-payload"
python3 "$HERE/fixtures.py" "$WORK/payload"

python3 - "$ROOT/.env.example" "$ROOT/haproxy.cfg.template" "$WORK/haproxy.cfg" <<'PY'
import re
import sys
from pathlib import Path

env = dict(line.split("=", 1) for line in Path(sys.argv[1]).read_text().splitlines()
           if line and not line.startswith("#") and "=" in line)
text = Path(sys.argv[2]).read_text()
Path(sys.argv[3]).write_text(re.sub(r"\$\{([A-Z][A-Z0-9_]*)\}",
                                    lambda match: env[match.group(1)], text))
PY

docker network create "$NET" >/dev/null
docker create --name "$PREFIX-sink" --network "$NET" --network-alias signoz-otel-collector \
    "$COLLECTOR" --config /etc/otelcol-contrib/sink.yaml >/dev/null
docker cp "$HERE/sink.yaml" "$PREFIX-sink:/etc/otelcol-contrib/sink.yaml"
docker start "$PREFIX-sink" >/dev/null

docker create --name "$PREFIX-edge" --network "$NET" --network-alias otelcol-edge \
    --env-file "$ROOT/.env.example" -e SERVER_LOGS_HOP_TOKEN="$HOP" "$COLLECTOR" \
    --config /etc/otelcol-contrib/edge.yaml --config /etc/otelcol-contrib/logs.yaml \
    --config /etc/otelcol-contrib/apm.yaml >/dev/null
docker cp "$ROOT/otelcol-edge.yaml" "$PREFIX-edge:/etc/otelcol-contrib/edge.yaml"
docker cp "$ROOT/otelcol-server-logs.yaml" "$PREFIX-edge:/etc/otelcol-contrib/logs.yaml"
docker cp "$ROOT/otelcol-server-apm.yaml" "$PREFIX-edge:/etc/otelcol-contrib/apm.yaml"
docker start "$PREFIX-edge" >/dev/null

docker create --name "$PREFIX-proxy" --network "$NET" --network-alias haproxy \
    -e SERVER_LOGS_HOP_TOKEN="$HOP" -e APM_EDGE_HOST=otelcol-edge "$HAPROXY" \
    -f /usr/local/etc/haproxy/haproxy.cfg -f /usr/local/etc/haproxy/server.cfg >/dev/null
docker cp "$WORK/haproxy.cfg" "$PREFIX-proxy:/usr/local/etc/haproxy/haproxy.cfg"
docker cp "$ROOT/haproxy-server.cfg.template" "$PREFIX-proxy:/usr/local/etc/haproxy/server.cfg"
docker cp "$WORK/haproxy-tls" "$PREFIX-proxy:/usr/local/etc/haproxy/tls"
docker start "$PREFIX-proxy" >/dev/null

# The pinned collector image has no journalctl. Run its unchanged binary in the
# pinned client image with an idle journal stand-in; edge log coexistence is
# exercised separately through the real private listener.
docker cp "$PREFIX-sink:/otelcol-contrib" "$WORK/otelcol-contrib"
mkdir -p "$WORK/host-bin" "$WORK/host-config"
printf '#!/bin/sh\nexec sleep 3600\n' > "$WORK/host-bin/journalctl"
chmod 755 "$WORK/host-bin/journalctl"
cp "$ROOT/otelcol-shipper.example.yaml" "$WORK/host-config/shipper.yaml"
cp "$ROOT/otelcol-shipper-apm.yaml" "$WORK/host-config/apm.yaml"
docker create --name "$PREFIX-host" --network "$NET" --network-alias host-collector \
    -e PEPPY_APM_BIND_IP=0.0.0.0 -e PEPPY_APM_HOSTED_TOKEN="$TOKEN" \
    -e PEPPY_APM_RELAY_TOKEN=synthetic-relay-token -e PEPPY_APM_MCP_TOKEN=synthetic-mcp-token \
    -e PEPPY_OTLP_ENDPOINT=https://haproxy:4320 -e PEPPY_OTLP_CA_FILE=/tmp/certs/server-ca.pem \
    -e PEPPY_OTLP_CERT_FILE=/tmp/certs/replica-a.pem -e PEPPY_OTLP_KEY_FILE=/tmp/certs/replica-a.key \
    -e PEPPY_OTLP_STATE_DIR=/tmp/journal-state --entrypoint /usr/local/bin/otelcol-contrib "$CLIENT" \
    --config /etc/otelcol-contrib/shipper.yaml --config /etc/otelcol-contrib/apm.yaml >/dev/null
docker cp "$WORK/otelcol-contrib" "$PREFIX-host:/usr/local/bin/otelcol-contrib"
docker cp "$WORK/host-bin/journalctl" "$PREFIX-host:/usr/local/bin/journalctl"
docker cp "$WORK/host-config" "$PREFIX-host:/etc/otelcol-contrib"
docker cp "$WORK/client-kit" "$PREFIX-host:/tmp/certs"
docker start "$PREFIX-host" >/dev/null

docker run -d --name "$PREFIX-client" --network "$NET" "$CLIENT" sleep 3600 >/dev/null
docker cp "$WORK/client-kit" "$PREFIX-client:/tmp/certs"
docker cp "$WORK/payload" "$PREFIX-client:/tmp/payload"
docker cp "$WORK/log-payload" "$PREFIX-client:/tmp/log-payload"

request() {
    docker exec "$PREFIX-client" curl -sS --max-time 5 -o /dev/null -w '%{http_code}' "$@" 2>/dev/null || true
}
proxy_post() {
    local identity="$1" signal="$2" payload="$3"
    shift 3
    request --cacert /tmp/certs/server-ca.pem --cert "/tmp/certs/$identity.pem" \
        --key "/tmp/certs/$identity.key" -H 'Content-Type: application/json' \
        --data-binary "@$payload" "$@" "https://haproxy:4320/v1/$signal"
}
expect() {
    local expected="$1" actual="$2" description="$3"
    [[ "$actual" == "$expected" ]] || fail "$description: expected $expected, got $actual"
}
wait_post() {
    local code=""
    for _ in $(seq 1 30); do
        code="$(proxy_post replica-a traces /tmp/payload/hosted-traces-clean.json)"
        [[ "$code" == 200 ]] && return
        sleep 1
    done
    fail "proxy/edge not ready: $code"
}
wait_post

for _ in $(seq 1 30); do
    code="$(request -H 'Content-Type: application/json' -H "Authorization: Bearer $TOKEN" \
        --data-binary @/tmp/payload/hosted-traces-clean.json http://host-collector:4341/v1/traces)"
    [[ "$code" == 200 ]] && break
    sleep 1
done
expect 200 "$code" "host receiver readiness"

for signal in traces metrics; do
    for identity in replica-a replica-b; do
        expect 200 "$(proxy_post "$identity" "$signal" "/tmp/payload/hosted-$signal-clean.json")" "$identity $signal"
        expect 200 "$(proxy_post "$identity" "$signal" "/tmp/payload/hosted-$signal.json")" "$identity $signal hostile"
        fields="resource scope attributes"
        if [[ "$signal" == traces ]]; then
            fields="$fields traceState events links status"
        else
            fields="$fields description exemplars"
        fi
        for field in $fields; do
            expect 200 "$(proxy_post "$identity" "$signal" "/tmp/payload/hosted-$signal-forbidden-$field.json")" \
                "$identity $signal forbidden $field"
        done
    done
    expect 403 "$(proxy_post replica-c "$signal" "/tmp/payload/hosted-$signal-clean.json")" "unknown certificate"
    code="$(request --cacert /tmp/certs/server-ca.pem -H 'Content-Type: application/json' \
        --data-binary "@/tmp/payload/hosted-$signal-clean.json" "https://haproxy:4320/v1/$signal")"
    expect 000 "$code" "missing client certificate"
done
for pair in 4351:traces 4352:traces 4361:metrics 4362:metrics; do
    port="${pair%%:*}" signal="${pair#*:}"
    code="$(request -H 'Content-Type: application/json' --data-binary "@/tmp/payload/hosted-$signal-clean.json" \
        "http://otelcol-edge:$port/v1/$signal")"
    [[ "$code" == 401 || "$code" == 403 ]] || fail "edge $port accepted or failed without hop auth: $code"
done
for pair in 4341:hosted 4342:relay 4343:hosted-mcp; do
    port="${pair%%:*}" service="${pair#*:}"
    case "$service" in
        hosted) service_token="$TOKEN" ;;
        relay) service_token="synthetic-relay-token" ;;
        hosted-mcp) service_token="synthetic-mcp-token" ;;
    esac
    for signal in traces metrics; do
        url="http://host-collector:$port/v1/$signal"
        payload="/tmp/payload/$service-$signal-clean.json"
        code="$(request -H 'Content-Type: application/json' --data-binary "@$payload" "$url")"
        [[ "$code" == 401 || "$code" == 403 ]] || fail "host $port accepted or failed without auth: $code"
        expect 200 "$(request -H 'Content-Type: application/json' -H "Authorization: Bearer $service_token" \
            --data-binary "@$payload" "$url")" "host $service $signal"
    done
done
expect 200 "$(proxy_post replica-a logs /tmp/log-payload/batch.json)" "existing logs route"

# Send each uniquely timestamped invalid point directly through an authenticated
# edge receiver, avoiding the deliberately small public proxy quota.
for fixture in "$WORK"/payload/invalid-*.json; do
    [[ "$fixture" == */invalid-markers.json ]] && continue
    name="$(basename "$fixture")"
    expect 200 "$(request -H 'Content-Type: application/json' -H "Authorization: Bearer $HOP" \
        --data-binary "@/tmp/payload/$name" http://otelcol-edge:4361/v1/metrics)" "$name"
done
expect 200 "$(request -H 'Content-Type: application/json' -H "Authorization: Bearer $HOP" \
    --data-binary @/tmp/payload/numeric-barrier.json http://otelcol-edge:4361/v1/metrics)" \
    "numeric test barrier"

for _ in $(seq 1 45); do
    code="$(proxy_post replica-a metrics /tmp/payload/hosted-metrics-clean.json)"
    [[ "$code" == 429 ]] && break
    expect 200 "$code" "metric quota"
done
expect 429 "$code" "metric quota enforced"
expect 200 "$(proxy_post replica-a traces /tmp/payload/hosted-traces-clean.json)" "independent trace quota"
expect 200 "$(proxy_post replica-b metrics /tmp/payload/hosted-metrics-clean.json)" "independent replica quota"
expect 200 "$(proxy_post replica-a logs /tmp/log-payload/batch.json)" "independent log quota"

# The sink verifier waits for the post-fixture barrier before checking absence.
for _ in $(seq 1 60); do
    docker logs "$PREFIX-sink" >"$WORK/sink.log" 2>&1
    python3 "$HERE/verify.py" "$WORK/sink.log" "$WORK/payload/invalid-markers.json" >"$WORK/verify.log" 2>&1 && break
    sleep 1
done
cat "$WORK/verify.log"
python3 "$HERE/verify.py" "$WORK/sink.log" "$WORK/payload/invalid-markers.json" || fail "sink verification"
for name in host edge proxy sink; do
    docker logs "$PREFIX-$name" >"$WORK/$name.log" 2>&1
    if grep -q 'CANARY-apm-private' "$WORK/$name.log"; then
        fail "privacy canary reached $name logs"
    fi
done
result=0
echo "APM runtime suite passed"
