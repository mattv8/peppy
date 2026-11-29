#!/usr/bin/env bash
# Smoke-tests built dev.peppy.mobile APKs on one local emulator (API 37+): link sweep, cold start, listener bind.
# The link sweep detects classes that fail to link (e.g. final-method overrides), not bytecode verification
# errors, which surface only on the code paths the cold start and listener bind actually run.
# Usage: smoke-android-apk.sh <emulator-serial> <apk> [<apk> ...]
# Env: ANDROID_HOME or ANDROID_SDK_ROOT, JAVA_HOME. Test seams: PEPPY_SMOKE_START_WAIT_SECONDS (15),
#      PEPPY_SMOKE_LISTENER_WAIT_SECONDS (10), and tool overrides ADB, AAPT2, D8, JAVAC, ANDROID_JAR.
# Exit: 0 all APKs passed, 1 refused or failed, 2 usage.
set -euo pipefail
export LC_ALL=C

package=dev.peppy.mobile
listener_component=dev.peppy.mobile/dev.peppy.mobile.NotificationMirrorService
device_jar=/data/local/tmp/peppy-linksweep.jar
device_apk=/data/local/tmp/peppy-smoke.apk
min_sdk=37
start_wait=${PEPPY_SMOKE_START_WAIT_SECONDS:-15}
listener_wait=${PEPPY_SMOKE_LISTENER_WAIT_SECONDS:-10}
sdk_root=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
sweep_dir=$script_dir/android-link-sweep
allow_list=$sweep_dir/known-link-failures.txt
# Crash-buffer block header of our own app; another package's crash must not fail this run.
crash_pattern='Process: dev\.peppy\.mobile,'
# A crash or ANR row for our process in exit-info (the app was reinstalled, so every row is this run's).
exit_pattern='process=dev\.peppy\.mobile[^ ]* reason=(4 \(APP CRASH\(EXCEPTION\)\)|5 \(APP CRASH\(NATIVE\)\)|6 \(ANR\)|7 \(INITIALIZATION FAILURE\))'
main_pattern='LinkageError|VerifyError|IncompatibleClassChangeError|NoSuchMethodError|AbstractMethodError|FATAL EXCEPTION'
# system_server logs ANRs of a still-alive process in the system buffer.
anr_pattern='ANR in dev\.peppy\.mobile'
sweep_summary_pattern='^SWEEP listed=([0-9]+) loaded=([0-9]+) failed=([0-9]+) skipped=([0-9]+)$'
# Prints component class names from `aapt2 dump xmltree` output: activity, service, receiver and provider only.
# shellcheck disable=SC2016 # awk program, deliberately not shell-expanded
component_awk='
/^ *A: package="/ && pkg == "" {
  pkg = $0
  sub(/^ *A: package="/, "", pkg)
  sub(/".*$/, "", pkg)
  next
}
/E: (activity|service|receiver|provider) \(line=/ { pending = 1; next }
/E: / { pending = 0 }
pending && /android:name\(0x01010003\)="/ {
  name = $0
  sub(/^.*android:name\(0x01010003\)="/, "", name)
  sub(/".*$/, "", name)
  if (name ~ /^\./) {
    name = pkg name
  } else if (name !~ /\./) {
    name = pkg "." name
  }
  print name
  pending = 0
}
'

current_apk=
device_dirty=0
seen_pids=" "
app_pid=
components=()
work=
adb=
aapt2=
d8=
javac=
android_jar=
allowed_file=

usage() {
  printf 'usage: smoke-android-apk.sh <emulator-serial> <apk> [<apk> ...]\n' >&2
  exit 2
}

die() {
  printf 'smoke error: %s\n' "$*" >&2
  exit 1
}

fail() {
  printf 'smoke failed: %s: %s\n' "$current_apk" "$*" >&2
  exit 1
}

print_evidence() {
  head -n 40 "$1" >&2
}

# Best effort device state for a device failure; every probe may fail without stopping the run.
print_device_state() {
  {
    printf 'device state:\n'
    printf 'sys.boot_completed=%s\n' "$(device_prop sys.boot_completed || true)"
    printf 'user 0 state=%s\n' "$(adb_serial shell am get-started-user-state 0 2>/dev/null | tr -d '\r' || true)"
    printf 'system_server pid=%s\n' "$(adb_serial shell pidof system_server 2>/dev/null | tr -d '\r' || true)"
    adb_serial logcat -b system -b crash -d 2>/dev/null | tr -d '\r' | tail -n 80 || true
  } >&2 || true
}

# Prints the device state, then fails like fail.
fail_device() {
  print_device_state
  fail "$@"
}

adb_serial() {
  "$adb" -s "$serial" "$@"
}

device_prop() {
  adb_serial shell getprop "$1" | tr -d '\r'
}

read_pid() {
  adb_serial shell pidof "$package" 2>/dev/null | tr -d '\r' || true
}

remember_pid() {
  seen_pids="$seen_pids$1 "
}

newest_build_tool() {
  local tool=$1 dir
  while IFS= read -r dir; do
    if [ -x "$dir/$tool" ]; then
      printf '%s\n' "$dir/$tool"
      return 0
    fi
  done < <(find "$sdk_root/build-tools/" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | sort -V -r)
  return 1
}

newest_android_jar() {
  find "$sdk_root/platforms/" -mindepth 2 -maxdepth 2 -name android.jar 2>/dev/null | sort -V -r | sed -n '1p' || true
}

find_javac() {
  if [ -n "${JAVA_HOME:-}" ] && [ -x "$JAVA_HOME/bin/javac" ]; then
    printf '%s\n' "$JAVA_HOME/bin/javac"
  else
    command -v javac || true
  fi
}

require_executable() {
  if [ -z "$2" ] || [ ! -x "$2" ]; then
    die "$1 not found: ${2:-<unset>}; set ANDROID_HOME or ANDROID_SDK_ROOT, or the override variable"
  fi
}

resolve_tools() {
  adb=${ADB:-$sdk_root/platform-tools/adb}
  aapt2=${AAPT2:-$(newest_build_tool aapt2 || true)}
  d8=${D8:-$(newest_build_tool d8 || true)}
  android_jar=${ANDROID_JAR:-$(newest_android_jar)}
  javac=${JAVAC:-$(find_javac)}
  require_executable adb "$adb"
  require_executable aapt2 "$aapt2"
  require_executable d8 "$d8"
  require_executable javac "$javac"
  [ -f "$android_jar" ] || die "android.jar not found: ${android_jar:-<unset>}; set ANDROID_HOME or ANDROID_JAR"
}

# Runs before anything touches the device: only QEMU emulators at or above the minimum API level pass.
guard_device() {
  local qemu boot sdk
  [[ $serial =~ ^emulator-[0-9]+$ ]] || die "refusing '$serial': only emulator-<port> serials are smoke-tested"
  qemu=$(device_prop ro.kernel.qemu) || die "cannot read properties from $serial"
  boot=$(device_prop ro.boot.qemu) || die "cannot read properties from $serial"
  if [ "$qemu" != 1 ] && [ "$boot" != 1 ]; then
    die "refusing $serial: not a QEMU emulator (ro.kernel.qemu='$qemu', ro.boot.qemu='$boot')"
  fi
  sdk=$(device_prop ro.build.version.sdk) || die "cannot read properties from $serial"
  if ! [[ $sdk =~ ^[0-9]+$ ]] || [ "$sdk" -lt "$min_sdk" ]; then
    die "refusing $serial: API level '$sdk' is below $min_sdk"
  fi
}

compile_link_sweep() {
  local classes=$work/linksweep-classes
  mkdir -p "$classes"
  "$javac" --release 8 -cp "$android_jar" -d "$classes" "$sweep_dir/LinkSweep.java" ||
    die "javac failed for LinkSweep.java"
  "$d8" --min-api 26 --lib "$android_jar" --output "$work/linksweep.jar" "$classes/LinkSweep.class" ||
    die "d8 failed for LinkSweep"
}

collect_allowed_names() {
  [ -f "$allow_list" ] || die "allow-list not found: $allow_list"
  allowed_file=$work/allowed.txt
  awk '!/^[[:space:]]*(#|$)/ { print $1 }' "$allow_list" >"$allowed_file"
}

# Sum of class_defs_size (uint32 LE at offset 96) over every root classes*.dex of the APK.
host_class_count() {
  python3 -c '
import re
import struct
import sys
import zipfile

CLASS_DEFS_SIZE_OFFSET = 96
total = 0
found = 0
with zipfile.ZipFile(sys.argv[1]) as archive:
    for name in archive.namelist():
        if not re.fullmatch(r"classes[0-9]*\.dex", name):
            continue
        with archive.open(name) as dex:
            header = dex.read(CLASS_DEFS_SIZE_OFFSET + 4)
        if len(header) != CLASS_DEFS_SIZE_OFFSET + 4 or header[:4] != b"dex\n":
            sys.exit("not a dex file: " + name)
        total += struct.unpack_from("<I", header, CLASS_DEFS_SIZE_OFFSET)[0]
        found += 1
if found == 0:
    sys.exit("no classes*.dex in APK")
print(total)
' "$1"
}

load_components() {
  local apk=$1 run=$2 name
  "$aapt2" dump xmltree --file AndroidManifest.xml "$apk" | tr -d '\r' >"$run/manifest.txt" ||
    fail "aapt2 could not read AndroidManifest.xml"
  awk "$component_awk" "$run/manifest.txt" >"$run/components.txt"
  components=()
  while IFS= read -r name; do
    [[ $name =~ ^[A-Za-z_][A-Za-z0-9_.$]*$ ]] || fail "unsupported manifest component name: $name"
    components+=("$name")
  done <"$run/components.txt"
  [ "${#components[@]}" -gt 0 ] || fail "manifest declares no activity, service, receiver or provider"
}

reset_device() {
  local apk=$1 run=$2
  adb_serial uninstall "$package" >/dev/null 2>&1 || true
  adb_serial logcat -b main -b system -b crash -c || fail "could not clear the logcat buffers"
  if ! adb_serial install -r -g "$apk" >"$run/install.txt" 2>&1 || ! grep -q '^Success' "$run/install.txt"; then
    print_evidence "$run/install.txt"
    fail_device "install failed"
  fi
}

push_artifacts() {
  adb_serial push "$work/linksweep.jar" "$device_jar" >/dev/null 2>&1 || fail "push of LinkSweep failed"
  adb_serial push "$1" "$device_apk" >/dev/null 2>&1 || fail "push of the APK failed"
}

check_sweep_summary() {
  local out=$1 expected=$2 count summary
  count=$(grep -c '^SWEEP ' "$out" || true)
  [ "$count" = 1 ] || fail "sweep summary line missing or repeated (found $count)"
  summary=$(grep '^SWEEP ' "$out")
  [[ $summary =~ $sweep_summary_pattern ]] || fail "malformed sweep summary: $summary"
  local listed=${BASH_REMATCH[1]} loaded=${BASH_REMATCH[2]} failed=${BASH_REMATCH[3]} skipped=${BASH_REMATCH[4]}
  [ "$listed" -eq "$expected" ] ||
    fail "sweep listed $listed classes but the APK's dex headers declare $expected"
  [ $((loaded + failed + skipped)) -eq "$listed" ] ||
    fail "sweep counts do not add up: $summary"
  [ $((skipped * 100)) -le "$listed" ] ||
    fail "too many skipped classes: $skipped of $listed (limit 1%)"
  printf 'link sweep: %s\n' "${summary#SWEEP }"
}

check_link_failures() {
  local out=$1 run=$2 line name unexpected=""
  grep '^LINK_FAIL ' "$out" >"$run/link-fail.txt" || true
  : >"$run/unexpected-link-fail.txt"
  while IFS= read -r line; do
    name=${line#LINK_FAIL }
    name=${name%% *}
    if ! grep -Fxq "$name" "$allowed_file"; then
      printf '%s\n' "$line" >>"$run/unexpected-link-fail.txt"
      [ -n "$unexpected" ] || unexpected=$name
    fi
  done <"$run/link-fail.txt"
  if [ -n "$unexpected" ]; then
    print_evidence "$run/unexpected-link-fail.txt"
    fail "unexpected link failure: $unexpected"
  fi
  report_stale_allowances "$out"
}

report_stale_allowances() {
  local name
  while IFS= read -r name; do
    grep -Fq "LINK_FAIL $name " "$1" ||
      printf 'note: allow-listed class %s did not fail to link in this APK\n' "$name" >&2
  done <"$allowed_file"
}

check_components() {
  local out=$1 run=$2 name ok_count
  grep '^COMPONENT_FAIL ' "$out" >"$run/component-fail.txt" || true
  if [ -s "$run/component-fail.txt" ]; then
    print_evidence "$run/component-fail.txt"
    name=$(sed -n '1p' "$run/component-fail.txt" | cut -d ' ' -f 2)
    fail "manifest component does not load: $name"
  fi
  ok_count=$(grep -c '^COMPONENT_OK ' "$out" || true)
  [ "$ok_count" -eq "${#components[@]}" ] ||
    fail "only $ok_count of ${#components[@]} manifest components reported COMPONENT_OK"
}

run_link_sweep() {
  local apk=$1 run=$2 listed=$3 out=$2/sweep.txt name quoted
  local sweep_cmd=(shell "CLASSPATH=$device_jar" app_process / LinkSweep "$device_apk")
  for name in "${components[@]}"; do
    printf -v quoted '%q' "$name"
    sweep_cmd+=("$quoted")
  done
  if ! adb_serial "${sweep_cmd[@]}" 2>&1 | tr -d '\r' >"$out"; then
    print_evidence "$out"
    fail "link sweep did not complete"
  fi
  awk '/^LINK_SKIP / { if (++skipped_shown <= 40) print }' "$out" >&2
  check_sweep_summary "$out" "$listed"
  check_link_failures "$out" "$run"
  check_components "$out" "$run"
}

cold_start() {
  local run=$1 pid_before
  adb_serial shell am force-stop "$package" >/dev/null || fail_device "am force-stop failed"
  if ! adb_serial shell am start -W -n "$package/.MainActivity" 2>&1 | tr -d '\r' >"$run/start.txt"; then
    print_evidence "$run/start.txt"
    fail_device "am start failed"
  fi
  if ! grep -q '^Status: ok$' "$run/start.txt"; then
    print_evidence "$run/start.txt"
    fail_device "cold start did not report Status: ok"
  fi
  pid_before=$(read_pid)
  [ -n "$pid_before" ] || fail "$package is not running right after cold start"
  remember_pid "$pid_before"
  sleep "$start_wait"
  app_pid=$(read_pid)
  [ "$app_pid" = "$pid_before" ] ||
    fail "$package pid changed during the cold start wait: $pid_before -> ${app_pid:-none}"
}

bind_listener() {
  local listener_pid
  adb_serial shell cmd notification allow_listener "$listener_component" >/dev/null ||
    fail_device "allow_listener failed"
  adb_serial shell cmd notification post -S bigtext -t smoke peppy-smoke smoke >/dev/null ||
    fail_device "notification post failed"
  sleep "$listener_wait"
  listener_pid=$(read_pid)
  if [ -z "$listener_pid" ] || [ "$listener_pid" != "$app_pid" ]; then
    fail "$package pid changed after the listener bind: $app_pid -> ${listener_pid:-none}"
  fi
  remember_pid "$listener_pid"
}

verdict() {
  local run=$1
  adb_serial logcat -b crash -d | tr -d '\r' >"$run/crash.txt" || fail "could not read the crash buffer"
  grep -E "$crash_pattern" "$run/crash.txt" >"$run/crash-hits.txt" || true
  if [ -s "$run/crash-hits.txt" ]; then
    print_evidence "$run/crash-hits.txt"
    fail "crash buffer records a crash of $package"
  fi
  adb_serial shell dumpsys activity exit-info "$package" | tr -d '\r' >"$run/exit-info.txt" ||
    fail "could not read exit-info"
  grep -E "$exit_pattern" "$run/exit-info.txt" >"$run/exit-hits.txt" || true
  if [ -s "$run/exit-hits.txt" ]; then
    print_evidence "$run/exit-hits.txt"
    fail "exit-info records a crash or ANR of $package"
  fi
  adb_serial logcat -b main -b system -d | tr -d '\r' >"$run/main.txt" || fail "could not read the main log"
  awk -v pids="$seen_pids" -v pattern="$main_pattern" \
    'index(pids, " " $3 " ") && $0 ~ pattern' "$run/main.txt" >"$run/main-hits.txt"
  if [ -s "$run/main-hits.txt" ]; then
    print_evidence "$run/main-hits.txt"
    fail "main log reports a link or crash error from $package"
  fi
  grep -E "$anr_pattern" "$run/main.txt" >"$run/anr-hits.txt" || true
  if [ -s "$run/anr-hits.txt" ]; then
    print_evidence "$run/anr-hits.txt"
    fail "main log records an ANR of $package"
  fi
}

cleanup_device() {
  [ "$device_dirty" = 1 ] || return 0
  device_dirty=0
  adb_serial shell cmd notification disallow_listener "$listener_component" >/dev/null 2>&1 || true
  adb_serial uninstall "$package" >/dev/null 2>&1 || true
  adb_serial shell rm -f "$device_jar" "$device_apk" >/dev/null 2>&1 || true
}

on_exit() {
  local status=$?
  cleanup_device || true
  if [ -n "$work" ]; then
    rm -rf "$work" || true
  fi
  exit "$status"
}

smoke_apk() {
  local apk=$1 run=$2 listed
  current_apk=$apk
  mkdir -p "$run"
  load_components "$apk" "$run"
  listed=$(host_class_count "$apk") || fail "could not count the classes in the APK's dex files"
  seen_pids=" "
  device_dirty=1
  reset_device "$apk" "$run"
  push_artifacts "$apk"
  run_link_sweep "$apk" "$run" "$listed"
  cold_start "$run"
  bind_listener
  verdict "$run"
  cleanup_device
  printf 'smoke passed: %s\n' "$apk"
}

[ "$#" -ge 2 ] || usage
serial=$1
shift
trap on_exit EXIT
work=$(mktemp -d "${TMPDIR:-/tmp}/peppy-android-smoke.XXXXXX")

for apk in "$@"; do
  [ -f "$apk" ] || die "APK not found: $apk"
done
resolve_tools
guard_device
compile_link_sweep
collect_allowed_names

apk_index=0
for apk in "$@"; do
  apk_index=$((apk_index + 1))
  smoke_apk "$apk" "$work/apk-$apk_index"
done
