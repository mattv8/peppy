#!/usr/bin/env bash
# Validates the SigNoz diagnostics template without deploying anything.
#
# Always (offline):
#   - renders haproxy.cfg.template and checks no ${PLACEHOLDER} remains
#   - checks the ClickHouse XML files parse
#   - checks no private host, domain, or address leaked into this directory
#   - asserts the security invariants the template must keep
#
# When the Docker daemon is reachable, also runs:
#   - docker compose config
#   - haproxy -c on the rendered config
#   - otelcol-contrib validate on otelcol-edge.yaml and the shipper example
#   - signoz-collector start check on otelcol-signoz.yaml
#   - the SigNoz query service ClickHouse DSN check
#   - a runtime regression suite on a throwaway network: the real otelcol-edge and
#     HAProxy, a stand-in SigNoz collector that prints what it receives, and an echo
#     backend behind a second HAProxy that shows what is forwarded. It checks the report
#     firewall, CORS, client IP handling, header stripping, and byte budgets.
#   - the private server-log listener (docker-compose.server-logs.yml): the real merged
#     HAProxy and otelcol-edge configurations, synthetic per-run mTLS certificates, approved
#     and forbidden OTLP records, outage recovery, and the per-identity rate limit (tests/server-logs)
#   - the ensure-log-retention tests (tests/retention)
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

readonly ENV_FILE=".env.example"
readonly HAPROXY_IMAGE="haproxy:3.2.9-alpine"
readonly OTELCOL_CONTRIB_IMAGE="otel/opentelemetry-collector-contrib:0.167.0"
readonly SIGNOZ_COLLECTOR_IMAGE="signoz/signoz-otel-collector:0.111.34"
readonly SIGNOZ_IMAGE="signoz/signoz:v0.76.2"
readonly NODE_IMAGE="node:22.14-bookworm"
readonly SERVER_LOGS_DIR="$SCRIPT_DIR/tests/server-logs"
readonly SERVER_LOGS_URL="https://haproxy:4320/v1/logs"

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/signoz-validate.XXXXXX")"
RUNTIME_PREFIX="signoz-validate-$$"
cleanup() {
    local name
    for name in sink edge echo client haproxy haproxy-probe untrusted \
        sl-sink sl-edge sl-client sl-haproxy sl-check; do
        docker rm -f "$RUNTIME_PREFIX-$name" >/dev/null 2>&1 || true
    done
    docker network rm "$RUNTIME_PREFIX-net" "$RUNTIME_PREFIX-net2" "$RUNTIME_PREFIX-slnet" >/dev/null 2>&1 || true
    rm -rf "$WORK_DIR"
}
trap cleanup EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

info() { echo "==> $*"; }

# Read KEY=VALUE pairs from .env.example, ignoring comments and blank lines.
load_env() {
    local line key value
    while IFS= read -r line || [[ -n "$line" ]]; do
        [[ -z "$line" || "$line" == \#* ]] && continue
        key="${line%%=*}"
        value="${line#*=}"
        export "$key=$value"
    done < "$ENV_FILE"
}

render_haproxy() {
    python3 - "$SCRIPT_DIR/haproxy.cfg.template" "$WORK_DIR/haproxy.cfg" <<'PY'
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

check_xml() {
    local file
    for file in clickhouse-lxc-limits.xml clickhouse-users-limits.xml clickhouse-cluster.xml; do
        python3 -c 'import sys, xml.etree.ElementTree as ET; ET.parse(sys.argv[1])' "$file" \
            || fail "invalid XML: $file"
    done
    info "ClickHouse XML parses"
}

# Scans every file in this directory, this script included, for private IPv4 literals and
# private hostnames. Allowed: loopback, the unspecified address, and the RFC 5737 documentation
# ranges. There are no exclusions and no operator-supplied patterns.
check_no_private_leaks() {
    python3 - "$SCRIPT_DIR" <<'PY' || fail "private host, domain, or address found in infra/observability/signoz"
import ipaddress, os, re, sys

root = sys.argv[1]
ip_re = re.compile(r"(?<![0-9.])((?:[0-9]{1,3}\.){3}[0-9]{1,3})(?![0-9.])")
name_re = re.compile(r"(?i)(?<![A-Za-z0-9-])(?:[A-Za-z0-9-]+\.)+(?:us|local|lan|internal)(?![A-Za-z0-9-])")
allowed_nets = [ipaddress.ip_network(n) for n in ("127.0.0.0/8", "192.0.2.0/24", "198.51.100.0/24", "203.0.113.0/24")]
# Built from parts so this scanner does not contain the range it describes.
cgnat = ipaddress.ip_network(f"{100}.{64}.0.0/10")

def private_ip(text):
    try:
        addr = ipaddress.ip_address(text)
    except ValueError:
        return False
    if addr == ipaddress.ip_address("0.0.0.0") or any(addr in net for net in allowed_nets):
        return False
    return addr.is_private or addr.is_link_local or addr in cgnat

hits = []
for dirpath, _, names in os.walk(root):
    for name in names:
        path = os.path.join(dirpath, name)
        with open(path, encoding="utf-8", errors="replace") as handle:
            for number, line in enumerate(handle, 1):
                found = [m.group(1) for m in ip_re.finditer(line) if private_ip(m.group(1))]
                found += [m.group(0) for m in name_re.finditer(line)]
                for text in found:
                    hits.append(f"{os.path.relpath(path, root)}:{number}: {text}")

if hits:
    print("\n".join(hits))
    sys.exit(1)
PY
    info "no private hosts, domains, or addresses"
}

# Each entry is a fixed string that must be present in the named file.
assert_contains() {
    local file="$1" needle="$2"
    grep -qF -- "$needle" "$file" || fail "$file is missing required setting: $needle"
}

assert_absent() {
    local file="$1" needle="$2"
    if grep -qF -- "$needle" "$file"; then
        fail "$file must not contain: $needle"
    fi
}

check_invariants() {
    local haproxy="$WORK_DIR/haproxy.cfg"
    local edge="otelcol-edge.yaml"

    assert_contains "$SCRIPT_DIR/clickhouse-lxc-limits.xml" "<max_server_memory_usage>3221225472</max_server_memory_usage>"
    assert_contains "$SCRIPT_DIR/clickhouse-users-limits.xml" "<max_memory_usage>1073741824</max_memory_usage>"
    assert_contains "$SCRIPT_DIR/docker-compose.yml" "SIGNOZ_TELEMETRYSTORE_CLICKHOUSE_DSN: tcp://clickhouse:9000"
    assert_contains "$SCRIPT_DIR/docker-compose.yml" '"${SIGNOZ_UI_BIND_IP:-127.0.0.1}:${SIGNOZ_UI_PORT:-3301}:8080"'
    assert_contains "$SCRIPT_DIR/.env.example" 'SIGNOZ_UI_BIND_IP=127.0.0.1'
    assert_absent "$SCRIPT_DIR/docker-compose.yml" "ClickHouseUrl"
    assert_contains "$SCRIPT_DIR/docker-compose.yml" '- ${HAPROXY_CFG_PATH:-./haproxy.cfg}:/usr/local/etc/haproxy/haproxy.cfg:ro'
    assert_absent "$SCRIPT_DIR/docker-compose.yml" '- ./haproxy.cfg:/usr/local/etc/haproxy/haproxy.cfg'
    assert_contains "$SCRIPT_DIR/.env.example" 'HAPROXY_CFG_PATH=./haproxy.cfg'

    assert_contains "$haproxy" 'return status 421'
    assert_contains "$haproxy" 'nbthread 1'
    assert_contains "$haproxy" 'gpc(1),gpc_rate(1,86400s),http_req_rate(60s)'
    assert_contains "$haproxy" 'expire 2d'
    assert_contains "$haproxy" 'backend report_tbl_backend'
    assert_contains "$haproxy" 'sc_gpc_rate(0,0),add(txn.content_length)'
    assert_contains "$haproxy" 'sc_gpc_rate(0,1),add(txn.content_length)'
    assert_contains "$haproxy" 'http-request sc-add-gpc(0,0) var(txn.content_length)'
    assert_contains "$haproxy" 'http-request sc-add-gpc(0,1) var(txn.content_length)'
    assert_contains "$haproxy" 'http-request del-header Cookie'
    assert_contains "$haproxy" 'http-request del-header X-Forwarded-For'
    assert_contains "$haproxy" 'http-request del-header Forwarded'
    assert_contains "$haproxy" 'http-request del-header X-Real-IP'
    assert_contains "$haproxy" 'http-request del-header CF-Connecting-IP'
    assert_contains "$haproxy" 'http-request del-header True-Client-IP'
    assert_contains "$haproxy" 'http-request del-header X-Client-IP'
    assert_contains "$haproxy" 'http-request del-header X-Forwarded-Host'
    assert_contains "$haproxy" 'http-request del-header X-Forwarded-Proto'
    assert_contains "$haproxy" 'set-src req.fhdr(X-Real-IP),ipmask(32,128)'
    assert_contains "$haproxy" '^[0-9A-Fa-f:]{1,30}:([0-9]{1,3}[.]){3}[0-9]{1,3}$'
    assert_contains "$haproxy" 'huge_content_length req.fhdr(content-length) -m reg ^0*[1-9][0-9]{7,}$'
    assert_contains "$haproxy" 'acl has_single_content_length req.hdr_cnt(content-length) eq 1'
    assert_absent "$haproxy" '{2,28}:'
    assert_contains "$haproxy" 'http-request set-path /v1/logs'
    assert_contains "$haproxy" 'status 411'
    assert_contains "$haproxy" 'gt 1572864'
    assert_contains "$haproxy" 'status 204 hdr access-control-allow-origin https://app.example.com'
    assert_contains "$haproxy" 'http-after-response set-header Access-Control-Allow-Origin https://app.example.com if { var(txn.cors_ok) -m bool }'
    assert_contains "$haproxy" 'http-after-response set-header Vary Origin if { var(txn.cors_ok) -m bool }'
    assert_absent "$haproxy" 'http-response set-header Access-Control-Allow-Origin'
    assert_absent "$haproxy" 'http-response add-header Vary'

    assert_contains "$edge" 'max_request_body_size: 4194304'
    assert_contains "$edge" 'Now()'
    assert_contains "$edge" 'keep_keys'
    assert_contains "$edge" 'keep_matching_keys'
    assert_absent "$edge" 'flatten('
    assert_contains "$edge" 'Len(attributes) <= 64'
    assert_contains "$edge" 'set(attributes["peppy.session_token"], String(attributes["peppy.session_token"])) where IsInt(attributes["peppy.session_token"])'
    assert_contains "$edge" 'transform/report_finalize'
    assert_contains "$edge" 'delete_key(attributes, "peppy._type_ok")'
    assert_contains "$edge" "- 'attributes[\"peppy._type_ok\"] != \"1\"'"
    assert_absent "$edge" "- '^\$'"
    assert_absent "$edge" 'truncate_all'
    assert_absent "$edge" '"diagnostics.ingest_kind", "authenticated"'
    info "security invariants hold"
}

# The private server-log listener: its routes, limits, and accepted record shape.
check_server_logs_invariants() {
    local listener="$SCRIPT_DIR/haproxy-server.cfg.template"
    local overlay="$SCRIPT_DIR/otelcol-server-logs.yaml"
    local compose="$SCRIPT_DIR/docker-compose.server-logs.yml"
    local event

    assert_contains "$listener" 'bind 0.0.0.0:4320 ssl crt /usr/local/etc/haproxy/tls/server.pem ca-file /usr/local/etc/haproxy/tls/clients.pem verify required'
    assert_contains "$listener" 'ssl_c_s_dn(cn) -m str replica-a'
    assert_contains "$listener" 'ssl_c_s_dn(cn) -m str replica-b'
    assert_contains "$listener" 'use_backend edge_server_logs_replica_a if replica_a_cn'
    assert_contains "$listener" 'use_backend edge_server_logs_replica_b if replica_b_cn'
    assert_contains "$listener" 'server edge_server_logs_replica_a otelcol-edge:4331'
    assert_contains "$listener" 'server edge_server_logs_replica_b otelcol-edge:4332'
    assert_contains "$listener" 'http-request return status 403 content-type text/plain string "forbidden\n" unless replica_a_cn or replica_b_cn'
    assert_contains "$listener" 'http-request return status 404 content-type text/plain string "not found\n" unless is_logs_path'
    assert_contains "$listener" 'gt 262144'
    assert_contains "$listener" 'sc0_http_req_rate gt 60'
    assert_contains "$listener" 'acl is_traces_path url -m str /v1/traces'
    assert_contains "$listener" 'acl is_metrics_path url -m str /v1/metrics'
    assert_contains "$listener" 'sc1_http_req_rate gt 90'
    assert_contains "$listener" 'sc2_http_req_rate gt 30'
    assert_contains "$listener" 'maxconn 16'
    assert_contains "$listener" 'ssl-min-ver TLSv1.2'
    assert_absent "$listener" 'bind 0.0.0.0:4320 ssl crt /usr/local/etc/haproxy/tls/server.pem ca-file /usr/local/etc/haproxy/tls/clients.pem verify optional'
    assert_absent "$listener" 'otelcol-edge:4318'
    assert_absent "$listener" 'otelcol-edge:4319'

    assert_contains "$overlay" 'endpoint: 0.0.0.0:4331'
    assert_contains "$overlay" 'endpoint: 0.0.0.0:4332'
    assert_contains "$overlay" 'value: replica-a'
    assert_contains "$overlay" 'value: replica-b'
    assert_contains "$overlay" 'value: hosted-server'
    assert_contains "$overlay" 'action: upsert'
    assert_contains "$overlay" 'transform/server_logs_sanitize, resource/server_logs_replica_a'
    assert_contains "$overlay" 'transform/server_logs_sanitize, resource/server_logs_replica_b'
    assert_contains "$overlay" 'Len(attributes) != 1'
    assert_contains "$overlay" 'UnixNano(time) < UnixNano(Now()) - 900000000000'
    assert_contains "$overlay" 'UnixNano(time) > UnixNano(Now()) + 60000000000'
    assert_contains "$overlay" 'keep_keys(resource.attributes'
    assert_contains "$overlay" 'set(body, "")'
    assert_contains "$overlay" 'set(instrumentation_scope.name, "peppy.server_logs")'
    for event in service.started wake.delivery_failed database.failed mcp.sync_failed mcp.webhook_failed server.wake_failed hosted.scheduler_failed; do
        assert_contains "$overlay" "$event"
    done
    assert_absent "$overlay" 'flatten('
    assert_absent "$overlay" 'ingest_kind", "report"'
    assert_absent "$overlay" 'ingest_kind", "authenticated"'
    # The merged service must still load the public OIDC extension.
    assert_absent "$overlay" 'authenticator: oidc'

    # shellcheck disable=SC2016 # the needle is literal compose text, not an expansion
    assert_contains "$compose" '"${SERVER_LOGS_BIND_IP:-127.0.0.1}:${SERVER_LOGS_PORT:-4320}:4320"'
    assert_contains "$compose" '"/usr/local/etc/haproxy/haproxy.cfg", "-f", "/usr/local/etc/haproxy/server-logs.cfg"'
    assert_contains "$compose" '--config", "/etc/otelcol-contrib/server-logs.yaml"'
    # The hop token is required, never defaulted, and reaches both HAProxy and the edge.
    assert_contains "$compose" 'SERVER_LOGS_HOP_TOKEN:?'
    assert_contains "$listener" 'SERVER_LOGS_HOP_TOKEN'
    assert_contains "$overlay" 'SERVER_LOGS_HOP_TOKEN'
    assert_absent "$compose" 'mem_limit:'
    assert_contains "$SCRIPT_DIR/.env.example" 'SERVER_LOGS_BIND_IP=127.0.0.1'
    info "server-log listener invariants hold"
}

# signoz-collector has no validate subcommand: it starts immediately and exits on a
# config error. Start it detached and inspect its fatal line. A failure to reach
# ClickHouse (no clickhouse host on this machine: 'lookup clickhouse') is expected and is
# not a config error. --dns-search . stops a host search domain from resolving the bare name.
check_signoz_collector_config() {
    local name="signoz-validate-$$"
    docker run -d --name "$name" --dns-search . -v "$SCRIPT_DIR:/cfg:ro" \
        "$SIGNOZ_COLLECTOR_IMAGE" --config /cfg/otelcol-signoz.yaml >/dev/null
    sleep 15
    local logs
    logs="$(docker logs "$name" 2>&1 || true)"
    docker rm -f "$name" >/dev/null 2>&1 || true

    if grep -q '"level":"fatal"' <<<"$logs" && ! grep -q 'lookup clickhouse' <<<"$logs"; then
        echo "$logs" | grep '"level":"fatal"' >&2
        fail "otelcol-signoz.yaml failed to load"
    fi
    grep -q 'Starting collector service' <<<"$logs" \
        || fail "signoz-collector did not reach startup; logs: $logs"
    info "signoz-collector config loads (ClickHouse connection expected to fail without a clickhouse host)"
}

# The SigNoz query service reads its ClickHouse DSN from this variable in v0.76.2.
check_signoz_query_dsn() {
    docker run --rm --entrypoint sh "$SIGNOZ_IMAGE" \
        -c 'grep -a -q SIGNOZ_TELEMETRYSTORE_CLICKHOUSE_DSN /root/signoz' \
        || fail "$SIGNOZ_IMAGE does not read SIGNOZ_TELEMETRYSTORE_CLICKHOUSE_DSN"
    info "$SIGNOZ_IMAGE reads SIGNOZ_TELEMETRYSTORE_CLICKHOUSE_DSN"
}

# --- Runtime regression suite -------------------------------------------------------
# Every container and the network carry this run's prefix, so stale or parallel runs
# never collide. Files are copied in with docker cp, because bind mounts from the
# temp directory are not reliably shared with the Docker Desktop VM.

runtime_name() { echo "$RUNTIME_PREFIX-$1"; }

copy_and_start() {
    local name="$1" src="$2" dest="$3"
    docker cp "$src" "$name:$dest" >/dev/null
    docker start "$name" >/dev/null
}

# Status code of a request made from inside the client container.
client_status() {
    docker exec "$(runtime_name client)" curl -s -o /dev/null -w '%{http_code}' "$@" 2>/dev/null || true
}

# Response headers of a request made from inside the client container.
client_headers() {
    # A limited request may be closed before its body is sent; the headers are still wanted.
    docker exec "$(runtime_name client)" curl -s -D - -o /dev/null "$@" 2>/dev/null | tr -d '\r' || true
}

# Source address the probe backend logged for the request that carries this marker.
probe_source() {
    docker logs "$(runtime_name haproxy-probe)" 2>&1 | grep -F -- "$1" | tail -1 | awk '{print $1}' \
        | sed -E 's/:[0-9]+$//' || true
}

expect_status() {
    local want="$1" desc="$2"
    shift 2
    local got
    got="$(client_status "$@")"
    [[ "$got" == "$want" ]] || fail "$desc: expected HTTP $want, got $got"
    info "$desc -> $want"
}

expect_header() {
    local desc="$1" pattern="$2"
    shift 2
    local headers
    headers="$(client_headers "$@")"
    grep -qiE -- "$pattern" <<<"$headers" \
        || fail "$desc: no header matched /$pattern/; response headers were: $headers"
    info "$desc"
}

expect_no_header() {
    local desc="$1" pattern="$2"
    shift 2
    local headers
    headers="$(client_headers "$@")"
    if grep -qiE -- "$pattern" <<<"$headers"; then
        fail "$desc: unexpected header matched /$pattern/; response headers were: $headers"
    fi
    info "$desc"
}

# True when a response header block carries an exact "origin" token in a Vary header. Each
# comma-separated token is trimmed and compared case-insensitively, so "NotOrigin" never matches.
vary_has_origin() {
    sed -n 's/^[Vv][Aa][Rr][Yy]:[[:space:]]*//p' <<<"$1" | tr -d '\r' | tr ',' '\n' \
        | sed 's/^[[:space:]]*//; s/[[:space:]]*$//' | tr '[:upper:]' '[:lower:]' | grep -x 'origin' >/dev/null
}

# Status, Access-Control-Allow-Origin, and Vary from one request made inside the client container.
# All three must hold together for a POST answer HAProxy generates.
expect_cors_answer() {
    local desc="$1" want="$2"
    shift 2
    local out status headers
    out="$(docker exec "$(runtime_name client)" curl -s -D - -o /dev/null -w '\nSTATUS:%{http_code}' "$@" 2>/dev/null | tr -d '\r' || true)"
    status="$(sed -n 's/^STATUS://p' <<<"$out")"
    headers="$(grep -v '^STATUS:' <<<"$out" || true)"
    [[ "$status" == "$want" ]] || fail "$desc: expected HTTP $want, got ${status:-none}; headers were: $headers"
    grep -qixF "access-control-allow-origin: $CORS_ALLOWED_ORIGIN" <<<"$headers" \
        || fail "$desc: Access-Control-Allow-Origin: $CORS_ALLOWED_ORIGIN missing; headers were: $headers"
    vary_has_origin "$headers" \
        || fail "$desc: Vary: Origin missing; headers were: $headers"
    info "$desc -> $want"
}

# Status code of a hand-built HTTP/1.1 request, sent over a raw socket from the client container
# by /tmp/rawhttp.py. Argument: a case name from that script.
raw_status() {
    docker exec -e DIAGNOSTICS_HOST="$DIAGNOSTICS_HOST" "$(runtime_name client)" \
        python3 /tmp/rawhttp.py "$1" haproxy 8080 2>/dev/null || echo none
}

# Asserts the raw-socket status against an anchored extended regular expression.
expect_raw_status() {
    local pattern="$1" desc="$2" case_name="$3" got
    got="$(raw_status "$case_name")"
    [[ "$got" =~ $pattern ]] || fail "$desc: expected HTTP matching $pattern, got $got"
    info "$desc -> $got"
}

wait_for_status() {
    local desc="$1" want="$2"
    shift 2
    local got i
    for i in $(seq 1 60); do
        got="$("$@")"
        [[ "$got" == "$want" ]] && { info "$desc ready"; return 0; }
        sleep 1
    done
    fail "$desc did not become ready (last status: ${got:-none})"
}

sink_logs() { docker logs "$(runtime_name sink)" 2>&1 || true; }

write_runtime_files() {
    cat > "$WORK_DIR/sink.yaml" <<'YAML'
# Stand-in for signoz-otel-collector: accepts OTLP and prints each batch to stdout.
receivers:
  otlp:
    protocols:
      grpc:
        endpoint: 0.0.0.0:4317
      http:
        endpoint: 0.0.0.0:4318
exporters:
  file:
    path: /dev/stdout
service:
  pipelines:
    logs:
      receivers: [otlp]
      exporters: [file]
YAML

    # Echo backend: records every request it receives, and serves the record at /__log.
    cat > "$WORK_DIR/echo.js" <<'JS'
const http = require('http');
const seen = [];
http.createServer((req, res) => {
  const chunks = [];
  req.on('data', (chunk) => chunks.push(chunk));
  req.on('end', () => {
    if (req.url === '/__log') {
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify(seen));
      return;
    }
    seen.push({ method: req.method, url: req.url, headers: req.headers, bytes: Buffer.concat(chunks).length });
    res.end('ok');
  });
}).listen(8080);
JS

    # Concurrent report POSTs. Each one advertises a full-size body and sends it 300 ms late, so
    # every byte reservation is decided from the headers alone. The body is valid JSON padded with
    # whitespace, so an admitted request gets a real 2xx from otelcol-edge. Prints a status
    # histogram; a transport error is counted under "error".
    cat > "$WORK_DIR/burst.js" <<'JS'
const http = require('http');
const host = process.env.DIAGNOSTICS_HOST;
const count = Number(process.env.BURST_COUNT);
const length = Number(process.env.BURST_LENGTH);
const pauseMs = Number(process.env.BURST_PAUSE_MS);
const body = Buffer.alloc(length, 0x20);
body.write('{"resourceLogs":[]}', 0);

function one() {
  return new Promise((resolve) => {
    let status = 'error';
    const req = http.request({
      host: 'haproxy', port: 8080, path: '/report/v1/logs', method: 'POST',
      headers: { host, 'content-type': 'application/json', 'content-length': length },
    }, (res) => {
      status = String(res.statusCode);
      res.resume();
      res.on('end', () => resolve(status));
    });
    req.on('error', () => resolve(status));
    req.write(body.subarray(0, 1024));
    setTimeout(() => req.end(body.subarray(1024)), pauseMs);
  });
}

Promise.all(Array.from({ length: count }, one)).then((codes) => {
  const tally = {};
  for (const code of codes) tally[code] = (tally[code] || 0) + 1;
  console.log(JSON.stringify(tally));
});
JS

    # Sends one hand-built HTTP/1.1 POST over a raw TCP socket and prints its status code. HTTP
    # client libraries rewrite or merge framing headers, so these bytes reach HAProxy as written.
    cat > "$WORK_DIR/rawhttp.py" <<'PY'
# Usage: rawhttp.py CASE HOST PORT. The Host header comes from DIAGNOSTICS_HOST.
import os, socket, sys

CASES = {
    "missing": ([], b""),
    "chunked": (["Transfer-Encoding: chunked"], b"2\r\n{}\r\n0\r\n\r\n"),
    "malformed": (["Content-Length: abc"], b"{}"),
    "negative": (["Content-Length: -5"], b"{}"),
    "conflicting": (["Content-Length: 4", "Content-Length: 8"], b"{}"),
    "identical": (["Content-Length: 2", "Content-Length: 2"], b"{}"),
}

case_name, host, port = sys.argv[1], sys.argv[2], int(sys.argv[3])
headers, body = CASES[case_name]
lines = [
    "POST /report/v1/logs HTTP/1.1",
    f"Host: {os.environ['DIAGNOSTICS_HOST']}",
    "Content-Type: application/json",
    *headers,
    "Connection: close",
    "",
    "",
]
request = "\r\n".join(lines).encode("ascii") + body

received = []
with socket.create_connection((host, port), timeout=5) as sock:
    try:
        sock.sendall(request)
        while True:
            part = sock.recv(4096)
            if not part:
                break
            received.append(part)
    except OSError:
        pass

status_fields = b"".join(received).split(b"\r\n", 1)[0].split(b" ")
print(status_fields[1].decode("ascii") if len(status_fields) > 1 else "none")
PY

    cat > "$WORK_DIR/payload.py" <<'PY'
# Builds the report used by the firewall checks. Each record names its case in its ID.
import json

TOKEN_74 = "s" * 74

def sv(value):
    return {"stringValue": value}

def iv(value):
    return {"intValue": str(value)}

def attr(key, value):
    return {"key": key, "value": value}

def record(report_id, body, attrs):
    return {
        "timeUnixNano": "1700000000000000000",
        "severityText": "INFO",
        "severityNumber": 9,
        "body": sv(body),
        "attributes": [attr("peppy.report_id", sv(report_id))] + attrs,
    }

good = record("PEPPY-23456789", "free text body", [
    attr("peppy.category", sv("sending")),
    attr("peppy.app_version", sv("1.2.3")),
    attr("peppy.source_commit", sv("abc123")),
    attr("peppy.native_profile", sv("release")),
    attr("peppy.session_token", sv("tok_1234")),
    attr("peppy.client_timestamp_ms", iv(1700000000000)),
    attr("peppy.estimated_wall_clock_ms", sv("1700000000000")),
    attr("peppy.event_code", iv(42)),
    attr("peppy.event_name", sv("message_sent")),
    attr("peppy.trace_seq", iv(7)),
    attr("peppy.field.count", iv(3)),
    attr("peppy.field.note", sv("hello there")),
    attr("peppy.field.long", sv("a" * 84)),
    attr("peppy.field.empty", sv("")),
    attr("peppy.not_allowed", sv("xyz")),
])
# A nested "peppy" container map: it must be stripped (never flattened into allowlisted keys).
nested = record("PEPPY-NESTED23", "nested body", [
    attr("peppy.category", sv("sending")),
    attr("peppy", {"kvlistValue": {"values": [attr("field", {"kvlistValue": {"values": [
        attr("smuggled", sv("nested-allowlist-leak"))]}})]}}),
])
# Each disallowed value type sits on its own record under peppy.field.probe, so one rejected
# type cannot hide another. Each record must be dropped.
probe_values = {
    "PEPPY-PROBEKVL": {"kvlistValue": {"values": [attr("inner", sv("probe-kvl-leak"))]}},
    "PEPPY-PROBEARR": {"arrayValue": {"values": [sv("probe-arr-leak")]}},
    "PEPPY-PROBEBYT": {"bytesValue": "c2VjcmV0LWJ5dGVzLWxlYWs="},
    "PEPPY-PROBEBOL": {"boolValue": True},
    "PEPPY-PROBEDBL": {"doubleValue": 1.5},
}
probes = [
    record(report_id, "smuggled body", [
        attr("peppy.category", sv("sending")),
        attr("peppy.field.probe", value),
    ])
    for report_id, value in probe_values.items()
]
# Desktop and Web send session_token as an integer; the edge must turn it into a string.
desktop = record("PEPPY-DESKTP23", "desktop body", [
    attr("peppy.category", sv("sending")),
    attr("peppy.session_token", iv(98765)),
    attr("peppy.field.reason", iv(4)),
    attr("peppy.field.delta", iv(-2)),
])
bad_prefix = record("OTHER-23456789", "bad prefix body", [attr("peppy.category", sv("sending"))])
long_token = record("PEPPY-ABCDEFGH", "token body", [
    attr("peppy.category", sv("sending")),
    attr("peppy.session_token", sv(TOKEN_74)),
])
plain = record("PEPPY-JKLMNPQR", "plain body", [attr("peppy.category", sv("sending"))])
bad_category = record("PEPPY-VWXYZ234", "category body", [attr("peppy.category", sv("free text category"))])

payload = {"resourceLogs": [{
    "resource": {"attributes": [
        attr("service.namespace", sv("peppy")),
        attr("service.name", sv("client")),
        attr("diagnostics.ingest_kind", sv("hosted-server")),
        attr("peppy.replica", sv("replica-a")),
        attr("deployment.environment", sv("production")),
        attr("client.platform", sv("desktop")),
        attr("service.version", sv("1.2.3")),
        attr("host.name", sv("secret-host")),
    ]},
    "scopeLogs": [{
        "scope": {"name": "client-logger", "version": "1.0", "attributes": [attr("scope.k", sv("scope-value"))]},
        "logRecords": [good, nested, desktop, bad_prefix, long_token, plain, bad_category, *probes],
    }],
}]}
print(json.dumps(payload))
PY

    cat > "$WORK_DIR/verify_report.py" <<'PY'
# Reads the stand-in collector's output and checks the report firewall's contract.
import json, sys

log_path = sys.argv[1]
TOKEN_74 = "s" * 74
ALLOWED_KEYS = {
    "peppy.report_id", "peppy.category", "peppy.app_version", "peppy.source_commit",
    "peppy.native_profile", "peppy.session_token", "peppy.client_timestamp_ms",
    "peppy.estimated_wall_clock_ms", "peppy.event_code", "peppy.event_name", "peppy.trace_seq",
}
FORBIDDEN_TEXT = [
    "free text", "hello there", "nested", "array free text", "secret-host", "scope-value",
    "xyz", "bad prefix body", "bad category", "OTHER-23456789", "PEPPY-VWXYZ234",
    "__INVALID_VALUE__", "a" * 64, TOKEN_74, TOKEN_74[:64],
    "nested-allowlist-leak", "probe-kvl-leak", "probe-arr-leak", "c2VjcmV0LWJ5dGVzLWxlYWs=",
    "peppy._type_ok", "smuggled body",
]
DROPPED_IDS = [
    "OTHER-23456789", "PEPPY-VWXYZ234", "PEPPY-PROBEKVL", "PEPPY-PROBEARR",
    "PEPPY-PROBEBYT", "PEPPY-PROBEBOL", "PEPPY-PROBEDBL",
]

raw = open(log_path, encoding="utf-8").read()
records = []
for line in raw.splitlines():
    if not line.startswith("{"):
        continue
    for rl in json.loads(line).get("resourceLogs", []):
        resource = {a["key"]: list(a["value"].values())[0] for a in rl["resource"]["attributes"]}
        for sl in rl.get("scopeLogs", []):
            for rec in sl.get("logRecords", []):
                attrs = {a["key"]: list(a["value"].values())[0] for a in rec.get("attributes", [])}
                types = {a["key"]: list(a["value"].keys())[0] for a in rec.get("attributes", [])}
                records.append({"resource": resource, "scope": sl.get("scope", {}), "rec": rec, "attrs": attrs, "types": types})

def fail(message):
    print("FAIL: " + message)
    sys.exit(1)

by_id = {r["attrs"].get("peppy.report_id"): r for r in records}

for text in FORBIDDEN_TEXT:
    if text in raw:
        fail(f"forbidden content reached the collector output: {text[:40]}")

for report_id in DROPPED_IDS:
    if report_id in by_id:
        fail(f"{report_id} should have been dropped but reached the collector")

if "PEPPY-NESTED23" not in by_id:
    fail("record with a nested peppy container was dropped entirely instead of stripped")
if by_id["PEPPY-NESTED23"]["attrs"].get("peppy.category") != "sending":
    fail("record with a nested peppy container lost its valid category")

good = by_id.get("PEPPY-23456789")
if good is None:
    fail("valid PEPPY report did not reach the collector")
if good["rec"].get("body", {}).get("stringValue", "") != "":
    fail("report body is not empty")
if good["rec"].get("severityText"):
    fail("report severity text is not cleared")
if good["scope"].get("name") != "peppy.diagnostics" or good["scope"].get("version") != "0":
    fail("instrumentation scope was not normalized")
if good["scope"].get("attributes"):
    fail("instrumentation scope attributes were not cleared")

expected_resource = {
    "service.namespace": "peppy",
    "service.name": "peppy-client-diagnostics",
    "deployment.environment": "production",
    "client.platform": "desktop",
    "diagnostics.ingest_kind": "report",
}
if good["resource"] != expected_resource:
    fail(f"resource attributes are not normalized: {good['resource']}")

for key, value in good["attrs"].items():
    if key == "peppy.field.count":
        if value != "3" or good["types"][key] != "intValue":
            fail(f"integer field {key} must stay intValue 3, got {good['types'][key]} {value!r}")
    elif key.startswith("peppy.field."):
        if not value or set(value) != {"*"}:
            fail(f"field {key} carried an unmasked value")
    elif key not in ALLOWED_KEYS:
        fail(f"attribute outside the allowlist: {key}")

expected_values = {
    "peppy.category": "sending",
    "peppy.app_version": "1.2.3",
    "peppy.source_commit": "abc123",
    "peppy.native_profile": "release",
    "peppy.session_token": "tok_1234",
    "peppy.client_timestamp_ms": "1700000000000",
    "peppy.estimated_wall_clock_ms": "1700000000000",
    "peppy.event_code": "42",
    "peppy.event_name": "message_sent",
    "peppy.trace_seq": "7",
}
for key, want in expected_values.items():
    if good["attrs"].get(key) != want:
        fail(f"{key} expected {want!r}, got {good['attrs'].get(key)!r}")

token_record = by_id.get("PEPPY-ABCDEFGH")
if token_record is None:
    fail("the record with an oversized session token should be kept with the token redacted")
if set(token_record["attrs"].get("peppy.session_token", "")) != {"*"}:
    fail("oversized session token was not redacted")

if by_id.get("PEPPY-JKLMNPQR") is None:
    fail("plain valid report did not reach the collector")

desktop_record = by_id.get("PEPPY-DESKTP23")
if desktop_record is None:
    fail("desktop-shaped report with an integer session token was dropped")
if desktop_record["attrs"].get("peppy.session_token") != "98765":
    fail(f"integer session token was not converted: {desktop_record['attrs'].get('peppy.session_token')!r}")
for key, want in {"peppy.field.reason": "4", "peppy.field.delta": "-2"}.items():
    if desktop_record["attrs"].get(key) != want:
        fail(f"{key} expected {want!r} unmasked, got {desktop_record['attrs'].get(key)!r}")
    if desktop_record["types"].get(key) != "intValue":
        fail(f"{key} must stay intValue in the sink output, got {desktop_record['types'].get(key)!r}")

print(f"report firewall OK: {len(records)} records, good record intact")
PY
}

run_runtime_suite() {
    local net="$RUNTIME_PREFIX-net"
    local sink edge echo_backend client haproxy probe
    sink="$(runtime_name sink)"
    edge="$(runtime_name edge)"
    echo_backend="$(runtime_name echo)"
    client="$(runtime_name client)"
    haproxy="$(runtime_name haproxy)"
    probe="$(runtime_name haproxy-probe)"

    write_runtime_files
    sed -e 's/otelcol-edge:4318/echo-backend:8080/' -e 's/otelcol-edge:4319/echo-backend:8080/' \
        "$WORK_DIR/haproxy.cfg" > "$WORK_DIR/haproxy-probe.cfg"
    grep -q 'echo-backend:8080' "$WORK_DIR/haproxy-probe.cfg" \
        || fail "probe configuration did not redirect its backends"

    # The client network uses EDGE_PROXY_CIDR, so the test client is a trusted edge proxy.
    docker network create --subnet "$EDGE_PROXY_CIDR" "$net" >/dev/null

    docker create --name "$sink" --network "$net" --network-alias signoz-otel-collector \
        "$OTELCOL_CONTRIB_IMAGE" --config /etc/otelcol-contrib/sink.yaml >/dev/null
    copy_and_start "$sink" "$WORK_DIR/sink.yaml" /etc/otelcol-contrib/sink.yaml

    docker create --name "$edge" --network "$net" --network-alias otelcol-edge --env-file "$ENV_FILE" \
        "$OTELCOL_CONTRIB_IMAGE" --config /etc/otelcol-contrib/config.yaml >/dev/null
    copy_and_start "$edge" "$SCRIPT_DIR/otelcol-edge.yaml" /etc/otelcol-contrib/config.yaml

    docker create --name "$echo_backend" --network "$net" --network-alias echo-backend \
        "$NODE_IMAGE" node /tmp/echo.js >/dev/null
    copy_and_start "$echo_backend" "$WORK_DIR/echo.js" /tmp/echo.js

    docker run -d --name "$client" --network "$net" "$NODE_IMAGE" sleep 3600 >/dev/null

    docker create --name "$haproxy" --network "$net" --network-alias haproxy "$HAPROXY_IMAGE" >/dev/null
    copy_and_start "$haproxy" "$WORK_DIR/haproxy.cfg" /usr/local/etc/haproxy/haproxy.cfg

    docker create --name "$probe" --network "$net" --network-alias haproxy-probe "$HAPROXY_IMAGE" >/dev/null
    copy_and_start "$probe" "$WORK_DIR/haproxy-probe.cfg" /usr/local/etc/haproxy/haproxy.cfg

    # A second network outside EDGE_PROXY_CIDR: its client is an untrusted source. The probe is
    # reachable there under the same alias.
    local net2="$RUNTIME_PREFIX-net2" untrusted
    untrusted="$(runtime_name untrusted)"
    docker network create "$net2" >/dev/null
    docker network connect --alias haproxy-probe "$net2" "$probe"
    docker run -d --name "$untrusted" --network "$net2" "$NODE_IMAGE" sleep 3600 >/dev/null

    docker cp "$WORK_DIR/burst.js" "$client:/tmp/burst.js" >/dev/null
    docker cp "$WORK_DIR/rawhttp.py" "$client:/tmp/rawhttp.py" >/dev/null

    local host="Host: $DIAGNOSTICS_HOST"
    local sample_grant budget_grant token budget_token
    printf -v sample_grant 'a%.0s' {1..32}
    printf -v budget_grant 'b%.0s' {1..32}
    token="Authorization: Bearer $sample_grant"
    local base="http://haproxy:8080"
    local probe_base="http://haproxy-probe:8080"
    local client_ip
    client_ip="$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$client")"
    info "waiting for runtime services"
    wait_for_status "otelcol-edge health" 200 client_status http://otelcol-edge:13133/
    wait_for_status "echo backend" 200 client_status "http://echo-backend:8080/__log"
    wait_for_status "HAProxy with the edge" 200 client_status -H "$host" -H "Content-Type: application/json" \
        --data-binary '{"resourceLogs":[]}' "$base/report/v1/logs"
    wait_for_status "HAProxy probe" 200 client_status -H "$host" -H "$token" \
        --data-binary '{}' "$probe_base/v1/logs"

    # --- Routing and CORS ---------------------------------------------------------
    expect_status 421 "wrong Host header" -H "Host: other.example.net" "$base/v1/logs"
    expect_status 404 "unknown path" -H "$host" "$base/unknown"
    expect_status 204 "CORS preflight for the configured origin" -X OPTIONS -H "$host" \
        -H "Origin: https://app.example.com" -H "Access-Control-Request-Method: POST" "$base/v1/logs"
    expect_header "CORS preflight answers the allowed origin" \
        '^access-control-allow-origin: https://app.example.com' \
        -X OPTIONS -H "$host" -H "Origin: https://app.example.com" "$base/report/v1/logs"
    expect_header "CORS preflight advertises POST and caches for a day" \
        '^access-control-allow-methods: POST, OPTIONS' \
        -X OPTIONS -H "$host" -H "Origin: https://app.example.com" "$base/v1/logs"
    expect_status 204 "CORS preflight for the report path" -X OPTIONS -H "$host" \
        -H "Origin: https://app.example.com" "$base/report/v1/logs"
    expect_status 403 "CORS preflight from another origin" -X OPTIONS -H "$host" \
        -H "Origin: https://evil.example.net" "$base/v1/logs"
    expect_status 403 "CORS preflight without an origin" -X OPTIONS -H "$host" "$base/v1/logs"

    # --- Authentication and body framing -----------------------------------------
    expect_status 401 "authenticated route without credentials" -H "$host" \
        -H "Content-Type: application/json" --data-binary '{}' "$base/v1/logs"
    expect_status 401 "duplicate Authorization headers" -H "$host" -H "$token" -H "$token" \
        --data-binary '{}' "$base/v1/logs"
    expect_status 401 "non-Bearer Authorization scheme" -H "$host" \
        -H "Authorization: Basic $sample_grant" --data-binary '{}' "$base/v1/logs"
    docker exec "$client" sh -c 'head -c 1572865 /dev/zero > /tmp/over.bin'
    expect_status 413 "report above 1.5 MiB refused" -H "$host" \
        --data-binary @/tmp/over.bin "$base/report/v1/logs"

    # --- Content-Length framing over raw sockets ---------------------------------
    # Parser errors (400) come before any rule runs. Missing Content-Length and chunked bodies
    # are refused by the 411 rules. Identical duplicates collapse to one length and are admitted.
    expect_raw_status '^411$' "missing Content-Length refused" missing
    expect_raw_status '^411$' "Transfer-Encoding: chunked refused" chunked
    expect_raw_status '^400$' "malformed Content-Length (abc) refused by the parser" malformed
    expect_raw_status '^400$' "negative Content-Length (-5) refused by the parser" negative
    expect_raw_status '^400$' "conflicting duplicate Content-Length refused by the parser" conflicting
    expect_raw_status '^2[0-9]{2}$' "identical duplicate Content-Length (2, 2-byte body) admitted" identical

    # --- CORS on every HAProxy-generated POST answer -------------------------------
    # Each answer must carry its status, Access-Control-Allow-Origin, and Vary: Origin together.
    local allowed_origin="Origin: $CORS_ALLOWED_ORIGIN"
    expect_cors_answer "401 answer" 401 \
        -X POST -H "$host" -H "$allowed_origin" --data-binary '{}' "$base/v1/logs"
    expect_cors_answer "411 answer" 411 \
        -X POST -H "$host" -H "$allowed_origin" -H "Transfer-Encoding: chunked" \
        --data-binary '{}' "$base/report/v1/logs"
    expect_cors_answer "413 answer" 413 \
        -X POST -H "$host" -H "$allowed_origin" --data-binary @/tmp/over.bin "$base/report/v1/logs"
    # An 11-digit Content-Length is oversized, not malformed: it must get 413, never 411.
    expect_cors_answer "413 answer for Content-Length 10000000000" 413 \
        -X POST -H "$host" -H "$allowed_origin" -H "Content-Length: 10000000000" "$base/report/v1/logs"
    expect_no_header "401 answer omits CORS for an unlisted origin" '^access-control-allow-origin:' \
        -X POST -H "$host" -H "Origin: https://evil.example.net" --data-binary '{}' "$base/v1/logs"
    expect_no_header "421 answer omits CORS" '^access-control-allow-origin:' \
        -X POST -H "Host: other.example.net" -H "$allowed_origin" --data-binary '{}' "$base/v1/logs"

    # --- Report firewall end to end -----------------------------------------------
    info "posting the report payload through HAProxy and otelcol-edge"
    docker exec -i "$client" sh -c 'cat > /tmp/payload.json' < <(python3 "$WORK_DIR/payload.py") \
        || fail "could not stage the report payload"
    expect_header "report POST answers the configured CORS origin" \
        '^access-control-allow-origin: https://app.example.com' \
        -H "$host" -H "Origin: https://app.example.com" -H "Content-Type: application/json" \
        --data-binary @/tmp/payload.json "$base/report/v1/logs"
    local i
    for i in $(seq 1 40); do
        sink_logs | grep -q 'PEPPY-JKLMNPQR' && break
        sleep 1
    done
    sink_logs > "$WORK_DIR/sink.log"
    python3 "$WORK_DIR/verify_report.py" "$WORK_DIR/sink.log" || fail "report firewall contract violated"

    # --- Concurrent prospective reservation at the global report cap --------------
    # 60 reports of 1.5 MiB arrive together. Only 42 fit under 64 MiB (42 x 1572864 bytes plus the
    # small reports above), so exactly 42 must be admitted and the other 18 must get 429. Only a
    # real 2xx counts as admitted; a transport error ("error") fails the total.
    local tally
    tally="$(docker exec -e DIAGNOSTICS_HOST="$DIAGNOSTICS_HOST" -e BURST_COUNT=60 \
        -e BURST_LENGTH=1572864 -e BURST_PAUSE_MS=300 "$client" node /tmp/burst.js)"
    python3 - "$tally" <<'PY' || fail "concurrent report reservations were not capped at 42 admitted: $tally"
import json, re, sys
tally = json.loads(sys.argv[1])
limited = tally.get("429", 0)
admitted_2xx = sum(count for code, count in tally.items() if re.fullmatch(r"2[0-9]{2}", code))
if admitted_2xx != 42 or limited != 18 or admitted_2xx + limited != 60:
    raise SystemExit(1)
PY
    info "concurrent report reservations: 42 admitted with 2xx, 18 answered 429 before their bodies arrived"

    # --- Client IP and header stripping (probe backend shows what is forwarded) -----
    local marker
    marker="probe=ip-valid"
    client_status -H "$host" -H "X-Real-IP: 198.51.100.7" --data-binary '{}' "$probe_base/v1/logs?$marker" >/dev/null
    docker logs "$probe" 2>&1 | grep -F "$marker" | tail -1 | awk '{print $1}' | grep -q '^198\.51\.100\.7:' \
        || fail "a valid X-Real-IP from the edge proxy was not used as the client address"
    info "valid X-Real-IP from the edge proxy is used as the client address"

    marker="probe=ip-junk"
    client_status -H "$host" -H "X-Real-IP: 203.0.113.5junk" --data-binary '{}' "$probe_base/v1/logs?$marker" >/dev/null
    docker logs "$probe" 2>&1 | grep -F "$marker" | tail -1 | awk '{print $1}' | grep -q "^$client_ip:" \
        || fail "malformed X-Real-IP changed the client address"
    info "malformed X-Real-IP is ignored"

    # Complete IPv4, IPv6, and IPv4-mapped IPv6 literals are used from the trusted edge. Each case
    # lists the addresses HAProxy may log for it: the mapped form may be shown as IPv4 or as ::ffff:.
    local pair ip_case accepted got n=0
    for pair in \
        "203.0.113.9|203.0.113.9" \
        "2001:db8::42|2001:db8::42" \
        "::ffff:203.0.113.7|203.0.113.7 ::ffff:203.0.113.7" \
        "0000:0000:0000:0000:0000:ffff:203.0.113.7|203.0.113.7 ::ffff:203.0.113.7" \
        "::203.0.113.7|203.0.113.7 ::203.0.113.7"; do
        ip_case="${pair%%|*}"
        accepted="${pair#*|}"
        n=$((n + 1))
        marker="probe=ip-ok-$n"
        client_status -H "$host" -H "X-Real-IP: $ip_case" --data-binary '{}' "$probe_base/v1/logs?$marker" >/dev/null
        got="$(probe_source "$marker")"
        [[ " $accepted " == *" $got "* ]] \
            || fail "trusted X-Real-IP '$ip_case' was not used as the client address (logged '$got')"
    done
    info "trusted X-Real-IP works for IPv4, IPv6, and fully written IPv4-mapped IPv6"

    # Anything other than a complete literal is ignored: a port, a CIDR suffix, brackets, and a
    # zone ID.
    n=0
    for ip_case in "203.0.113.9:8080" "203.0.113.0/24" "[2001:db8::1]" "fe80::1%eth0"; do
        n=$((n + 1))
        marker="probe=ip-bad-$n"
        client_status -H "$host" -H "X-Real-IP: $ip_case" --data-binary '{}' "$probe_base/v1/logs?$marker" >/dev/null
        [[ "$(probe_source "$marker")" == "$client_ip" ]] \
            || fail "malformed X-Real-IP '$ip_case' changed the client address"
    done
    info "X-Real-IP with a port, CIDR suffix, brackets, or zone ID is ignored"

    # The same valid header from an untrusted source (outside EDGE_PROXY_CIDR) is ignored.
    local untrusted_ip
    untrusted_ip="$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$untrusted")"
    docker exec "$untrusted" curl -s -o /dev/null -H "$host" -H "X-Real-IP: 198.51.100.7" \
        --data-binary '{}' "http://haproxy-probe:8080/v1/logs?probe=ip-untrusted" >/dev/null 2>&1 || true
    [[ "$(probe_source "probe=ip-untrusted")" == "$untrusted_ip" ]] \
        || fail "X-Real-IP from an untrusted source was used as the client address"
    info "X-Real-IP from an untrusted source is ignored"

    client_status -H "$host" -H "X-Real-IP: 198.51.100.7" -H "Cookie: session=secret" \
        -H "X-Forwarded-For: 192.0.2.9" -H "Forwarded: for=192.0.2.9" \
        -H "$token" \
        --data-binary '{}' "$probe_base/report/v1/logs?probe=strip" >/dev/null
    docker exec "$client" curl -s http://echo-backend:8080/__log > "$WORK_DIR/echo-log.json"
    python3 - "$WORK_DIR/echo-log.json" <<'PY' || fail "the report backend received client identity headers"
import json, sys
seen = json.load(open(sys.argv[1]))
last = [entry for entry in seen if "probe=strip" in entry["url"]][-1]
for header in ("x-real-ip", "forwarded", "cookie", "x-forwarded-for", "authorization"):
    if header in last["headers"]:
        raise SystemExit(1)
PY
    info "report backend receives no Forwarded, X-Real-IP, Cookie, X-Forwarded-For, or Authorization"

    client_status -H "$host" -H "$token" -H "X-Real-IP: 198.51.100.7" -H "Forwarded: for=192.0.2.1" \
        --data-binary '{}' "$probe_base/v1/logs?probe=auth-pass" >/dev/null
    docker exec "$client" curl -s http://echo-backend:8080/__log > "$WORK_DIR/echo-log.json"
    python3 - "$WORK_DIR/echo-log.json" <<'PY' || fail "the authenticated backend did not receive the grant, or received forwarding headers"
import json, sys
seen = json.load(open(sys.argv[1]))
last = [entry for entry in seen if "probe=auth-pass" in entry["url"]][-1]
if "authorization" not in last["headers"]:
    raise SystemExit(1)
for header in ("x-real-ip", "forwarded"):
    if header in last["headers"]:
        raise SystemExit(1)
PY
    info "authenticated backend receives the grant and no Forwarded or X-Real-IP"

    # --- Byte budgets (probe backend; a fresh token and report bucket per run) -----
    docker exec "$client" sh -c 'head -c 1572864 /dev/zero > /tmp/body.bin'
    local codes first
    budget_token="Authorization: Bearer $budget_grant"
    codes="$(docker exec "$client" sh -c "for i in \$(seq 1 90); do curl -s -o /dev/null -w '%{http_code}\n' -H '$host' -H '$budget_token' --data-binary @/tmp/body.bin '$probe_base/v1/logs'; done")"
    first="$(grep -n '^429$' <<<"$codes" | head -1 | cut -d: -f1 || true)"
    [[ "$first" == "86" ]] || fail "authenticated byte budget: first 429 at request ${first:-none}, expected 86"
    info "authenticated byte budget is prospective (first 429 at request 86)"

    codes="$(docker exec "$client" sh -c "for i in \$(seq 1 50); do curl -s -o /dev/null -w '%{http_code}\n' -H '$host' --data-binary @/tmp/body.bin '$probe_base/report/v1/logs'; done")"
    first="$(grep -n '^429$' <<<"$codes" | head -1 | cut -d: -f1 || true)"
    [[ "$first" == "43" ]] || fail "report byte budget: first 429 at request ${first:-none}, expected 43"
    info "report byte budget is prospective (first 429 at request 43)"

    # The grant's budget is exhausted now: its next POST is an early HAProxy 429 and must carry CORS.
    expect_cors_answer "429 answer" 429 \
        -X POST -H "$host" -H "$allowed_origin" -H "$budget_token" \
        --data-binary @/tmp/body.bin "$probe_base/v1/logs"
}

# --- Private server-log listener suite -----------------------------------------------
# The real merged configurations: haproxy.cfg (rendered) plus haproxy-server.cfg.template, and
# otelcol-edge.yaml plus otelcol-server-logs.yaml. Certificates and payloads are generated per run
# (tests/server-logs/fixtures.py); the edge forwards to a stand-in SigNoz collector that prints what
# it stores. Every container and the network carry this run's prefix.

sl_container() { runtime_name "sl-$1"; }

# HTTP status of one request to the private listener. The first argument is the client identity
# ("none" presents no certificate); the URL is the last argument. A failed handshake prints 000.
sl_status() {
    local identity="$1" client
    shift
    client="$(sl_container client)"
    if [[ "$identity" == none ]]; then
        docker exec "$client" curl -s --max-time 10 -o /dev/null -w '%{http_code}' \
            --cacert /tmp/sl-kit/server-ca.pem "$@" 2>/dev/null || true
    else
        docker exec "$client" curl -s --max-time 10 -o /dev/null -w '%{http_code}' \
            --cacert /tmp/sl-kit/server-ca.pem --cert "/tmp/sl-kit/$identity.pem" \
            --key "/tmp/sl-kit/$identity.key" "$@" 2>/dev/null || true
    fi
}

# POSTs a payload file from the client container to the approved route with an explicit
# Content-Type. Extra curl arguments come before the URL and must not repeat that header.
sl_post_as() {
    local identity="$1" content_type="$2" file="$3"
    shift 3
    sl_status "$identity" -X POST -H "Content-Type: $content_type" \
        --data-binary "@/tmp/sl-payload/$file" "$@" "$SERVER_LOGS_URL"
}

# JSON is the approved content type for every other request.
sl_post() {
    local identity="$1" file="$2"
    shift 2
    sl_post_as "$identity" application/json "$file" "$@"
}

# Asserts the status of one request to the private listener, sent with a named identity.
expect_sl_post() {
    local desc="$1" want="$2" identity="$3" file="$4"
    shift 4
    local got
    got="$(sl_post "$identity" "$file" "$@")"
    [[ "$got" == "$want" ]] || fail "$desc: expected HTTP $want, got $got"
    info "$desc -> $want"
}

expect_sl_status() {
    local desc="$1" want="$2"
    shift 2
    local got
    got="$(sl_status "$@")"
    [[ "$got" == "$want" ]] || fail "$desc: expected HTTP $want, got $got"
    info "$desc -> $want"
}

sl_health() {
    docker exec "$(sl_container client)" curl -s --max-time 5 -o /dev/null -w '%{http_code}' \
        http://otelcol-edge:13133/ 2>/dev/null || true
}

sl_sink_logs() { docker logs "$(sl_container sink)" 2>&1 || true; }

# Builds the synthetic fixtures and checks the merged HAProxy configuration with haproxy -c.
prepare_server_logs_fixtures() {
    SL_DIR="$WORK_DIR/server-logs"
    python3 "$SERVER_LOGS_DIR/fixtures.py" certs "$SL_DIR" \
        || fail "could not generate the synthetic listener certificates"
    python3 "$SERVER_LOGS_DIR/fixtures.py" payloads "$SL_DIR/payload" \
        || fail "could not generate the synthetic OTLP payloads"
}

check_server_logs_haproxy_config() {
    local check
    check="$(sl_container check)"
    docker create --name "$check" --add-host otelcol-edge:127.0.0.1 -e SERVER_LOGS_HOP_TOKEN \
        --entrypoint haproxy "$HAPROXY_IMAGE" -c \
        -f /usr/local/etc/haproxy/haproxy.cfg -f /usr/local/etc/haproxy/server-logs.cfg >/dev/null
    docker cp "$WORK_DIR/haproxy.cfg" "$check:/usr/local/etc/haproxy/haproxy.cfg"
    docker cp "$SCRIPT_DIR/haproxy-server.cfg.template" "$check:/usr/local/etc/haproxy/server-logs.cfg"
    docker cp "$SL_DIR/haproxy-tls" "$check:/usr/local/etc/haproxy/tls"
    docker start -a "$check" >/dev/null 2>&1 \
        || { docker logs "$check" 2>&1 | tail -5 >&2; fail "haproxy -c rejected the merged listener configuration"; }
    docker rm -f "$check" >/dev/null 2>&1 || true
    info "merged HAProxy configuration passes haproxy -c"
}

run_server_logs_suite() {
    local net sink edge haproxy client i
    net="$RUNTIME_PREFIX-slnet"
    sink="$(sl_container sink)"
    edge="$(sl_container edge)"
    haproxy="$(sl_container haproxy)"
    client="$(sl_container client)"

    write_runtime_files
    prepare_server_logs_fixtures
    info "synthetic listener certificates generated"
    check_server_logs_haproxy_config

    docker network create "$net" >/dev/null

    docker create --name "$sink" --network "$net" --network-alias signoz-otel-collector \
        "$OTELCOL_CONTRIB_IMAGE" --config /etc/otelcol-contrib/sink.yaml >/dev/null
    copy_and_start "$sink" "$WORK_DIR/sink.yaml" /etc/otelcol-contrib/sink.yaml

    docker create --name "$edge" --network "$net" --network-alias otelcol-edge --env-file "$ENV_FILE" \
        -e SERVER_LOGS_HOP_TOKEN "$OTELCOL_CONTRIB_IMAGE" \
        --config /etc/otelcol-contrib/config.yaml --config /etc/otelcol-contrib/server-logs.yaml >/dev/null
    docker cp "$SCRIPT_DIR/otelcol-edge.yaml" "$edge:/etc/otelcol-contrib/config.yaml"
    docker cp "$SCRIPT_DIR/otelcol-server-logs.yaml" "$edge:/etc/otelcol-contrib/server-logs.yaml"
    docker start "$edge" >/dev/null

    docker create --name "$haproxy" --network "$net" --network-alias haproxy -e SERVER_LOGS_HOP_TOKEN \
        "$HAPROXY_IMAGE" \
        -f /usr/local/etc/haproxy/haproxy.cfg -f /usr/local/etc/haproxy/server-logs.cfg >/dev/null
    docker cp "$WORK_DIR/haproxy.cfg" "$haproxy:/usr/local/etc/haproxy/haproxy.cfg"
    docker cp "$SCRIPT_DIR/haproxy-server.cfg.template" "$haproxy:/usr/local/etc/haproxy/server-logs.cfg"
    docker cp "$SL_DIR/haproxy-tls" "$haproxy:/usr/local/etc/haproxy/tls"
    docker start "$haproxy" >/dev/null

    docker run -d --name "$client" --network "$net" "$NODE_IMAGE" sleep 3600 >/dev/null
    docker exec "$client" mkdir -p /tmp/sl-kit /tmp/sl-payload
    docker cp "$SL_DIR/client-kit/." "$client:/tmp/sl-kit/"
    docker cp "$SL_DIR/payload/." "$client:/tmp/sl-payload/"

    wait_for_status "otelcol-edge health" 200 sl_health
    wait_for_status "private listener with replica-a" 200 sl_post replica-a empty.json

    # --- Client identities: only the two approved CNs are routed -----------------
    expect_sl_post "approved replica-b certificate" 200 replica-b empty.json
    expect_sl_post "wrong CN from the trusted CA (replica-c) refused" 403 replica-c empty.json
    expect_sl_post "lookalike CN (replica-a.example) refused: match is exact" 403 lookalike empty.json
    expect_sl_post "approved CN from an untrusted CA refused at the handshake" 000 rogue-a empty.json
    expect_sl_post "no client certificate refused at the handshake" 000 none empty.json

    # --- Direct edge receivers: a peer on the network without the hop token is refused ----
    # The receivers are internal; HAProxy must present the token. A direct POST without it must
    # return an authentication error on both ports, not a transport failure.
    local port code
    for port in 4331 4332; do
        code="$(docker exec "$(sl_container client)" curl -s --max-time 5 -o /dev/null -w '%{http_code}' \
            -H 'Content-Type: application/json' --data-binary @/tmp/sl-payload/batch.json \
            "http://otelcol-edge:$port/v1/logs" 2>/dev/null || true)"
        [[ "$code" == 401 || "$code" == 403 ]] || fail "expected authentication refusal on port $port, got $code"
        info "direct OTLP POST without the hop token refused on port $port -> ${code:-none}"
    done

    # --- Methods, paths, framing, and content type --------------------------------
    expect_sl_status "GET on the logs path refused" 405 replica-a -X GET "$SERVER_LOGS_URL"
    for signal in traces metrics; do
        expect_sl_status "logs-only listener refuses $signal" 404 replica-a -X POST \
            -H 'Content-Type: application/json' --data-binary @/tmp/sl-payload/empty.json \
            "https://haproxy:4320/v1/$signal"
    done
    expect_sl_status "public report path not routed privately" 404 replica-a -X POST \
        -H 'Content-Type: application/json' --data-binary @/tmp/sl-payload/empty.json \
        https://haproxy:4320/report/v1/logs
    expect_sl_status "unknown logs sub-path refused" 404 replica-a -X POST \
        -H 'Content-Type: application/json' --data-binary @/tmp/sl-payload/empty.json \
        https://haproxy:4320/v1/logs/extra
    expect_sl_status "logs path with a CANARY query string refused" 404 replica-a -X POST \
        -H 'Content-Type: application/json' --data-binary @/tmp/sl-payload/empty.json \
        'https://haproxy:4320/v1/logs?CANARY-query-string'
    local text_status
    text_status="$(sl_post_as replica-a text/plain empty.json)"
    [[ "$text_status" == 415 ]] || fail "text/plain body: expected HTTP 415, got $text_status"
    info "text/plain body refused -> 415"
    expect_sl_post "unsupported Content-Encoding refused" 415 replica-a empty.json \
        -H 'Content-Encoding: br'
    expect_sl_post "chunked upload refused (Content-Length required)" 411 replica-a empty.json \
        -H 'Transfer-Encoding: chunked'
    expect_sl_post "body above 256 KiB refused" 413 replica-a oversize.bin

    # --- Accepted batches: plain, gzip, and credential canaries stripped at the edge -
    expect_sl_post "approved batch from replica-a" 200 replica-a batch.json
    expect_sl_post "approved batch from replica-b, with credential canaries that must be stripped" 200 \
        replica-b batch.json -H 'Authorization: Bearer CANARY-auth-header' -H 'Cookie: CANARY-cookie-header'
    expect_sl_post "gzip batch from replica-b" 200 replica-b gzip.bin -H 'Content-Encoding: gzip'

    # --- Edge metrics, scraped before any restart (counters reset on restart) ---------
    # The collector's metrics listen on loopback inside the edge, so the scrape shares its network
    # namespace. The container is removed by --rm.
    docker run --rm --network "container:$edge" "$NODE_IMAGE" \
        curl -s --max-time 10 http://127.0.0.1:8888/metrics > "$WORK_DIR/sl-metrics.txt" \
        || fail "could not scrape the edge metrics on loopback"
    python3 "$SERVER_LOGS_DIR/verify.py" metrics "$WORK_DIR/sl-metrics.txt" \
        || fail "edge metrics failed the drop-counter or canary check"

    # --- Outage and recovery: the edge stops, HAProxy refuses, the edge returns -----
    docker stop "$edge" >/dev/null
    # HAProxy may spend its connect timeout on the stopped backend before it marks the server down,
    # so a 000 (no answer within the client's limit) is retried. The wait is bounded.
    local down_code="" attempt
    for attempt in $(seq 1 15); do
        down_code="$(sl_post replica-a empty.json)"
        [[ "$down_code" == 503 ]] && break
        sleep 2
    done
    [[ "$down_code" == 503 ]] || fail "edge stopped: expected HTTP 503 within the bounded wait, got ${down_code:-none}"
    info "edge stopped: listener refuses with 503 (after $attempt attempt(s))"
    docker start "$edge" >/dev/null
    # Each receiver has an independent HAProxy health check.
    wait_for_status "replica-a after the edge restarts" 200 sl_post replica-a empty.json
    wait_for_status "replica-b after the edge restarts" 200 sl_post replica-b empty.json
    expect_sl_post "post-restart batch from replica-a" 200 replica-a post.json

    # --- Per-identity rate limit: replica-a is limited, replica-b is not ------------
    local first429="" code
    for i in $(seq 1 80); do
        code="$(sl_post replica-a empty.json)"
        if [[ "$code" == 429 ]]; then
            first429=$i
            break
        fi
        [[ "$code" == 200 ]] || fail "replica-a request $i: expected 200 or 429, got $code"
    done
    [[ -n "$first429" ]] || fail "replica-a was not rate limited within 80 requests"
    expect_sl_post "replica-b still admitted after replica-a is rate limited" 200 replica-b empty.json
    local public_status
    public_status="$(docker exec "$client" curl -sS --max-time 5 -o /dev/null -w '%{http_code}' \
        -H "Host: $DIAGNOSTICS_HOST" -H 'Content-Type: application/json' \
        --data-binary '{"resourceLogs":[]}' http://haproxy:8080/report/v1/logs)"
    [[ "$public_status" == 200 ]] || fail "public report route returned $public_status under private rate limiting"
    info "replica-a rate limited (first 429 at request $first429 of this loop)"

    # --- Delivered records: exactly the approved set, nothing else ------------------
    for i in $(seq 1 60); do
        sl_sink_logs > "$WORK_DIR/sl-sink.log"
        python3 "$SERVER_LOGS_DIR/verify.py" sink "$WORK_DIR/sl-sink.log" "$SL_DIR/payload/expect.json" \
            >"$WORK_DIR/sl-verify.out" 2>&1 && break
        sleep 1
    done
    cat "$WORK_DIR/sl-verify.out"
    grep -q '^approved records verified' "$WORK_DIR/sl-verify.out" \
        || fail "delivered server-log records do not match the approved set"

    # --- Storage surfaces: no canary in container logs, sink, or the scraped metrics --
    for name in edge haproxy sink; do
        docker logs "$(sl_container "$name")" > "$WORK_DIR/sl-logs-$name.txt" 2>&1 || true
    done
    python3 "$SERVER_LOGS_DIR/verify.py" canaries "$WORK_DIR/sl-logs-edge.txt" \
        "$WORK_DIR/sl-logs-haproxy.txt" "$WORK_DIR/sl-logs-sink.txt" "$WORK_DIR/sl-metrics.txt" \
        || fail "forbidden canary text reached a storage surface"

    info "server-log listener suite passed"
}

run_docker_checks() {
    info "running Docker-backed validators"

    docker compose --env-file "$ENV_FILE" -f docker-compose.yml config --quiet \
        || fail "docker compose config failed"
    docker compose --env-file "$ENV_FILE" -f docker-compose.yml -f docker-compose.server-logs.yml config --quiet \
        || fail "docker compose config failed with the server-log overlay"
    docker compose --env-file "$ENV_FILE" -f docker-compose.yml -f docker-compose.server-logs.yml \
        -f docker-compose.server-apm.yml config --quiet || fail "server APM overlay does not compose"

    # The rendered config is piped in on stdin: the temp directory is not
    # reliably shared with the Docker Desktop VM, so no bind mount is used here.
    docker run --rm -i --add-host otelcol-edge:127.0.0.1 --entrypoint sh "$HAPROXY_IMAGE" \
        -c 'cat > /tmp/haproxy.cfg && haproxy -c -f /tmp/haproxy.cfg' < "$WORK_DIR/haproxy.cfg" \
        || fail "haproxy -c rejected the rendered configuration"

    docker run --rm --env-file "$ENV_FILE" \
        -v "$SCRIPT_DIR:/cfg:ro" "$OTELCOL_CONTRIB_IMAGE" \
        validate --config=/cfg/otelcol-edge.yaml \
        || fail "otelcol-edge.yaml failed collector validation"

    docker run --rm -e SERVER_LOGS_HOP_TOKEN --env-file "$ENV_FILE" \
        -v "$SCRIPT_DIR:/cfg:ro" "$OTELCOL_CONTRIB_IMAGE" \
        validate --config=/cfg/otelcol-edge.yaml --config=/cfg/otelcol-server-logs.yaml \
        || fail "merged otelcol-edge and server-log overlay failed collector validation with the hop token"

    docker run --rm -e PEPPY_OTLP_ENDPOINT=https://logs.example.com:4320 \
        -e PEPPY_OTLP_CA_FILE=/tmp/ca.pem -e PEPPY_OTLP_CERT_FILE=/tmp/client.pem \
        -e PEPPY_OTLP_KEY_FILE=/tmp/client.key -e PEPPY_OTLP_STATE_DIR=/tmp/peppy-otelcol \
        -v "$SCRIPT_DIR:/cfg:ro" "$OTELCOL_CONTRIB_IMAGE" \
        validate --config=/cfg/otelcol-shipper.example.yaml \
        || fail "otelcol-shipper.example.yaml failed collector validation"

    check_signoz_collector_config
    check_signoz_query_dsn
    run_runtime_suite
    info "runtime regression suite passed"
    run_server_logs_suite
    bash "$SCRIPT_DIR/tests/apm/run-tests.sh" || fail "private APM regression suite failed"

    info "Docker-backed validators passed"
}

main() {
    [[ -f "$ENV_FILE" ]] || fail "missing $ENV_FILE"

    load_env
    # Synthetic, per-run hop token for the private listener (required by docker-compose.server-logs.yml).
    # Exported so compose config, the merged checks, and the runtime containers all see one value.
    SERVER_LOGS_HOP_TOKEN="$(openssl rand -hex 24)"
    export SERVER_LOGS_HOP_TOKEN
    render_haproxy
    info "haproxy.cfg.template renders"

    check_xml
    check_no_private_leaks
    check_invariants
    check_server_logs_invariants
    python3 "$SCRIPT_DIR/tests/apm/test_fixtures.py" || fail "APM fixture tests failed"
    python3 "$SCRIPT_DIR/dashboards/test_dashboard.py" || fail "APM dashboard checks failed"
    bash "$SCRIPT_DIR/tests/retention/run-tests.sh" || fail "ensure-log-retention tests failed"
    info "ensure-log-retention tests pass"

    if docker info >/dev/null 2>&1; then
        run_docker_checks
    else
        info "Docker daemon unavailable: skipped compose, haproxy, collector, and runtime validators"
    fi

    info "validate-config: OK"
}

main "$@"
