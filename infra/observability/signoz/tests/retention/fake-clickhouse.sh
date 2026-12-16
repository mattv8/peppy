#!/usr/bin/env bash
# Test double for the ClickHouse client used by ensure-log-retention.sh. It keeps the two
# table definitions as files under $FAKE_CH_STATE, answers SELECT from them, and applies
# ALTER ... MODIFY TTL to them. Every statement is appended to $FAKE_CH_STATE/queries.log.
#
# Switches (environment):
#   FAKE_CH_FAIL_ALTER=1   ALTER exits 1 without changing anything.
#   FAKE_CH_NO_APPLY=1     ALTER succeeds but leaves the TTL unchanged.
set -euo pipefail

state="${FAKE_CH_STATE:?FAKE_CH_STATE must name a state directory}"
sql="${1:?expected one SQL argument}"
printf '%s\n' "$sql" >> "$state/queries.log"

case "$sql" in
    SELECT*)
        for table in logs_v2 logs_v2_resource; do
            if [[ -f "$state/$table.engine" ]]; then
                printf '%s\t%s\n' "$table" "$(cat "$state/$table.engine")"
            fi
        done
        ;;
    ALTER*)
        if [[ -n "${FAKE_CH_FAIL_ALTER:-}" ]]; then
            echo "fake: ALTER rejected" >&2
            exit 1
        fi
        if [[ -n "${FAKE_CH_NO_APPLY:-}" ]]; then
            exit 0
        fi
        python3 - "$state" "$sql" <<'PY'
import re, sys

state, sql = sys.argv[1], sys.argv[2]
match = re.match(r"ALTER TABLE signoz_logs\.(\w+) ON CLUSTER \w+ MODIFY TTL (.+)$", sql)
if not match:
    sys.exit("fake: unsupported ALTER")
table, ttl = match.group(1), match.group(2)
path = f"{state}/{table}.engine"
with open(path, encoding="utf-8") as handle:
    engine = handle.read()
head = engine.split(" TTL ", 1)[0]
with open(path, "w", encoding="utf-8") as handle:
    handle.write(f"{head} TTL {ttl} SETTINGS index_granularity = 8192")
PY
        ;;
    *)
        echo "fake: unsupported statement" >&2
        exit 1
        ;;
esac
