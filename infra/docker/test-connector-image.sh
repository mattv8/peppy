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
}
trap cleanup EXIT

# Container logs can echo configuration; redact anything that looks like a secret.
redacted_logs() {
  docker logs "$1" 2>&1 \
    | sed -E 's/([[:alnum:]_.-]*(token|key|secret|password)[[:alnum:]_.-]*[=:])[[:graph:]]+/\1[REDACTED]/Ig' \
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
