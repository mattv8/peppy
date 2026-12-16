#!/bin/sh
# Synthetic journal fixtures for profiles/peppy/otelcol-journald-shipper.example.yaml. Every line is fabricated, uses
# RFC 2606 / documentation values only, and is sent through the Docker journald driver.
# Usage (Linux host or VM with Docker and systemd-journal access): sh emit-cases.sh
set -eu
H=1234567890abcdef1234567890abcdef12345678
M=fedcba0987654321fedcba0987654321fedcba09

emit() {
  docker run --rm --log-driver journald --log-opt tag="$1" --entrypoint sh redis:7.4-alpine \
    -c "printf '%s\n' '$2'" >/dev/null
}

# Positives: real extra-field shapes and both key orders. Event kept, extras discarded.
emit "peppy:hosted:$H:blue" '{"timestamp_ms":1765000000003,"level":"WARN","target":"peppy_hosted","fields":{"message":"hosted scheduler failed","task":"cleanup","error_kind":"timeout","detail":"CANARY-hosted-task-1"}}'
emit "peppy:hosted:$H:blue" '{"fields":{"detail":"CANARY-wake-status-2","status":503,"message":"wake relay delivery abandoned"},"target":"peppy_server::api::wake","level":"WARN","timestamp_ms":1765000000004}'
emit "peppy:hosted:$H:blue" '{"timestamp_ms":1765000000005,"level":"WARN","target":"peppy_server::api::wake","fields":{"message":"database operation failed","operation":"wake_lease","kind":"pool_timeout","detail":"CANARY-db-3"}}'
emit "peppy:relay:$H:blue" '{"timestamp_ms":1765000000006,"level":"WARN","target":"peppy_push_relay","fields":{"message":"relay wake delivery failed","operation":"send","error_class":"transport","detail":"CANARY-relay-5"}}'
emit "peppy:relay:$H:blue" '{"fields":{"error_class":"sql","message":"relay database operation failed"},"level":"WARN","target":"peppy_push_relay","timestamp_ms":1765000000007}'
emit "peppy:hosted-mcp:$M:singleton" '{"timestamp_ms":1765000000008,"level":"WARN","target":"peppy_mcp::registry","fields":{"message":"mcp runtime sync task failed","category":"sync","vault":"CANARY-vault-7","panic":false}}'
emit "peppy:hosted-mcp:$M:singleton" '{"timestamp_ms":1765000000009,"level":"WARN","target":"peppy_mcp::registry","fields":{"message":"webhook processing failed","category":"webhooks","vault":"CANARY-vault-8","stage":"verify","outcome":"timeout"}}'
emit "peppy:hosted:$H:green" '{"timestamp_ms":1765000000010,"level":"INFO","target":"peppy_hosted","fields":{"message":"service.started"}}'
emit "peppy:relay:$H:green" '{"timestamp_ms":1765000000011,"level":"INFO","target":"peppy_push_relay","fields":{"message":"service.started"}}'
emit "peppy:hosted-mcp:$M:singleton" '{"timestamp_ms":1765000000012,"level":"INFO","target":"peppy_mcp","fields":{"message":"service.started"}}'

# Negatives: must not export. CANARY tokens must never appear in any output.
emit "peppy:hosted:$H:blue" '{"timestamp_ms":1765000000020,"level":"INFO","target":"peppy_server","fields":{"message":"service.started"}}'
emit "peppy:hosted:$H:blue" '{"timestamp_ms":1765000000021,"level":"ERROR","target":"peppy_hosted","fields":{"message":"hosted scheduler failed","detail":"CANARY-neg-level"}}'
emit "peppy:hosted:$H:blue" '{"timestamp_ms":1765000000022,"level":"INFO","target":"peppy_hosted","fields":{"message":"listening CANARY-ip 198.51.100.7"}}'
emit "peppy:hosted:$H:blue" 'CANARY-raw-text plain line'
emit "peppy:hosted:$H:blue" '{"timestamp_ms":1765000000023,"level":"WARN","target":"peppy_hosted","fields":{"message":"hosted scheduler failed"'
emit "peppy:hosted:ABCDEF1234567890ABCDEF1234567890ABCDEF12:blue" '{"timestamp_ms":1765000000024,"level":"INFO","target":"peppy_hosted","fields":{"message":"service.started"}}'
emit "peppy:other:$H:blue" '{"timestamp_ms":1765000000025,"level":"INFO","target":"peppy_hosted","fields":{"message":"service.started"}}'
emit "peppy:hosted-mcp:$M:blue" '{"timestamp_ms":1765000000026,"level":"INFO","target":"peppy_mcp","fields":{"message":"service.started"}}'
emit "peppy:relay:$H:blue" '{"timestamp_ms":1765000000027,"level":"WARN","target":"peppy_mcp::registry","fields":{"message":"webhook processing failed","detail":"CANARY-mismatch-svc"}}'
emit "peppy:hosted:$H:blue" '{"timestamp_ms":1765000000029,"level":"WARN","target":"peppy_server::api::wake","fields":{"message":"database operation failed","operation":"CANARY-other-op"}}'
# Timestamp negatives: missing, string, short, long, negative, fractional, null.
emit "peppy:hosted:$H:blue" '{"level":"WARN","target":"peppy_hosted","fields":{"message":"hosted scheduler failed","detail":"CANARY-ts-missing"}}'
emit "peppy:hosted:$H:blue" '{"timestamp_ms":"1765000000040","level":"WARN","target":"peppy_hosted","fields":{"message":"hosted scheduler failed","detail":"CANARY-ts-string"}}'
emit "peppy:hosted:$H:blue" '{"timestamp_ms":176500000004,"level":"WARN","target":"peppy_hosted","fields":{"message":"hosted scheduler failed","detail":"CANARY-ts-short"}}'
emit "peppy:hosted:$H:blue" '{"timestamp_ms":17650000000401,"level":"WARN","target":"peppy_hosted","fields":{"message":"hosted scheduler failed","detail":"CANARY-ts-long"}}'
emit "peppy:hosted:$H:blue" '{"timestamp_ms":-1765000000041,"level":"WARN","target":"peppy_hosted","fields":{"message":"hosted scheduler failed","detail":"CANARY-ts-neg"}}'
emit "peppy:hosted:$H:blue" '{"timestamp_ms":1765000000042.5,"level":"WARN","target":"peppy_hosted","fields":{"message":"hosted scheduler failed","detail":"CANARY-ts-float"}}'
emit "peppy:hosted:$H:blue" '{"timestamp_ms":null,"level":"INFO","target":"peppy_hosted","fields":{"message":"service.started","detail":"CANARY-ts-null"}}'
# Untagged container line (default journald tag) must not export.
docker run --rm --log-driver journald --entrypoint sh redis:7.4-alpine -c "printf '%s\n' 'CANARY-untagged-line'" >/dev/null
