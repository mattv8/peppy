#!/usr/bin/env bash
# Test double for `docker` and the operator wrapper. The runner links it under both names into a
# temporary bin directory. It records each call in $FAKE_CH_STATE/compose.log, prefixed with the
# name it was invoked as, then runs the last argument (the SQL) on the fake ClickHouse client.
#
# Switches (environment):
#   FAKE_COMPOSE_FAIL=1   exit 1 without running the SQL.
set -euo pipefail

state="${FAKE_CH_STATE:?FAKE_CH_STATE must name a state directory}"
name="$(basename "$0")"
printf '%s %s\n' "$name" "$*" >> "$state/compose.log"
if [[ -n "${FAKE_COMPOSE_FAIL:-}" ]]; then
    echo "fake: compose failed" >&2
    exit 1
fi
exec "${FAKE_CH_CLIENT:?FAKE_CH_CLIENT must name fake-clickhouse.sh}" "${@: -1}"
