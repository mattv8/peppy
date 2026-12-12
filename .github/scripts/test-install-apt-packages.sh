#!/usr/bin/env bash

set -Eeuo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
installer="$script_dir/install-apt-packages.sh"
temp_dir=$(mktemp -d)
trap 'rm -rf "$temp_dir"' EXIT

real_path=$PATH
REAL_TIMEOUT=$(command -v timeout || command -v gtimeout || :)
export REAL_TIMEOUT

fake_bin="$temp_dir/bin"
mkdir "$fake_bin"
mkdir -p "$temp_dir/default-etc-apt/sources.list.d"
cat > "$temp_dir/default-etc-apt/sources.list.d/ubuntu.sources" <<'EOF'
Types: deb
URIs: http://archive.ubuntu.com/ubuntu/
Suites: noble noble-updates
Components: main universe
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
EOF
cat > "$fake_bin/mktemp" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
directory=$(/usr/bin/mktemp "$@")
printf '%s\n' "$directory" >> "$FAKE_SCOPED_LOG"
printf '%s\n' "$directory"
SH
chmod +x "$fake_bin/mktemp"
cat > "$fake_bin/timeout" <<'SH'
#!/usr/bin/env bash
run_with_timeout() {
if [[ -n "$REAL_TIMEOUT" ]]; then exec "$REAL_TIMEOUT" "$@"; fi
exec python3 - "$@" <<'PY'
import os, signal, subprocess, sys
args = sys.argv[1:]
while args and args[0].startswith('--'):
    args.pop(0)
seconds = float(args.pop(0).rstrip('s'))
process = subprocess.Popen(args, start_new_session=True)
def terminate(signum, _frame):
    try:
        os.killpg(process.pid, signum)
    except ProcessLookupError:
        pass
signal.signal(signal.SIGTERM, terminate)
try:
    status = process.wait(timeout=seconds)
except subprocess.TimeoutExpired:
    terminate(signal.SIGTERM, None)
    try:
        process.wait(timeout=15)
    except subprocess.TimeoutExpired:
        terminate(signal.SIGKILL, None)
        process.wait()
    sys.exit(124)
sys.exit(status if status >= 0 else 128 - status)
PY
}
run_with_timeout "$@"
SH
chmod +x "$fake_bin/timeout"
# Measurement calls (du) are not apt calls, so they are kept out of the sudo log.
cat > "$fake_bin/sudo" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
if [[ "$1" != du ]]; then
  printf '%s\n' "$*" >> "$FAKE_SUDO_LOG"
fi
exec "$@"
SH
cat > "$fake_bin/apt-get" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$FAKE_APT_LOG"
if [[ -n "${FAKE_APT_INSPECT_SOURCES:-}" ]]; then
  source_list='' source_parts=''
  args=("$@")
  for arg in "${args[@]}"; do
    case "$arg" in
      Dir::Etc::sourcelist=*) source_list=${arg#*=} ;;
      Dir::Etc::sourceparts=*) source_parts=${arg#*=} ;;
    esac
  done
  if [[ -n "$source_list" && -n "$source_parts" ]]; then
    python3 - "$source_list" "$source_parts" "$FAKE_APT_INSPECT_SOURCES" <<'PY'
import os, stat, sys
source_list, source_parts, snapshot = sys.argv[1:]
with open(snapshot, "w") as out:
    scoped_dir = os.path.dirname(source_list)
    print("directory=" + scoped_dir, file=out)
    for path in (scoped_dir, source_parts, source_list):
        print(os.path.basename(path) + " mode=" + format(stat.S_IMODE(os.stat(path).st_mode), "04o"), file=out)
    for name in sorted(os.listdir(source_parts)):
        print(name + " mode=" + format(stat.S_IMODE(os.stat(os.path.join(source_parts, name)).st_mode), "04o"), file=out)
        with open(os.path.join(source_parts, name)) as source:
            print("file-content " + name + ":", file=out)
            out.write(source.read())
    for name in sorted(os.listdir(scoped_dir)):
        if name.startswith("mirrors-") and name.endswith(".txt"):
            mirror_path = os.path.join(scoped_dir, name)
            print(name + " mode=" + format(stat.S_IMODE(os.stat(mirror_path).st_mode), "04o"), file=out)
            with open(mirror_path) as mirror:
                print("mirror-content " + name + ":", file=out)
                out.write(mirror.read())
    print("contents:", file=out)
    with open(source_list) as sources:
        out.write(sources.read())
PY
  fi
fi
while [[ "${1:-}" == -o ]]; do shift 2; done
bump() {
  local file="$FAKE_STATE/$1" count=0
  [[ -f "$file" ]] && count=$(<"$file")
  count=$((count + 1))
  printf '%s' "$count" > "$file"
  printf '%s' "$count"
}
# Plan letters, one per attempt: P = grow the phase directory then fail, F = fail without growth,
# S = succeed. Attempts past the end of a plan succeed.
plan_step() {
  local plan=$1 index=$2
  if ((index <= ${#plan})); then
    printf '%s' "${plan:index-1:1}"
  else
    printf S
  fi
}
grow() {
  local file="$FAKE_STATE/bytes-$1" bytes=0
  if [[ -f "$file" ]]; then bytes=$(<"$file"); fi
  printf '%s' "$((bytes + 1000))" > "$file"
}
case "$1" in
  update)
    attempt=$(bump update)
    if [[ "${FAKE_UPDATE_HANG_FIRST:-0}" == 1 && "$attempt" == 1 ]]; then
      sleep 30
    fi
    if [[ -n "${FAKE_UPDATE_PLAN:-}" ]]; then
      case "$(plan_step "$FAKE_UPDATE_PLAN" "$attempt")" in
        P) grow lists; exit 100 ;;
        F) exit 100 ;;
        *) exit 0 ;;
      esac
    fi
    if [[ -n "${FAKE_UPDATE_EXIT:-}" ]]; then
      exit "$FAKE_UPDATE_EXIT"
    fi
    ;;
  install)
    if [[ " $* " == *" --download-only "* ]]; then
      attempt=$(bump download)
      if [[ -n "${FAKE_DOWNLOAD_PLAN:-}" ]]; then
        case "$(plan_step "$FAKE_DOWNLOAD_PLAN" "$attempt")" in
          P) grow archives; exit 124 ;;
          F) exit 124 ;;
          *) exit 0 ;;
        esac
      fi
      if [[ -n "${FAKE_DOWNLOAD_FAIL_TIMES:-}" && "$attempt" -le "$FAKE_DOWNLOAD_FAIL_TIMES" ]]; then
        exit 1
      fi
    elif [[ -n "${FAKE_INSTALL_EXIT:-}" ]]; then
      exit "$FAKE_INSTALL_EXIT"
    fi
    ;;
  *)
    exit 97
    ;;
esac
SH
# Reports the per-directory byte count the fake apt-get grows; FAKE_DU_MODE simulates du that prints nothing or fails.
cat > "$fake_bin/du" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
dir="${*: -1}"
case "${FAKE_DU_MODE:-normal}" in
  silent) exit 0 ;;
  fail) exit 1 ;;
esac
bytes=0
file="$FAKE_STATE/bytes-$(basename "$dir")"
if [[ -f "$file" ]]; then bytes=$(<"$file"); fi
printf '%s\t%s\n' "$bytes" "$dir"
SH
cat > "$fake_bin/dpkg-query" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${FAKE_ALL_INSTALLED:-0}" == 1 ]]; then
  printf 'installed'
else
  printf 'not-installed'
fi
SH
chmod +x "$fake_bin/sudo" "$fake_bin/apt-get" "$fake_bin/du" "$fake_bin/dpkg-query"

apt_options='-o Acquire::Retries=3 -o Acquire::http::Timeout=30 -o Acquire::https::Timeout=30 -o DPkg::Lock::Timeout=120'
packages=(build-essential pkg-config libssl-dev)
package_list="${packages[*]}"
update_call="$apt_options update"
download_call="$apt_options install --yes --download-only $package_list"
install_call="$apt_options install --yes $package_list"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

expect_text() {
  local actual=$1 expected=$2 message=$3
  if [[ "$actual" != "$expected" ]]; then
    printf 'expected:\n%s\nactual:\n%s\n' "$expected" "$actual" >&2
    fail "$message"
  fi
}

expect_status() {
  local expected=$1 message=$2
  if [[ "$last_status" != "$expected" ]]; then
    fail "$message (exit $last_status, expected $expected): $(cat "$case_dir/err")"
  fi
}

# Runs the installer with a fresh fake state. Extra environment assignments are passed in
# the caller's CASE_ENV array; installer arguments follow the case name.
run_installer() {
  local name=$1
  shift
  case_dir="$temp_dir/$name"
  mkdir -p "$case_dir/state"
  : > "$case_dir/sudo.log"
  : > "$case_dir/apt.log"
  : > "$case_dir/scoped.log"
  local start=$SECONDS
  set +e
  env PATH="$fake_bin:$real_path" \
    FAKE_SUDO_LOG="$case_dir/sudo.log" \
    FAKE_APT_LOG="$case_dir/apt.log" \
    FAKE_STATE="$case_dir/state" \
    FAKE_SCOPED_LOG="$case_dir/scoped.log" \
    FAKE_APT_INSPECT_SOURCES="$case_dir/snapshot" \
    PEPPY_APT_RETRY_PAUSE_SECONDS=0 \
    PEPPY_APT_UPDATE_SECONDS=1 \
    PEPPY_APT_DOWNLOAD_SECONDS=2 \
    PEPPY_APT_ETC_DIR="$temp_dir/default-etc-apt" \
    ${CASE_ENV[@]+"${CASE_ENV[@]}"} \
    bash "$installer" "$@" >"$case_dir/out" 2>"$case_dir/err"
  last_status=$?
  set -e
  elapsed=$((SECONDS - start))
  CASE_ENV=()
  normalize_scoped_calls
}

normalize_scoped_calls() {
  local directory scoped_options line
  directory=$(cat "$case_dir/scoped.log")
  if [[ -s "$case_dir/apt.log" && -z "$directory" ]]; then
    fail 'apt must not run without a scoped source directory'
  fi
  if [[ -n "$directory" ]]; then
    [[ ! -e "$directory" ]] || fail 'scoped source directory must be removed'
    scoped_options="-o Dir::Etc::sourcelist=$directory/sources.list -o Dir::Etc::sourceparts=$directory/sources.list.d"
    while IFS= read -r line; do
      [[ "$line" == *"$scoped_options"* ]] || fail 'every apt invocation must use scoped sources'
    done < "$case_dir/apt.log"
    python3 - "$case_dir/apt.log" "$case_dir/sudo.log" "$scoped_options" <<'PY'
import sys
for name in sys.argv[1:3]:
    with open(name) as file:
        text = file.read()
    with open(name, "w") as file:
        file.write(text.replace(sys.argv[3] + " ", ""))
PY
  fi
}

# Prints one download-only call per requested attempt.
downloads() {
  local count=$1 index
  for ((index = 0; index < count; index++)); do
    printf '%s\n' "$download_call"
  done
}

# Runs one case in a subshell so a failing case is reported without hiding the others.
failed_cases=0
run_case() {
  local name=$1
  shift
  if ("$@"); then
    echo "ok: $name"
  else
    echo "FAIL: $name"
    failed_cases=$((failed_cases + 1))
  fi
}

case_defaults_bound_each_phase() {
  local case_dir="$temp_dir/defaults"
  mkdir -p "$case_dir/state"
  : > "$case_dir/sudo.log"
  : > "$case_dir/apt.log"
  : > "$case_dir/scoped.log"
  set +e
  env -u PEPPY_APT_UPDATE_SECONDS -u PEPPY_APT_DOWNLOAD_SECONDS -u PEPPY_APT_ATTEMPTS -u PEPPY_APT_RETRY_PAUSE_SECONDS \
    PATH="$fake_bin:$real_path" \
    FAKE_SUDO_LOG="$case_dir/sudo.log" \
    FAKE_APT_LOG="$case_dir/apt.log" \
    FAKE_STATE="$case_dir/state" \
    FAKE_SCOPED_LOG="$case_dir/scoped.log" \
    FAKE_APT_INSPECT_SOURCES="$case_dir/snapshot" \
    PEPPY_APT_ETC_DIR="$temp_dir/default-etc-apt" \
    bash "$installer" "${packages[@]}" >"$case_dir/out" 2>"$case_dir/err"
  local status=$?
  set -e
  if ((status != 0)); then
    fail "the default-tunable path must succeed (exit $status): $(cat "$case_dir/err")"
  fi
  normalize_scoped_calls
  expect_text "$(cat "$case_dir/sudo.log")" "timeout --kill-after=15s 120s apt-get $update_call
timeout --kill-after=15s 600s apt-get $download_call
apt-get $install_call" 'the default bounds must be 120 s for the index refresh and 600 s for the download'
}

make_runner_sources() {
  mkdir -p "$1/sources.list.d"
  echo '# runner sources' > "$1/sources.list"
  cat > "$1/sources.list.d/ubuntu.sources" <<'EOF'
Types: deb
URIs: http://azure.archive.ubuntu.com/ubuntu/
 https://packages.microsoft.com/ubuntu/24.04/prod
Suites: noble
Components: main
EOF
  printf 'Types: deb\nURIs: https://packages.microsoft.com/ubuntu/\n' > "$1/sources.list.d/vendor.sources"
  printf 'Types: deb\nURIs: http://old-releases.ubuntu.com/ubuntu/\nSuites: noble\nComponents: main\n' > "$1/sources.list.d/old mirror.sources"
  echo 'deb http://old-releases.ubuntu.com/ubuntu noble main' > "$1/sources.list.d/.hidden.list"
  echo 'deb http://old-releases.ubuntu.com/ubuntu noble main' > "$1/sources.list.d/backup+mirror.list"
  echo vendor > "$1/sources.list.d/microsoft-prod.list"
  echo vendor > "$1/sources.list.d/github-cli.list"
}

assert_scoped_calls_and_cleanup() {
  local snapshot=$1 directory
  directory=$(sed -n 's/^directory=//p' "$snapshot")
  [[ -n "$directory" && ! -e "$directory" ]] || fail 'scoped source directory must be removed'
  expect_text "$(cat "$case_dir/apt.log")" "$update_call
$download_call
$install_call" 'all phases must use the scoped sources'
}

case_runner_sources() {
  local etc="$temp_dir/runner-etc" snapshot="$temp_dir/runner-snapshot"
  make_runner_sources "$etc"
  CASE_ENV=("PEPPY_APT_ETC_DIR=$etc" "FAKE_APT_INSPECT_SOURCES=$snapshot")
  run_installer runner "${packages[@]}"
  expect_status 0 'runner sources must succeed'
  assert_scoped_calls_and_cleanup "$snapshot"
  grep -Eq '^peppy-apt-sources\..* mode=0755$' "$snapshot" || fail 'scoped directory mode'
  grep -Fxq 'sources.list.d mode=0755' "$snapshot" || fail 'sourceparts mode'
  grep -Fxq 'sources.list mode=0644' "$snapshot" || fail 'sourcelist mode'
  grep -Fxq 'official.sources mode=0644' "$snapshot" || fail 'official sources mode'
  grep -Fxq 'URIs: http://azure.archive.ubuntu.com/ubuntu/' "$snapshot" || fail 'only official URI must remain'
  ! grep -Eq 'microsoft|github|old-releases' < <(sed '1d' "$snapshot") || fail 'vendor and ignored sources must be excluded'
  expect_text "$(sed -n '/^contents:$/,$p' "$snapshot")" 'contents:' 'legacy sources must be empty'
}

case_legacy_sources() {
  local etc="$temp_dir/legacy-etc" snapshot="$temp_dir/legacy-snapshot"
  mkdir -p "$etc/sources.list.d"
  cat > "$etc/sources.list" <<'EOF'
deb http://azure.archive.ubuntu.com/ubuntu noble main
deb-src [arch=amd64 signed-by=/usr/share/keyrings/distro.gpg] https://deb.debian.org/debian stable main
deb [arch=amd64] https://packages.microsoft.com/ubuntu/22.04/prod jammy main
# deb http://archive.ubuntu.com/ubuntu noble main
EOF
  echo vendor > "$etc/sources.list.d/microsoft-prod.list"
  echo 'deb https://security.ubuntu.com/ubuntu noble-security main # comment' > "$etc/sources.list.d/security.list"
  CASE_ENV=("PEPPY_APT_ETC_DIR=$etc" "FAKE_APT_INSPECT_SOURCES=$snapshot")
  run_installer legacy "${packages[@]}"
  expect_status 0 'legacy sources must succeed'
  assert_scoped_calls_and_cleanup "$snapshot"
  expect_text "$(sed -n '/^contents:$/,$p' "$snapshot")" "contents:
deb http://azure.archive.ubuntu.com/ubuntu noble main
deb-src [arch=amd64 signed-by=/usr/share/keyrings/distro.gpg] https://deb.debian.org/debian stable main
deb https://security.ubuntu.com/ubuntu noble-security main" 'only official active lines are staged'
  ! grep -Eq 'microsoft|github' < <(sed '1d' "$snapshot") || fail 'vendor files must be excluded'
}

case_no_official_sources() {
  local kind etc
  for kind in empty vendor ignored mirror_vendor mirror_missing; do
    etc="$temp_dir/no-sources-$kind"
    mkdir -p "$etc/sources.list.d"
    if [[ "$kind" == vendor ]]; then
      printf 'Types: deb\nURIs: https://packages.microsoft.com/ubuntu/\n' > "$etc/sources.list.d/vendor.sources"
      echo 'deb https://packages.microsoft.com/ubuntu/ noble main' > "$etc/sources.list"
    elif [[ "$kind" == ignored ]]; then
      printf 'Types: deb\nURIs: http://old-releases.ubuntu.com/ubuntu/\nSuites: noble\nComponents: main\n' > "$etc/sources.list.d/old mirror.sources"
      echo 'deb http://old-releases.ubuntu.com/ubuntu noble main' > "$etc/sources.list.d/.hidden.list"
      echo 'deb http://old-releases.ubuntu.com/ubuntu noble main' > "$etc/sources.list.d/backup+mirror.list"
    elif [[ "$kind" == mirror_vendor ]]; then
      printf 'https://packages.microsoft.com/ubuntu/\n' > "$etc/vendor-mirrors.txt"
      printf 'Types: deb\nURIs: mirror+file:%s/vendor-mirrors.txt\nSuites: noble\nComponents: main\n' "$etc" > "$etc/sources.list.d/ubuntu.sources"
    elif [[ "$kind" == mirror_missing ]]; then
      printf 'Types: deb\nURIs: mirror+file:%s/does-not-exist.txt\nSuites: noble\nComponents: main\n' "$etc" > "$etc/sources.list.d/ubuntu.sources"
    fi
    CASE_ENV=("PEPPY_APT_ETC_DIR=$etc")
    run_installer "no-sources-$kind" "${packages[@]}"
    expect_status 2 'missing official sources must fail closed'
    grep -Fq "::error::no official Ubuntu or Debian apt archive sources found under $etc" "$case_dir/err" || fail 'missing sources error'
    expect_text "$(cat "$case_dir/sudo.log")" '' 'no sudo calls without official sources'
    expect_text "$(cat "$case_dir/apt.log")" '' 'no apt calls without official sources'
    [[ -s "$case_dir/scoped.log" ]] || fail 'scoped directory must have been created and cleaned'
  done
}

case_mirror_file_sources() {
  local etc="$temp_dir/mirror-etc" snapshot="$temp_dir/mirror-snapshot" directory
  mkdir -p "$etc/sources.list.d"
  cat > "$etc/apt-mirrors.txt" <<'EOF'
http://us-west-2.ec2.archive.ubuntu.com/ubuntu/	priority:1
# ignored comment
https://packages.microsoft.com/ubuntu/24.04/prod
http://archive.ubuntu.com/ubuntu/
EOF
  printf 'https://packages.microsoft.com/ubuntu/\n' > "$etc/vendor-mirrors.txt"
  cat > "$etc/sources.list.d/ubuntu.sources" <<EOF
Types: deb
URIs: mirror+file:$etc/apt-mirrors.txt mirror+file:$etc/vendor-mirrors.txt
Suites: noble noble-updates
Components: main
EOF
  printf 'deb mirror+file:%s/apt-mirrors.txt noble-backports main\n' "$etc" > "$etc/sources.list"
  CASE_ENV=("PEPPY_APT_ETC_DIR=$etc" "FAKE_APT_INSPECT_SOURCES=$snapshot")
  run_installer mirror "${packages[@]}"
  expect_status 0 'mirror+file official sources must succeed'
  assert_scoped_calls_and_cleanup "$snapshot"
  directory=$(sed -n 's/^directory=//p' "$snapshot")
  grep -Fxq 'mirrors-0.txt mode=0644' "$snapshot" || fail 'staged mirror file mode'
  grep -Fxq "URIs: mirror+file:$directory/mirrors-0.txt" "$snapshot" || fail 'official.sources must point to staged mirror file'
  grep -Fxq "deb mirror+file:$directory/mirrors-0.txt noble-backports main" "$snapshot" || fail 'legacy source must reuse staged mirror file'
  grep -Fxq $'http://us-west-2.ec2.archive.ubuntu.com/ubuntu/\tpriority:1' "$snapshot" || fail 'ec2 official mirror line must be preserved'
  grep -Fxq 'http://archive.ubuntu.com/ubuntu/' "$snapshot" || fail 'official ubuntu mirror line must be preserved'
  ! grep -Eq 'microsoft|vendor-mirrors' < <(sed '1d' "$snapshot") || fail 'vendor mirrors must be excluded'
  [[ ! -e "$directory" ]] || fail 'staged mirror directory must be cleaned up'
}

case_cleanup_on_failure() {
  local etc="$temp_dir/failing-etc" snapshot="$temp_dir/failing-snapshot" directory
  make_runner_sources "$etc"
  CASE_ENV=("PEPPY_APT_ETC_DIR=$etc" "FAKE_APT_INSPECT_SOURCES=$snapshot" FAKE_UPDATE_EXIT=100)
  run_installer scoped-failure "${packages[@]}"
  expect_status 100 'failed update must propagate status'
  directory=$(sed -n 's/^directory=//p' "$snapshot")
  [[ -n "$directory" && ! -e "$directory" ]] || fail 'scoped sources must be removed on failure'
}

run_case 'runner sources are scoped' case_runner_sources
run_case 'legacy sources are filtered' case_legacy_sources
run_case 'mirror+file sources are filtered and staged' case_mirror_file_sources
run_case 'missing official sources fail closed' case_no_official_sources
run_case 'scoped sources are cleaned up on failure' case_cleanup_on_failure

case_download_progress_survives_five_timeouts() {
  CASE_ENV=(FAKE_DOWNLOAD_PLAN=PPPPP)
  run_installer download-progress "${packages[@]}"
  expect_status 0 'a download that makes progress on every timed-out attempt must keep going until it succeeds'
  expect_text "$(cat "$case_dir/apt.log")" "$(printf '%s\n' "$update_call"; downloads 6; printf '%s\n' "$install_call")" 'five progressing download timeouts must be followed by six download-only calls and one final install'
  grep -Fq 'after making progress' "$case_dir/err" || fail 'a progressing attempt must emit a progress warning'
}

case_download_stagnant_attempts_fail() {
  CASE_ENV=(FAKE_DOWNLOAD_PLAN=FFF)
  run_installer download-stagnant "${packages[@]}"
  expect_status 124 'three consecutive download attempts without progress must exit with the last status'
  expect_text "$(cat "$case_dir/apt.log")" "$(printf '%s\n' "$update_call"; downloads 3)" 'three stagnant download attempts must make exactly three download-only calls and never install'
  grep -Fq '::error::apt-get package download failed after 3 consecutive attempts without progress; last exit status 124' "$case_dir/err" || fail 'a stagnant download must report the consecutive-stagnation error'
}

case_progress_resets_stagnation_counter() {
  CASE_ENV=(FAKE_DOWNLOAD_PLAN=FFPFFS)
  run_installer download-reset "${packages[@]}"
  expect_status 0 'a progressing attempt must reset the stagnation counter so the download can succeed'
  expect_text "$(cat "$case_dir/apt.log")" "$(printf '%s\n' "$update_call"; downloads 6; printf '%s\n' "$install_call")" 'stagnant, progressing, stagnant, then success must make six download-only calls and one final install'
}

case_index_progress_uses_lists_directory() {
  CASE_ENV=(FAKE_UPDATE_PLAN=PFFF)
  run_installer index-progress "${packages[@]}"
  expect_status 100 'three consecutive index refreshes without progress must exit with the last status'
  expect_text "$(cat "$case_dir/apt.log")" "$(printf '%s\n' "$update_call" "$update_call" "$update_call" "$update_call")" 'a progressing index refresh must not count, so four update calls and no download or install'
  grep -Fq '::error::apt-get index refresh failed after 3 consecutive attempts without progress; last exit status 100' "$case_dir/err" || fail 'a stagnant index refresh must report the consecutive-stagnation error'
}

case_unmeasurable_progress_counts_as_stagnant() {
  local mode
  for mode in silent fail; do
    CASE_ENV=("FAKE_DU_MODE=$mode" FAKE_DOWNLOAD_PLAN=FFF)
    run_installer "du-$mode" "${packages[@]}"
    expect_status 124 "a du that prints nothing or fails ($mode) must be treated as zero bytes"
    expect_text "$(cat "$case_dir/apt.log")" "$(printf '%s\n' "$update_call"; downloads 3)" "a du that prints nothing or fails ($mode) must not stop the stagnation rule"
    grep -Fq '3 consecutive attempts without progress' "$case_dir/err" || fail "a du that is $mode must report the stagnation error"
  done
}

run_case 'defaults bound each phase at 120 s and 600 s' case_defaults_bound_each_phase
run_case 'download that progresses past five timeouts still succeeds' case_download_progress_survives_five_timeouts
run_case 'three stagnant download attempts fail' case_download_stagnant_attempts_fail
run_case 'progress resets the stagnation counter' case_progress_resets_stagnation_counter
run_case 'index refresh uses the lists directory for progress' case_index_progress_uses_lists_directory
run_case 'unmeasurable progress is treated as zero bytes' case_unmeasurable_progress_counts_as_stagnant

CASE_ENV=(FAKE_ALL_INSTALLED=1)
run_installer already-installed "${packages[@]}"
expect_status 0 'an installed package set must succeed without apt'
expect_text "$(cat "$case_dir/sudo.log")" '' 'an installed package set must not call sudo'
expect_text "$(cat "$case_dir/apt.log")" '' 'an installed package set must not call apt-get'
expect_text "$(cat "$case_dir/scoped.log")" '' 'an installed package set must not stage sources'

run_installer healthy "${packages[@]}"
expect_status 0 'the healthy path must succeed'
expect_text "$(cat "$case_dir/apt.log")" "$update_call
$download_call
$install_call" 'the healthy path must refresh, download, then install with the exact apt arguments'
expect_text "$(cat "$case_dir/sudo.log")" "timeout --kill-after=15s 1s apt-get $update_call
timeout --kill-after=15s 2s apt-get $download_call
apt-get $install_call" 'every apt-get call must go through sudo, with timeout wrapping apt-get for the bounded phases only'

run_installer strict --strict-index "${packages[@]}"
expect_status 0 'the strict healthy path must succeed'
expect_text "$(cat "$case_dir/apt.log")" "$apt_options update --error-on=any
$download_call
$install_call" '--strict-index must add --error-on=any to the index refresh only'

CASE_ENV=(FAKE_UPDATE_EXIT=100)
run_installer update-always-fails --strict-index "${packages[@]}"
expect_status 100 'a repeatedly failing index refresh must exit with the last attempt status'
expect_text "$(cat "$case_dir/apt.log")" "$apt_options update --error-on=any
$apt_options update --error-on=any
$apt_options update --error-on=any" 'a failing index refresh must make exactly three attempts and never install'
grep -Fq '::error::' "$case_dir/err" || fail 'a failed index refresh must emit an error annotation'

CASE_ENV=(FAKE_UPDATE_HANG_FIRST=1)
run_installer update-hangs "${packages[@]}"
expect_status 0 'a hung index refresh must be retried and succeed'
expect_text "$(cat "$case_dir/apt.log")" "$update_call
$update_call
$download_call
$install_call" 'a timed-out index refresh must be retried before downloading'
if ((elapsed >= 20)); then
  fail "a hung index refresh must be killed by its bound, not wait for the fake sleep (took ${elapsed}s)"
fi

CASE_ENV=(FAKE_DOWNLOAD_FAIL_TIMES=1)
run_installer download-fails-once "${packages[@]}"
expect_status 0 'a download that fails once must be retried and succeed'
expect_text "$(cat "$case_dir/apt.log")" "$update_call
$download_call
$download_call
$install_call" 'a retried download must be followed by exactly one final install'

CASE_ENV=(FAKE_DOWNLOAD_FAIL_TIMES=99)
run_installer download-always-fails "${packages[@]}"
expect_status 1 'a download that always fails must propagate its exit status'
expect_text "$(cat "$case_dir/apt.log")" "$update_call
$download_call
$download_call
$download_call" 'a download that always fails must never reach the final install'

CASE_ENV=(FAKE_INSTALL_EXIT=42)
run_installer install-fails "${packages[@]}"
expect_status 42 'a failing final install must propagate its exit status'

run_installer no-packages
expect_status 2 'no packages must be a usage error'
grep -Fq 'usage:' "$case_dir/err" || fail 'a usage error must print usage'
expect_text "$(cat "$case_dir/apt.log")" '' 'a usage error must not call apt-get'

run_installer unknown-option --include-third-party-sources "${packages[@]}"
expect_status 2 'an unknown option must be a usage error'
expect_text "$(cat "$case_dir/apt.log")" '' 'an unknown option must not call apt-get'

CASE_ENV=(PEPPY_APT_UPDATE_SECONDS=abc)
run_installer invalid-update-seconds "${packages[@]}"
expect_status 2 'a non-integer update bound must be rejected'
grep -Fq 'PEPPY_APT_UPDATE_SECONDS' "$case_dir/err" || fail 'an invalid update bound must name its variable'
expect_text "$(cat "$case_dir/apt.log")" '' 'an invalid tunable must not call apt-get'

CASE_ENV=(PEPPY_APT_ATTEMPTS=0)
run_installer zero-attempts "${packages[@]}"
expect_status 2 'a zero attempt count must be rejected'
expect_text "$(cat "$case_dir/apt.log")" '' 'an invalid attempt count must not call apt-get'

if ((failed_cases > 0)); then
  echo "$failed_cases install-apt-packages case(s) failed" >&2
  exit 1
fi
echo 'install-apt-packages tests passed'
