#!/usr/bin/env bash
# Sets the shared 30-day log TTL on the SigNoz ClickHouse tables. Run it after the schema migrators
# have finished (docker compose up -d, which runs schema-migrator-async) and again after any
# rebuild of the ClickHouse volume. It is idempotent: a table already at the target is left
# alone, and no ALTER runs unless a table is in a state this script knows.
#
# Known states, per table. Each TTL is matched after removing whitespace, in the parenthesized
# form ClickHouse 24.1 prints for logs_v2_resource and in the unparenthesized equivalent (see
# accepted_ttl_forms):
#   default 1296000 s (15 days, SigNoz's shipped value) -> changed to the target
#   target 2592000 s (30 days)                           -> already done
# Any other TTL, or a missing table, stops the script before any ALTER runs. Shortening the
# shared log retention is not supported by this script.
#
# Usage: ensure-log-retention.sh
#
# Where the clickhouse client runs, in order:
#   1. SIGNOZ_RETENTION_CLIENT, a test seam: an executable that receives one SQL string as $1.
#   2. The operator wrapper, when it is installed (default /usr/local/sbin/peppy-signoz-compose,
#      overridable with SIGNOZ_COMPOSE_WRAPPER for tests). Its failure is final: there is no
#      direct fallback on a host that has the wrapper.
#   3. docker compose, directly, using SIGNOZ_ENV_FILE and SIGNOZ_COMPOSE_OVERLAY (portable
#      self-host path).
#
# Environment:
#   SIGNOZ_ENV_FILE          Compose env file for path 3 (default /etc/peppy-signoz/.env).
#   SIGNOZ_COMPOSE_OVERLAY   Optional extra compose file for path 3, such as a private
#                            ingest overlay. It must not rename the clickhouse service.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
readonly SCRIPT_DIR
readonly BASE_COMPOSE_FILE="$SCRIPT_DIR/docker-compose.yml"
readonly DEFAULT_COMPOSE_WRAPPER="/usr/local/sbin/peppy-signoz-compose"
readonly CLUSTER_NAME="cluster"
readonly DEFAULT_TTL_SECONDS=1296000
readonly TARGET_TTL_SECONDS=2592000
readonly KNOWN_TTL_SECONDS="$DEFAULT_TTL_SECONDS $TARGET_TTL_SECONDS"
readonly RESOURCE_SLACK_SECONDS=1800
readonly TABLES="logs_v2 logs_v2_resource"

die() {
    echo "ensure-log-retention: $*" >&2
    exit 1
}

usage() {
    cat <<'USAGE'
Usage: ensure-log-retention.sh

Sets the TTL of signoz_logs.logs_v2 and signoz_logs.logs_v2_resource on the ClickHouse node to
30 days (2592000 seconds). Takes no other argument.
USAGE
}

parse_args() {
    while [[ $# -gt 0 ]]; do
        case "$1" in
            -h|--help)
                usage
                exit 0
                ;;
            *)
                usage >&2
                die "unknown argument: $1"
                ;;
        esac
    done
}

# Runs one SQL statement on the ClickHouse node and prints its output.
run_query() {
    local sql="$1"
    if [[ -n "${SIGNOZ_RETENTION_CLIENT:-}" ]]; then
        "$SIGNOZ_RETENTION_CLIENT" "$sql"
        return
    fi
    local wrapper="${SIGNOZ_COMPOSE_WRAPPER:-$DEFAULT_COMPOSE_WRAPPER}"
    if [[ -e "$wrapper" ]]; then
        "$wrapper" exec -T clickhouse clickhouse-client --query "$sql"
        return
    fi
    local env_file="${SIGNOZ_ENV_FILE:-/etc/peppy-signoz/.env}"
    local -a compose=(docker compose --env-file "$env_file" -f "$BASE_COMPOSE_FILE")
    if [[ -n "${SIGNOZ_COMPOSE_OVERLAY:-}" ]]; then
        compose+=(-f "$SIGNOZ_COMPOSE_OVERLAY")
    fi
    "${compose[@]}" exec -T clickhouse clickhouse-client --query "$sql"
}

# ALTER text for one table at the target retention (spaced, canonical).
ttl_expression() {
    local table="$1"
    case "$table" in
        logs_v2)
            printf 'toDateTime(timestamp / 1000000000) + toIntervalSecond(%s)' "$TARGET_TTL_SECONDS"
            ;;
        logs_v2_resource)
            printf 'toDateTime(seen_at_ts_bucket_start) + toIntervalSecond(%s) + toIntervalSecond(%s)' \
                "$TARGET_TTL_SECONDS" "$RESOURCE_SLACK_SECONDS"
            ;;
        *)
            die "unknown table: $table"
            ;;
    esac
}

# Whitespace-free form, so ClickHouse's own spacing does not matter.
squeeze() {
    local text="$1"
    printf '%s' "${text//[[:space:]]/}"
}

# The squeezed TTL texts a table may show at one retention, one per line. Both the parenthesized
# form (ClickHouse 24.1 prints it for logs_v2_resource) and the unparenthesized equivalent are
# accepted.
accepted_ttl_forms() {
    local table="$1" seconds="$2"
    case "$table" in
        logs_v2)
            printf '%s\n' \
                "toDateTime(timestamp/1000000000)+toIntervalSecond($seconds)" \
                "(toDateTime(timestamp/1000000000)+toIntervalSecond($seconds))"
            ;;
        logs_v2_resource)
            printf '%s\n' \
                "toDateTime(seen_at_ts_bucket_start)+toIntervalSecond($seconds)+toIntervalSecond($RESOURCE_SLACK_SECONDS)" \
                "(toDateTime(seen_at_ts_bucket_start)+toIntervalSecond($seconds))+toIntervalSecond($RESOURCE_SLACK_SECONDS)"
            ;;
        *)
            die "unknown table: $table"
            ;;
    esac
}

# Prints the engine_full text of a table from the system.tables rows, or nothing.
engine_of() {
    local table="$1" rows="$2"
    printf '%s\n' "$rows" | awk -F'\t' -v t="$table" '$1 == t { print $2; exit }'
}

# Prints the retention in seconds a table currently has, if it is a known state. Matches whole
# lines only, so a prefix or a combined expression never matches.
current_seconds() {
    local table="$1" engine="$2" ttl seconds forms
    ttl="${engine#*TTL }"
    ttl="${ttl%% SETTINGS*}"
    ttl="$(squeeze "$ttl")"
    for seconds in $KNOWN_TTL_SECONDS; do
        forms="$(accepted_ttl_forms "$table" "$seconds")"
        if grep -Fxq -- "$ttl" <<< "$forms"; then
            printf '%s' "$seconds"
            return 0
        fi
    done
    return 1
}

read_tables() {
    run_query "SELECT name, engine_full FROM system.tables WHERE database = 'signoz_logs' AND name IN ('logs_v2', 'logs_v2_resource') FORMAT TabSeparated" \
        || die "cannot read signoz_logs system.tables; is the stack up and the migrators finished?"
}

# Fails when a table is missing or has an unknown TTL. Sets PENDING_TABLES to the tables that
# need an ALTER. Runs in the current shell, so a failure stops the script.
plan_changes() {
    local rows="$1" table engine current
    PENDING_TABLES=""
    for table in $TABLES; do
        engine="$(engine_of "$table" "$rows")"
        [[ -n "$engine" ]] || die "signoz_logs.$table is missing; run the schema migrators first"
        current="$(current_seconds "$table" "$engine")" \
            || die "signoz_logs.$table has an unexpected TTL; not changing it"
        if [[ "$current" == "$TARGET_TTL_SECONDS" ]]; then
            echo "$table: TTL already ${TARGET_TTL_SECONDS} s"
        else
            echo "$table: TTL ${current} s, setting ${TARGET_TTL_SECONDS} s"
            PENDING_TABLES="$PENDING_TABLES $table"
        fi
    done
}

apply_change() {
    local table="$1"
    run_query "ALTER TABLE signoz_logs.$table ON CLUSTER $CLUSTER_NAME MODIFY TTL $(ttl_expression "$table")" \
        || die "ALTER failed for signoz_logs.$table"
}

verify_all() {
    local rows table engine
    rows="$(read_tables)"
    for table in $TABLES; do
        engine="$(engine_of "$table" "$rows")"
        [[ "$(current_seconds "$table" "$engine" 2>/dev/null || true)" == "$TARGET_TTL_SECONDS" ]] \
            || die "signoz_logs.$table does not show TTL ${TARGET_TTL_SECONDS} s after the change"
    done
    echo "verified: both tables use TTL ${TARGET_TTL_SECONDS} s"
}

main() {
    parse_args "$@"
    local rows table
    rows="$(read_tables)"
    plan_changes "$rows"
    if [[ -z "$PENDING_TABLES" ]]; then
        echo "nothing to change"
    fi
    for table in $PENDING_TABLES; do
        apply_change "$table"
    done
    verify_all
}

main "$@"
