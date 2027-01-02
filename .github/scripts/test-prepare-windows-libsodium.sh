#!/usr/bin/env bash

set -Eeuo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(cd "$script_dir/../.." && pwd)
script="$script_dir/prepare-windows-libsodium.sh"
real_build_rs="$repo_root/vendor/libsodium-sys-stable/build.rs"
temp_dir=$(mktemp -d)
trap 'rm -rf "$temp_dir"' EXIT

msvc_name='libsodium-1.0.23-stable-msvc'

fail() {
  echo "test-prepare-windows-libsodium: $*" >&2
  exit 1
}

expect_failure() {
  if "$@" >/dev/null 2>&1; then
    fail "expected failure: $*"
  fi
}

expect_status() {
  local expected=$1
  local status=0

  shift
  "$@" >/dev/null 2>&1 || status=$?
  [[ $status == "$expected" ]] || fail "expected exit $expected, got $status: $*"
}

# curl stand-in: logs every call, enforces HTTPS-only flags, and serves only
# the files present in CURL_ORIGIN. CURL_FLAKY fails attempts 1 and 2 per file;
# CURL_ALWAYS_FAIL fails every attempt.
curl_shim="$temp_dir/curl-shim"
cat > "$curl_shim" <<'EOF'
#!/usr/bin/env bash
set -Eeuo pipefail

printf '%s\n' "$*" >> "$CURL_LOG"
if [[ " $* " != *" --proto =https "* || " $* " != *" --proto-redir =https "* ]]; then
  echo 'curl call without HTTPS-only protocol restriction' >&2
  exit 99
fi

output=''
url=''
while (($# > 0)); do
  case "$1" in
    --output) output=$2; shift 2 ;;
    --connect-timeout|--max-time|--proto|--proto-redir) shift 2 ;;
    --fail|--silent|--show-error|--location) shift ;;
    *) url=$1; shift ;;
  esac
done

name=${url##*/}
if [[ -n ${CURL_ALWAYS_FAIL:-} ]]; then
  printf 'partial' > "$output"
  exit 22
fi

state="$CURL_STATE_DIR/$name.count"
count=$(( $(cat "$state" 2>/dev/null || echo 0) + 1 ))
printf '%s' "$count" > "$state"
if [[ -n ${CURL_FLAKY:-} ]]; then
  if ((count == 1)); then
    printf 'partial' > "$output"
    exit 22
  fi
  if ((count == 2)); then
    : > "$output"
    exit 22
  fi
fi

cp "$CURL_ORIGIN/$name" "$output"
EOF

make_fixture() {
  local fixture=$1

  mkdir -p "$fixture/bin" "$fixture/origin" "$fixture/curl-state" "$fixture/vendor/libsodium-sys-stable"
  cp "$curl_shim" "$fixture/bin/curl"
  chmod +x "$fixture/bin/curl"
  cp "$real_build_rs" "$fixture/vendor/libsodium-sys-stable/build.rs"
  printf 'pinned tarball\n' > "$fixture/vendor/libsodium-sys-stable/LATEST.tar.gz"
  printf 'pinned signature\n' > "$fixture/vendor/libsodium-sys-stable/LATEST.tar.gz.minisig2"
  printf 'zip payload\n' > "$fixture/origin/$msvc_name.zip"
  printf 'zip signature\n' > "$fixture/origin/$msvc_name.zip.minisig2"
  : > "$fixture/curl.log"
  : > "$fixture/github-env"
}

# write_mutated_build_rs <fixture> <sed-expression>
# The expression must change the file, otherwise the drift case would prove nothing.
write_mutated_build_rs() {
  local fixture=$1
  local expression=$2
  local target="$fixture/vendor/libsodium-sys-stable/build.rs"

  sed "$expression" "$real_build_rs" > "$target"
  if cmp -s "$target" "$real_build_rs"; then
    fail "mutation did not change build.rs: $expression"
  fi
}

# run_prepare <fixture> [ENV=VALUE ...] [-- script-args...]
run_prepare() {
  local fixture=$1
  local -a extra_env=()
  local -a script_args=()

  shift
  while (($# > 0)) && [[ $1 != -- ]]; do
    extra_env+=("$1")
    shift
  done
  if (($# > 0)); then
    shift
  fi
  script_args=("$@")

  (
    cd "$fixture"
    env PATH="$fixture/bin:$PATH" RUNNER_OS=Linux \
      RUNNER_TEMP="$fixture/runner-temp" GITHUB_ENV="$fixture/github-env" \
      CURL_LOG="$fixture/curl.log" CURL_ORIGIN="$fixture/origin" \
      CURL_STATE_DIR="$fixture/curl-state" \
      ${extra_env[@]+"${extra_env[@]}"} \
      bash "$script" ${script_args[@]+"${script_args[@]}"}
  )
}

expect_no_part_files() {
  local dir=$1

  if [[ -d $dir ]] && [[ -n $(find "$dir" -name '.*.part.*' -print -quit) ]]; then
    fail "leftover partial download in $dir"
  fi
}

expect_env_line() {
  local env_file=$1
  local value=$2

  grep -Fxq -- "$value" "$env_file" || fail "expected line '$value' in $env_file"
}

expect_env_untouched() {
  local env_file=$1

  [[ ! -s $env_file ]] || fail "GITHUB_ENV was modified: $env_file"
}

# Case 1: happy path. LATEST pair comes from the vendored copy, only the MSVC pair is fetched.
happy="$temp_dir/happy"
make_fixture "$happy"
dist="$happy/runner-temp/libsodium-dist"
mkdir -p "$dist"
printf 'stale tarball\n' > "$dist/LATEST.tar.gz"

run_prepare "$happy"

cmp -s "$dist/LATEST.tar.gz" "$happy/vendor/libsodium-sys-stable/LATEST.tar.gz" || fail 'LATEST.tar.gz was not refreshed from the vendored copy'
cmp -s "$dist/LATEST.tar.gz.minisig2" "$happy/vendor/libsodium-sys-stable/LATEST.tar.gz.minisig2" || fail 'LATEST.tar.gz.minisig2 was not copied from the vendored copy'
grep -q 'LATEST' "$happy/curl.log" && fail 'curl must never fetch LATEST archives'
[[ $(wc -l < "$happy/curl.log") -eq 2 ]] || fail 'expected exactly two curl calls for the MSVC pair'
cmp -s "$dist/$msvc_name.zip" "$happy/origin/$msvc_name.zip" || fail 'MSVC zip was not fetched'
cmp -s "$dist/$msvc_name.zip.minisig2" "$happy/origin/$msvc_name.zip.minisig2" || fail 'MSVC minisig2 was not fetched'
expect_env_line "$happy/github-env" "SODIUM_DIST_DIR=$dist"
expect_no_part_files "$dist"

# Reuse: existing non-empty MSVC files are not downloaded again.
: > "$happy/curl.log"
rm -rf "$happy/origin"
run_prepare "$happy"
[[ ! -s $happy/curl.log ]] || fail 'rerun must reuse existing MSVC archives without calling curl'
expect_env_line "$happy/github-env" "SODIUM_DIST_DIR=$dist"

# Case 2: CRLF checkout (core.autocrlf=true) hashes identically and succeeds.
crlf="$temp_dir/crlf"
make_fixture "$crlf"
sed $'s/$/\r/' "$real_build_rs" > "$crlf/vendor/libsodium-sys-stable/build.rs"
grep -q $'\r' "$crlf/vendor/libsodium-sys-stable/build.rs" || fail 'CRLF fixture has no carriage returns'
run_prepare "$crlf"
expect_env_line "$crlf/github-env" "SODIUM_DIST_DIR=$crlf/runner-temp/libsodium-dist"

# Case 3: transient failures are retried; partial output never survives.
flaky="$temp_dir/flaky"
make_fixture "$flaky"
flaky_dist="$flaky/runner-temp/libsodium-dist"
run_prepare "$flaky" CURL_FLAKY=1 LIBSODIUM_FETCH_MAX_ATTEMPTS=5 LIBSODIUM_FETCH_RETRY_DELAY_SECONDS=0
expect_no_part_files "$flaky_dist"
cmp -s "$flaky_dist/$msvc_name.zip" "$flaky/origin/$msvc_name.zip" || fail 'flaky run did not recover the MSVC zip'
expect_env_line "$flaky/github-env" "SODIUM_DIST_DIR=$flaky_dist"

# Case 4: exhausted retries fail without touching GITHUB_ENV.
exhausted="$temp_dir/exhausted"
make_fixture "$exhausted"
exhausted_dist="$exhausted/runner-temp/libsodium-dist"
expect_failure run_prepare "$exhausted" CURL_ALWAYS_FAIL=1 LIBSODIUM_FETCH_MAX_ATTEMPTS=3 LIBSODIUM_FETCH_RETRY_DELAY_SECONDS=0
expect_no_part_files "$exhausted_dist"
expect_env_untouched "$exhausted/github-env"

# Case 5: drift guards. Any change to build.rs bytes fails the pinned SHA-256 check.
duplicate_msvc="$temp_dir/duplicate-msvc"
make_fixture "$duplicate_msvc"
{
  cat "$real_build_rs"
  printf '    let basename = "%s";\n' "$msvc_name"
} > "$duplicate_msvc/vendor/libsodium-sys-stable/build.rs"
expect_failure run_prepare "$duplicate_msvc"
expect_env_untouched "$duplicate_msvc/github-env"

block_commented="$temp_dir/block-commented"
make_fixture "$block_commented"
{
  printf '/*\n'
  cat "$real_build_rs"
  printf '*/\n'
} > "$block_commented/vendor/libsodium-sys-stable/build.rs"
expect_failure run_prepare "$block_commented"
expect_env_untouched "$block_commented/github-env"

commented_latest="$temp_dir/commented-latest"
make_fixture "$commented_latest"
write_mutated_build_rs "$commented_latest" 's|let basename = "LATEST";|// let basename = "LATEST";|'
expect_failure run_prepare "$commented_latest"
expect_env_untouched "$commented_latest/github-env"

suffixed_basename="$temp_dir/suffixed-basename"
make_fixture "$suffixed_basename"
write_mutated_build_rs "$suffixed_basename" "s|let basename = \"$msvc_name\";|let basename = \"$msvc_name-v2\";|"
expect_failure run_prepare "$suffixed_basename"
expect_env_untouched "$suffixed_basename/github-env"

missing_latest="$temp_dir/missing-latest"
make_fixture "$missing_latest"
rm -f "$missing_latest/vendor/libsodium-sys-stable/LATEST.tar.gz"
expect_failure run_prepare "$missing_latest"
expect_env_untouched "$missing_latest/github-env"

# Case 6: Windows export guards.
no_cygpath="$temp_dir/no-cygpath"
make_fixture "$no_cygpath"
expect_failure run_prepare "$no_cygpath" RUNNER_OS=Windows
expect_env_untouched "$no_cygpath/github-env"

cr_output="$temp_dir/cr-output"
make_fixture "$cr_output"
cat > "$cr_output/bin/cygpath" <<'EOF'
#!/usr/bin/env bash
printf 'C:\\temp\\libsodium-dist\r\n'
EOF
chmod +x "$cr_output/bin/cygpath"
run_prepare "$cr_output" RUNNER_OS=Windows
expect_env_line "$cr_output/github-env" 'SODIUM_DIST_DIR=C:\temp\libsodium-dist'
[[ $(wc -l < "$cr_output/github-env") -eq 1 ]] || fail 'CR-terminated cygpath output must produce exactly one env line'

multiline="$temp_dir/multiline"
make_fixture "$multiline"
cat > "$multiline/bin/cygpath" <<'EOF'
#!/usr/bin/env bash
printf 'line1\nline2\n'
EOF
chmod +x "$multiline/bin/cygpath"
expect_failure run_prepare "$multiline" RUNNER_OS=Windows
expect_env_untouched "$multiline/github-env"

# Case 7: unexpected CLI arguments and non-canonical retry settings are rejected before any side effect.
args="$temp_dir/args"
make_fixture "$args"
expect_status 2 run_prepare "$args" -- --foo
expect_status 2 run_prepare "$args" LIBSODIUM_FETCH_RETRY_DELAY_SECONDS=-1
expect_status 2 run_prepare "$args" LIBSODIUM_FETCH_RETRY_DELAY_SECONDS=08
expect_status 2 run_prepare "$args" LIBSODIUM_FETCH_RETRY_DELAY_SECONDS=00
expect_status 2 run_prepare "$args" LIBSODIUM_FETCH_RETRY_DELAY_SECONDS=31
expect_status 2 run_prepare "$args" LIBSODIUM_FETCH_MAX_ATTEMPTS=0
expect_status 2 run_prepare "$args" LIBSODIUM_FETCH_MAX_ATTEMPTS=05
expect_status 2 run_prepare "$args" LIBSODIUM_FETCH_MAX_ATTEMPTS=11
expect_status 2 run_prepare "$args" LIBSODIUM_FETCH_MAX_ATTEMPTS=99999999999999999999
expect_env_untouched "$args/github-env"

echo 'prepare-windows-libsodium tests passed'
