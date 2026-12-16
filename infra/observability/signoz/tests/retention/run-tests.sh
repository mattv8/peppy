#!/usr/bin/env bash
# Focused tests for ensure-log-retention.sh. They run the real script against a fake ClickHouse
# client (fake-clickhouse.sh), so no Docker daemon or live stack is needed. Every case uses its
# own temporary state directory, removed on exit.
set -uo pipefail

TEST_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SIGNOZ_DIR="$(cd "$TEST_DIR/../.." && pwd)"
readonly TEST_DIR SIGNOZ_DIR
readonly SCRIPT="$SIGNOZ_DIR/ensure-log-retention.sh"
readonly FAKE="$TEST_DIR/fake-clickhouse.sh"
readonly FAKE_COMPOSE="$TEST_DIR/fake-compose.sh"
readonly THIS="$TEST_DIR/run-tests.sh"
readonly DEFAULT_TTL=1296000
readonly TARGET_TTL=2592000

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/retention-tests.XXXXXX")"
readonly TMP_ROOT
trap 'rm -rf "$TMP_ROOT"' EXIT

failures=0
case_failed=0
CASE=""
state=""
status=0
output=""

fail_case() {
    echo "FAIL [$CASE]: $*" >&2
    failures=$((failures + 1))
    case_failed=1
}

# run_case FUNCTION: runs one case and reports ok when none of its checks failed.
run_case() {
    CASE="$1"
    case_failed=0
    "$1"
    if [[ "$case_failed" -eq 0 ]]; then
        echo "ok   [$CASE]"
    fi
}

# ttl_clause TABLE SECONDS: the TTL text SigNoz stores for a table at a retention.
ttl_clause() {
    case "$1" in
        logs_v2) printf 'toDateTime(timestamp / 1000000000) + toIntervalSecond(%s)' "$2" ;;
        logs_v2_resource)
            printf 'toDateTime(seen_at_ts_bucket_start) + toIntervalSecond(%s) + toIntervalSecond(1800)' "$2"
            ;;
    esac
}

# set_table TABLE TTL_CLAUSE: writes a table definition the fake client serves.
set_table() {
    printf 'ReplicatedMergeTree(%s, %s) PARTITION BY toDate(timestamp / 1000000000) ORDER BY (ts) TTL %s SETTINGS index_granularity = 8192' \
        "'/clickhouse/tables/{shard}/signoz_logs/$1'" "'{replica}'" "$2" > "$state/$1.engine"
}

new_state() {
    state="$(mktemp -d "$TMP_ROOT/state.XXXXXX")"
    : > "$state/queries.log"
    mkdir -p "$state/bin"
    # The fake compose double answers to both names: `docker` on PATH and the operator wrapper.
    ln -s "$FAKE_COMPOSE" "$state/bin/docker"
    ln -s "$FAKE_COMPOSE" "$state/bin/peppy-signoz-compose"
    : > "$state/compose.log"
}

# set_raw_table TABLE ENGINE_FULL: writes an exact engine_full string, for real-server fixtures.
set_raw_table() {
    printf '%s' "$2" > "$state/$1.engine"
}

# run_via_compose WRAPPER [ARGS...]: no seam. docker and the wrapper are the fake double.
run_via_compose() {
    local wrapper="$1"
    shift
    status=0
    output="$(env FAKE_CH_STATE="$state" FAKE_CH_CLIENT="$FAKE" PATH="$state/bin:$PATH" \
        SIGNOZ_COMPOSE_WRAPPER="$wrapper" SIGNOZ_ENV_FILE="$state/env" \
        bash "$SCRIPT" "$@" 2>&1)" || status=$?
}

# run_script [ARGS...]: runs the script against the fake client, capturing status and output.
run_script() {
    status=0
    output="$(FAKE_CH_STATE="$state" SIGNOZ_RETENTION_CLIENT="$FAKE" bash "$SCRIPT" "$@" 2>&1)" || status=$?
}

alter_count() {
    grep -c '^ALTER' "$state/queries.log" || true
}

expect_status() {
    [[ "$status" -eq "$1" ]] || fail_case "exit $status, expected $1; output: $output"
}

expect_alters() {
    local count
    count="$(alter_count)"
    [[ "$count" -eq "$1" ]] || fail_case "$count ALTER statements, expected $1"
}

expect_engine_ttl() {
    local table="$1" clause="$2"
    grep -qF -- " TTL $clause SETTINGS" "$state/$table.engine" \
        || fail_case "$table TTL is not '$clause' after the run"
}

expect_output() {
    case "$output" in
        *"$1"*) ;;
        *) fail_case "output lacks '$1'; output: $output" ;;
    esac
}

case_default_migrates() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$DEFAULT_TTL")"
    set_table logs_v2_resource "$(ttl_clause logs_v2_resource "$DEFAULT_TTL")"
    run_script
    expect_status 0
    expect_alters 2
    expect_engine_ttl logs_v2 "$(ttl_clause logs_v2 "$TARGET_TTL")"
    expect_engine_ttl logs_v2_resource "$(ttl_clause logs_v2_resource "$TARGET_TTL")"
    expect_output "verified: both tables use TTL $TARGET_TTL s"
    grep -qF "ALTER TABLE signoz_logs.logs_v2_resource ON CLUSTER cluster MODIFY TTL toDateTime(seen_at_ts_bucket_start) + toIntervalSecond($TARGET_TTL) + toIntervalSecond(1800)" "$state/queries.log" \
        || fail_case "resource ALTER has the wrong shape"
}

case_rerun_is_noop() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$DEFAULT_TTL")"
    set_table logs_v2_resource "$(ttl_clause logs_v2_resource "$DEFAULT_TTL")"
    run_script
    expect_status 0
    run_script
    expect_status 0
    expect_alters 2
    expect_output "nothing to change"
}

case_already_migrated_is_noop() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$TARGET_TTL")"
    set_table logs_v2_resource "$(ttl_clause logs_v2_resource "$TARGET_TTL")"
    run_script
    expect_status 0
    expect_alters 0
    expect_output "logs_v2: TTL already $TARGET_TTL s"
}

case_partial_state_changes_only_default() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$TARGET_TTL")"
    set_table logs_v2_resource "$(ttl_clause logs_v2_resource "$DEFAULT_TTL")"
    run_script
    expect_status 0
    expect_alters 1
    grep -q '^ALTER TABLE signoz_logs.logs_v2_resource ' "$state/queries.log" \
        || fail_case "the ALTER did not target logs_v2_resource"
    expect_engine_ttl logs_v2_resource "$(ttl_clause logs_v2_resource "$TARGET_TTL")"
}

case_unspaced_rendering_accepted() {
    new_state
    set_table logs_v2 "toDateTime(timestamp/1000000000)+toIntervalSecond($TARGET_TTL)"
    set_table logs_v2_resource "toDateTime(seen_at_ts_bucket_start)+toIntervalSecond($TARGET_TTL)+toIntervalSecond(1800)"
    run_script
    expect_status 0
    expect_alters 0
}

case_unknown_ttl_refused() {
    new_state
    set_table logs_v2 "toDateTime(timestamp / 1000000000) + toIntervalSecond(777)"
    set_table logs_v2_resource "$(ttl_clause logs_v2_resource "$DEFAULT_TTL")"
    run_script
    expect_status 1
    expect_alters 0
    expect_output "unexpected TTL"
}

case_resource_without_slack_refused() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$DEFAULT_TTL")"
    set_table logs_v2_resource "toDateTime(seen_at_ts_bucket_start) + toIntervalSecond($DEFAULT_TTL)"
    run_script
    expect_status 1
    expect_alters 0
    expect_output "signoz_logs.logs_v2_resource has an unexpected TTL"
}

case_missing_table_refused() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$DEFAULT_TTL")"
    run_script
    expect_status 1
    expect_alters 0
    expect_output "signoz_logs.logs_v2_resource is missing"
}

case_alter_failure_reported() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$DEFAULT_TTL")"
    set_table logs_v2_resource "$(ttl_clause logs_v2_resource "$DEFAULT_TTL")"
    FAKE_CH_FAIL_ALTER=1
    export FAKE_CH_FAIL_ALTER
    run_script
    unset FAKE_CH_FAIL_ALTER
    expect_status 1
    expect_output "ALTER failed for signoz_logs.logs_v2"
}

case_unapplied_alter_detected() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$DEFAULT_TTL")"
    set_table logs_v2_resource "$(ttl_clause logs_v2_resource "$DEFAULT_TTL")"
    FAKE_CH_NO_APPLY=1
    export FAKE_CH_NO_APPLY
    run_script
    unset FAKE_CH_NO_APPLY
    expect_status 1
    expect_output "does not show TTL $TARGET_TTL s"
}

case_invalid_ttl_rejected() {
    new_state
    run_script --ttl-seconds 999
    expect_status 1
    expect_alters 0
    [[ ! -s "$state/queries.log" ]] || fail_case "a query ran for an invalid TTL"
}

case_no_ttl_argument_accepted() {
    local value
    for value in "2592000" "1296000" "1296000 2592000" " 2592000" "2592000 " "02592000" "2592000x" "" "1296000,2592000"; do
        new_state
        run_script --ttl-seconds "$value"
        expect_status 1
        expect_alters 0
        [[ ! -s "$state/queries.log" ]] || fail_case "a query ran for --ttl-seconds '$value'"
    done
}

case_help_runs_no_query() {
    new_state
    run_script --help
    expect_status 0
    expect_output "Takes no other argument"
    [[ ! -s "$state/queries.log" ]] || fail_case "--help ran a query"
}

case_parent_real_string_migrates() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$DEFAULT_TTL")"
    set_raw_table logs_v2_resource "ReplicatedMergeTree('/clickhouse/tables/{shard}/signoz_logs/logs_v2_resource', '{replica}') PARTITION BY toDate(seen_at_ts_bucket_start) ORDER BY (seen_at_ts_bucket_start) TTL (toDateTime(seen_at_ts_bucket_start) + toIntervalSecond(1296000)) + toIntervalSecond(1800) SETTINGS ttl_only_drop_parts = 1, index_granularity = 8192"
    run_script
    expect_status 0
    expect_alters 2
    expect_engine_ttl logs_v2_resource "$(ttl_clause logs_v2_resource "$TARGET_TTL")"
    expect_output "verified: both tables use TTL $TARGET_TTL s"
}

case_parent_real_string_already_target() {
    new_state
    set_raw_table logs_v2 "ReplicatedMergeTree('/clickhouse/tables/{shard}/signoz_logs/logs_v2', '{replica}') PARTITION BY toDate(timestamp / 1000000000) ORDER BY (ts) TTL (toDateTime(timestamp / 1000000000) + toIntervalSecond(2592000)) SETTINGS ttl_only_drop_parts = 1, index_granularity = 8192"
    set_raw_table logs_v2_resource "ReplicatedMergeTree('/clickhouse/tables/{shard}/signoz_logs/logs_v2_resource', '{replica}') PARTITION BY toDate(seen_at_ts_bucket_start) ORDER BY (seen_at_ts_bucket_start) TTL (toDateTime(seen_at_ts_bucket_start) + toIntervalSecond(2592000)) + toIntervalSecond(1800) SETTINGS ttl_only_drop_parts = 1, index_granularity = 8192"
    run_script
    expect_status 0
    expect_alters 0
    expect_output "nothing to change"
}

case_combined_ttl_text_refused() {
    new_state
    set_table logs_v2 "toDateTime(timestamp / 1000000000) + toIntervalSecond(1296000) + toIntervalSecond(2592000)"
    set_table logs_v2_resource "$(ttl_clause logs_v2_resource "$DEFAULT_TTL")"
    run_script
    expect_status 1
    expect_alters 0
    expect_output "signoz_logs.logs_v2 has an unexpected TTL"
}

case_wrapper_used_without_direct_docker() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$DEFAULT_TTL")"
    set_table logs_v2_resource "$(ttl_clause logs_v2_resource "$DEFAULT_TTL")"
    run_via_compose "$state/bin/peppy-signoz-compose"
    expect_status 0
    expect_alters 2
    [[ "$(grep -c '^peppy-signoz-compose exec -T clickhouse clickhouse-client --query ' "$state/compose.log")" -ge 3 ]] \
        || fail_case "the wrapper was not used for every statement"
    grep -q '^docker ' "$state/compose.log" && fail_case "docker ran although the wrapper is installed"
}

case_wrapper_failure_has_no_fallback() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$DEFAULT_TTL")"
    set_table logs_v2_resource "$(ttl_clause logs_v2_resource "$DEFAULT_TTL")"
    FAKE_COMPOSE_FAIL=1
    export FAKE_COMPOSE_FAIL
    run_via_compose "$state/bin/peppy-signoz-compose"
    unset FAKE_COMPOSE_FAIL
    expect_status 1
    expect_alters 0
    grep -q '^docker ' "$state/compose.log" && fail_case "docker ran after the wrapper failed"
    expect_output "cannot read signoz_logs system.tables"
}

case_direct_compose_path_when_no_wrapper() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$DEFAULT_TTL")"
    set_table logs_v2_resource "$(ttl_clause logs_v2_resource "$DEFAULT_TTL")"
    run_via_compose "$state/no-such-wrapper"
    expect_status 0
    expect_alters 2
    grep -q "^docker compose --env-file $state/env -f $SIGNOZ_DIR/docker-compose.yml exec -T clickhouse clickhouse-client --query " "$state/compose.log" \
        || fail_case "direct docker compose call has the wrong arguments"
}

case_overlay_added_to_direct_path() {
    new_state
    set_table logs_v2 "$(ttl_clause logs_v2 "$TARGET_TTL")"
    set_table logs_v2_resource "$(ttl_clause logs_v2_resource "$TARGET_TTL")"
    status=0
    output="$(env FAKE_CH_STATE="$state" FAKE_CH_CLIENT="$FAKE" PATH="$state/bin:$PATH" \
        SIGNOZ_COMPOSE_WRAPPER="$state/no-such-wrapper" SIGNOZ_ENV_FILE="$state/env" \
        SIGNOZ_COMPOSE_OVERLAY="/tmp/overlay-test.yml" bash "$SCRIPT" 2>&1)" || status=$?
    expect_status 0
    grep -q -- "-f /tmp/overlay-test.yml exec" "$state/compose.log" || fail_case "overlay file not passed"
}

case_unknown_argument_rejected() {
    new_state
    run_script --dry-run
    expect_status 1
    expect_alters 0
}

case_unreadable_schema_reported() {
    new_state
    status=0
    output="$(SIGNOZ_RETENTION_CLIENT=/usr/bin/false bash "$SCRIPT" 2>&1)" || status=$?
    expect_status 1
    expect_output "cannot read signoz_logs system.tables"
}

run_static_checks() {
    local file
    for file in "$SCRIPT" "$FAKE" "$FAKE_COMPOSE" "$THIS"; do
        bash -n "$file" || fail_case "bash -n failed for $file"
    done
    if command -v shellcheck >/dev/null 2>&1; then
        shellcheck "$SCRIPT" "$FAKE" "$FAKE_COMPOSE" "$THIS" || fail_case "shellcheck reported findings"
    else
        echo "skip [static checks]: shellcheck not installed" >&2
    fi
}

run_case run_static_checks
run_case case_default_migrates
run_case case_rerun_is_noop
run_case case_already_migrated_is_noop
run_case case_partial_state_changes_only_default
run_case case_unspaced_rendering_accepted
run_case case_unknown_ttl_refused
run_case case_resource_without_slack_refused
run_case case_missing_table_refused
run_case case_alter_failure_reported
run_case case_unapplied_alter_detected
run_case case_invalid_ttl_rejected
run_case case_unknown_argument_rejected
run_case case_unreadable_schema_reported
run_case case_no_ttl_argument_accepted
run_case case_help_runs_no_query
run_case case_parent_real_string_migrates
run_case case_parent_real_string_already_target
run_case case_combined_ttl_text_refused
run_case case_wrapper_used_without_direct_docker
run_case case_wrapper_failure_has_no_fallback
run_case case_direct_compose_path_when_no_wrapper
run_case case_overlay_added_to_direct_path

if [[ "$failures" -ne 0 ]]; then
    echo "$failures failing check(s)" >&2
    exit 1
fi
echo "all retention tests passed"
