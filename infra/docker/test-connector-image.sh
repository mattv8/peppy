#!/usr/bin/env bash
# Verify core and bridge images: binaries exist, run as non-root, start with the Compose
# ownership layout, and the worker restarts with its private volumes intact.
set -euo pipefail

core_image=${1:-peppy-connector:ci}
bridge_image=${2:-$core_image}
name="peppy-connector-image-smoke-$$"
bridge_name="${name}-bridge"
state_volume="${name}-state"
bridge_state_volume="${name}-bridge-state"
control_volume="${name}-control"
socket_volume="${name}-socket"
token_volume="${name}-token"
verification_volume="${name}-verification"

cleanup() {
  docker rm -f "$name" "$bridge_name" >/dev/null 2>&1 || true
  docker volume rm -f "$state_volume" "$bridge_state_volume" "$control_volume" \
    "$socket_volume" "$token_volume" "$verification_volume" >/dev/null 2>&1 || true
  if [ -n "${plugin_work:-}" ]; then
    rm -rf "$plugin_work"
  fi
}
trap cleanup EXIT

# Container logs can echo configuration; redact anything that looks like a secret.
redacted_logs() {
  docker logs "$1" 2>&1 \
    | python3 -c 'import re, sys; sys.stdout.write(re.sub(r"([a-z0-9_.-]*(?:token|key|secret|password)[a-z0-9_.-]*[=:])\S+", r"\1[REDACTED]", sys.stdin.read(), flags=re.I))' \
    | sed -E 's/[[:alnum:]+\/_=-]{20,}/[REDACTED]/g' >&2 \
    || true
}

health_failure() {
  echo "connector worker health check did not become ready; sanitized container logs follow:" >&2
  redacted_logs "$name"
  exit 1
}

for volume in "$state_volume" "$bridge_state_volume" "$control_volume" \
  "$socket_volume" "$token_volume" "$verification_volume"; do
  docker volume create "$volume" >/dev/null
done

# The core image runs as the worker's non-root UID by default.
docker run --rm --network none --read-only --cap-drop ALL \
  --security-opt no-new-privileges:true --entrypoint /bin/sh "$core_image" -ec '
    test "$(id -u)" = 10001
    test -s /etc/ssl/certs/ca-certificates.crt
    test -x /usr/local/bin/peppy-connector
    command -v ldd >/dev/null
    command -v curl >/dev/null
    if ldd /usr/local/bin/peppy-connector | grep "not found"; then exit 1; fi
  '

docker run --rm --network none --read-only --cap-drop ALL --user 10002:10100 \
  --security-opt no-new-privileges:true --entrypoint /bin/sh "$bridge_image" -ec '
    test -x /usr/local/bin/peppy-connector-bridge
    command -v ldd >/dev/null
    if ldd /usr/local/bin/peppy-connector-bridge | grep "not found"; then exit 1; fi
  '

# Match the Compose state initializer: the same script, the same capabilities, no network.
docker run --rm --network none --read-only --cap-drop ALL --cap-add CHOWN --cap-add FOWNER \
  --security-opt no-new-privileges:true --user 0:0 \
  -v "$state_volume:/var/lib/peppy-connector" \
  -v "$bridge_state_volume:/var/lib/peppy-connector-bridge" \
  -v "$control_volume:/run/peppy-connector-control" \
  -v "$socket_volume:/run/peppy-connector/bridge" \
  -v "$token_volume:/run/peppy-connector/runtime" \
  --entrypoint /bin/sh "$core_image" -ec '
    mkdir -p /var/lib/peppy-connector /var/lib/peppy-connector-bridge /run/peppy-connector-control /run/peppy-connector/bridge /run/peppy-connector/runtime
    if [ ! -s /run/peppy-connector-control/control-token ]; then
      umask 077
      head -c 32 /dev/urandom | base64 -w0 > /run/peppy-connector-control/control-token
    fi
    chown 10001:10001 /var/lib/peppy-connector
    chmod 0700 /var/lib/peppy-connector
    chown 0:0 /run/peppy-connector-control
    chmod 0755 /run/peppy-connector-control
    chown 10001:10001 /run/peppy-connector-control/control-token
    chmod 0400 /run/peppy-connector-control/control-token
    chown 10002:10002 /var/lib/peppy-connector-bridge
    chmod 0700 /var/lib/peppy-connector-bridge
    chown 10002:10100 /run/peppy-connector/bridge
    chmod 0750 /run/peppy-connector/bridge
    chown 10001:10100 /run/peppy-connector/runtime
    chmod 0750 /run/peppy-connector/runtime
  '

# The bridge starts first, as Compose does. It must own bridge.sock under the 0750 socket dir.
docker run -d --name "$bridge_name" --network none --read-only --cap-drop ALL \
  --security-opt no-new-privileges:true --user 10002:10100 --tmpfs /tmp \
  -v "$bridge_state_volume:/var/lib/peppy-connector-bridge" \
  -v "$socket_volume:/run/peppy-connector/bridge" \
  -v "$token_volume:/run/peppy-connector/runtime:ro" \
  -e PEPPY_CONNECTOR_SOCKET_DIR=/run/peppy-connector/bridge \
  -e PEPPY_CONNECTOR_TOKEN_DIR=/run/peppy-connector/runtime \
  -e PEPPY_CONNECTOR_PEER_UID=10001 \
  -e PEPPY_CONNECTOR_STATE_DIR=/var/lib/peppy-connector-bridge \
  --entrypoint /usr/local/bin/peppy-connector-bridge "$bridge_image" >/dev/null

socket_ready=0
for _ in {1..10}; do
  if docker exec "$bridge_name" /bin/sh -c 'test -S /run/peppy-connector/bridge/bridge.sock' 2>/dev/null; then
    socket_ready=1
    break
  fi
  sleep 1
done
if [ "$socket_ready" != 1 ]; then
  echo "bridge socket did not appear; sanitized container logs follow:" >&2
  redacted_logs "$bridge_name"
  exit 1
fi
docker exec "$bridge_name" /bin/sh -ec '
  test "$(id -u)" = 10002
  test "$(stat -c %u:%g:%a /run/peppy-connector/bridge)" = 10002:10100:750
  test "$(stat -c %u:%a /run/peppy-connector/bridge/bridge.sock)" = 10002:660
'

# Start the worker with its Compose environment and mounts. It stays on --network none, so no
# outbound request is made; the health endpoint is loopback only.
docker run -d --name "$name" --network none --read-only --cap-drop ALL \
  --security-opt no-new-privileges:true --user 10001:10100 --tmpfs /tmp \
  -v "$state_volume:/var/lib/peppy-connector" \
  -v "$control_volume:/run/peppy-connector-control:ro" \
  -v "$socket_volume:/run/peppy-connector/bridge:ro" \
  -v "$token_volume:/run/peppy-connector/runtime" \
  -e PUBLIC_API_URL=https://ci-smoke.invalid \
  -e PEPPY_CONNECTOR_API_URL=http://api:8080 \
  -e PEPPY_CONNECTOR_STATE_DIR=/var/lib/peppy-connector \
  -e PEPPY_CONNECTOR_BIND_ADDR=0.0.0.0:8092 \
  -e PEPPY_CONNECTOR_WORKER_TOKEN_FILE=/run/peppy-connector-control/control-token \
  -e PEPPY_CONNECTOR_SOCKET_DIR=/run/peppy-connector/bridge \
  -e PEPPY_CONNECTOR_TOKEN_DIR=/run/peppy-connector/runtime \
  -e PEPPY_CONNECTOR_BRIDGE_UID=10002 \
  --entrypoint /usr/local/bin/peppy-connector "$core_image" >/dev/null

healthy=0
for _ in {1..10}; do
  if docker exec "$name" curl --fail --silent --show-error http://127.0.0.1:8092/healthz >/dev/null; then
    healthy=1
    break
  fi
  sleep 1
done
test "$healthy" = 1 || health_failure

docker exec "$name" /bin/sh -ec '
  test "$(id -u)" = 10001
  test -s /run/peppy-connector-control/control-token
  test "$(stat -c %u:%a /run/peppy-connector-control/control-token)" = 10001:400
  test "$(stat -c %u:%a /var/lib/peppy-connector)" = 10001:700
  test "$(stat -c %u:%a /run/peppy-connector-control)" = 0:755
  test "$(stat -c %u:%g:%a /run/peppy-connector/runtime)" = 10001:10100:750
  test "$(stat -c %s /run/peppy-connector-control/control-token)" -ge 32
'
docker exec "$bridge_name" /bin/sh -ec '
  test "$(stat -c %u:%a /var/lib/peppy-connector-bridge)" = 10002:700
'

# A restart keeps the state, the control token and the bridge's socket directory.
docker restart "$name" "$bridge_name" >/dev/null
docker exec "$name" curl --fail --silent --show-error --retry 10 --retry-connrefused --retry-delay 1 \
  http://127.0.0.1:8092/healthz >/dev/null
docker exec "$bridge_name" /bin/sh -c 'test -S /run/peppy-connector/bridge/bridge.sock'

# Plugin package smoke (spec §4, §5, §7): the bridge loads a packaged network plugin from the
# read-only plugin folder, runs it as a child process and starts a session with the worker.
repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
# Docker Desktop shares the repository tree, not every temp directory, so the work dir lives under
# the git-ignored .opencode/ scratch of the checkout.
mkdir -p "$repo_root/.opencode/tmp"
plugin_work=$(mktemp -d "$repo_root/.opencode/tmp/peppy-plugin-smoke.XXXXXX")
chmod 0755 "$plugin_work"
bridge_arch=$(docker image inspect --format '{{.Architecture}}' "$bridge_image")
case "$bridge_arch" in
  amd64 | arm64) ;;
  *)
    echo "unsupported bridge image architecture: $bridge_arch" >&2
    exit 1
    ;;
esac

# Build the fake network program for the image's platform, with CGO (SQLCipher) and -trimpath.
plugin_src="$repo_root/services/connector/bridge"
mkdir "$plugin_work/build" "$plugin_work/plugins"
chmod 0755 "$plugin_work/plugins"
docker run --rm --platform "linux/$bridge_arch" -e CGO_ENABLED=1 -e GOFLAGS=-mod=readonly \
  -v "$plugin_src:/src:ro" -v "$plugin_work/build:/out" -w /src \
  golang:1.27.4-bookworm@sha256:ce59b41415e2524ae99926fe1f37ce48ba8c194dcbd2a56a65436cdcefa2bd34 \
  go build -trimpath -buildvcs=false -o /out/peppy-network-fake ./cmd/peppy-network-fake
test -s "$plugin_work/build/peppy-network-fake"

# Package the program as server/ inside a ZIP (spec §4), write plugins.json (spec §5) and make the
# folder readable by UID 10002 (world-readable, the program executable).
python3 - "$plugin_work" "$bridge_arch" <<'PY'
import hashlib, json, os, stat, sys, zipfile

work, arch = sys.argv[1], sys.argv[2]
binary_rel = f"bin/linux-{arch}/peppy-network-fake"
with open(os.path.join(work, "build", "peppy-network-fake"), "rb") as f:
    program = f.read()
manifest = {
    "schema": 1,
    "id": "pro.peppy.fake",
    "version": "1.0.0",
    "pluginApi": 1,
    "network": "fake",
    "programs": {
        f"linux/{arch}": {"path": binary_rel, "sha256": hashlib.sha256(program).hexdigest()},
    },
}

def add(archive, name, payload, mode):
    info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
    info.compress_type = zipfile.ZIP_DEFLATED
    info.external_attr = (stat.S_IFREG | mode) << 16
    archive.writestr(info, payload)

package = os.path.join(work, "plugins", "pro.peppy.fake.zip")
with zipfile.ZipFile(package, "w") as archive:
    add(archive, "server/peppy-network.json", (json.dumps(manifest, indent=2) + "\n").encode(), 0o644)
    add(archive, f"server/{binary_rel}", program, 0o755)
os.chmod(package, 0o644)

with open(package, "rb") as f:
    package_sha = hashlib.sha256(f.read()).hexdigest()
plugins = {"schema": 1, "plugins": [{"file": "pro.peppy.fake.zip", "sha256": package_sha}]}
plugins_file = os.path.join(work, "plugins", "plugins.json")
with open(plugins_file, "w") as f:
    json.dump(plugins, f, indent=2)
    f.write("\n")
os.chmod(plugins_file, 0o644)
PY

# Replace the bridge and worker started above with a bridge that has the plugin folder mounted.
docker rm -f "$name" "$bridge_name" >/dev/null

docker run -d --name "$bridge_name" --network none --read-only --cap-drop ALL --init \
  --security-opt no-new-privileges:true --user 10002:10100 --tmpfs /tmp \
  -v "$bridge_state_volume:/var/lib/peppy-connector-bridge" \
  -v "$socket_volume:/run/peppy-connector/bridge" \
  -v "$token_volume:/run/peppy-connector/runtime:ro" \
  -v "$plugin_work/plugins:/opt/peppy-connector/plugins:ro" \
  -e PEPPY_CONNECTOR_SOCKET_DIR=/run/peppy-connector/bridge \
  -e PEPPY_CONNECTOR_TOKEN_DIR=/run/peppy-connector/runtime \
  -e PEPPY_CONNECTOR_PEER_UID=10001 \
  -e PEPPY_CONNECTOR_STATE_DIR=/var/lib/peppy-connector-bridge \
  -e PEPPY_CONNECTOR_PLUGIN_DIR=/opt/peppy-connector/plugins \
  --entrypoint /usr/local/bin/peppy-connector-bridge "$bridge_image" >/dev/null

# The socket appears after the plugin has booted; allow more time than the bridge-only check.
socket_ready=0
for _ in {1..30}; do
  if docker exec "$bridge_name" /bin/sh -c 'test -S /run/peppy-connector/bridge/bridge.sock' 2>/dev/null; then
    socket_ready=1
    break
  fi
  sleep 1
done
if [ "$socket_ready" != 1 ]; then
  echo "plugin bridge socket did not appear; sanitized container logs follow:" >&2
  redacted_logs "$bridge_name"
  exit 1
fi

sleep 2
test "$(docker inspect --format '{{.State.Running}}' "$bridge_name")" = true

bridge_top=$(docker top "$bridge_name")
case "$bridge_top" in
  *peppy-network-fake*) ;;
  *)
    echo "packaged plugin process is not running in the bridge; sanitized container logs follow:" >&2
    redacted_logs "$bridge_name"
    exit 1
    ;;
esac

bridge_log=$(docker logs "$bridge_name" 2>&1 || true)
case "$bridge_log" in
  *"left out"*)
    echo "packaged plugin was left out; sanitized container logs follow:" >&2
    redacted_logs "$bridge_name"
    exit 1
    ;;
esac
# Landlock availability depends on the kernel and seccomp profile, so this is reported only.
case "$bridge_log" in
  *"plugin fence unavailable"* | *"filesystem fence unavailable"*) echo "note: plugin filesystem fence unavailable on this host" >&2 ;;
  *) echo "note: plugin filesystem fence applied (no fallback logged)" >&2 ;;
esac
printf '%s\n' "$bridge_log" | grep -E 'plugin fence|EPERM|Operation not permitted' | sed -n '1,20p' >&2 || true

# Start the worker as above; the session comes up when the worker's health check passes.
docker run -d --name "$name" --network none --read-only --cap-drop ALL \
  --security-opt no-new-privileges:true --user 10001:10100 --tmpfs /tmp \
  -v "$state_volume:/var/lib/peppy-connector" \
  -v "$control_volume:/run/peppy-connector-control:ro" \
  -v "$socket_volume:/run/peppy-connector/bridge:ro" \
  -v "$token_volume:/run/peppy-connector/runtime" \
  -e PUBLIC_API_URL=https://ci-smoke.invalid \
  -e PEPPY_CONNECTOR_API_URL=http://api:8080 \
  -e PEPPY_CONNECTOR_STATE_DIR=/var/lib/peppy-connector \
  -e PEPPY_CONNECTOR_BIND_ADDR=0.0.0.0:8092 \
  -e PEPPY_CONNECTOR_WORKER_TOKEN_FILE=/run/peppy-connector-control/control-token \
  -e PEPPY_CONNECTOR_SOCKET_DIR=/run/peppy-connector/bridge \
  -e PEPPY_CONNECTOR_TOKEN_DIR=/run/peppy-connector/runtime \
  -e PEPPY_CONNECTOR_BRIDGE_UID=10002 \
  --entrypoint /usr/local/bin/peppy-connector "$core_image" >/dev/null

healthy=0
for _ in {1..10}; do
  if docker exec "$name" curl --fail --silent --show-error http://127.0.0.1:8092/healthz >/dev/null; then
    healthy=1
    break
  fi
  sleep 1
done
test "$healthy" = 1 || health_failure

# The bridge must still be up after the worker connected, and must not have refused the session.
test "$(docker inspect --format '{{.State.Running}}' "$bridge_name")" = true
bridge_log=$(docker logs "$bridge_name" 2>&1 || true)
case "$bridge_log" in
  *"refused the session"*)
    echo "bridge refused the session with the packaged plugin; sanitized container logs follow:" >&2
    redacted_logs "$bridge_name"
    exit 1
    ;;
esac

# The plugin's state lives under the bridge state volume (spec §5 layout).
docker exec "$bridge_name" /bin/sh -ec '
  test -d /var/lib/peppy-connector-bridge/plugins/pro.peppy.fake
  test "$(stat -c %u /var/lib/peppy-connector-bridge/plugins/pro.peppy.fake)" = 10002
'
