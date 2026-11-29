#!/usr/bin/env bash
set -euo pipefail

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
smoke="$script_dir/smoke-android-apk.sh"
root=$(mktemp -d "${TMPDIR:-/tmp}/peppy-android-smoke-test.XXXXXX")
trap 'rm -rf "$root"' EXIT
mkdir -p "$root/bin" "$root/tmp" "$root/fixtures"
log=$root/adb.log
fixtures=$root/fixtures

cat >"$root/bin/adb" <<'SH'
#!/usr/bin/env bash
if [ "$1" = -s ]; then shift 2; fi
printf 'adb %s\n' "$*" >>"$PEPPY_TEST_LOG"
# pick <VAR>: the fixture named by VAR, or VAR_2 for the second APK of a run.
pick() {
  local index=1 second=$1_2
  [ ! -f "$PEPPY_TEST_STATE.installs" ] || index=$(cat "$PEPPY_TEST_STATE.installs")
  if [ "$index" = 2 ] && [ -n "${!second:-}" ]; then
    printf '%s\n' "${!second}"
  else
    printf '%s\n' "${!1}"
  fi
}
case "$*" in
  'shell getprop ro.kernel.qemu') printf '%s\r\n' "$PEPPY_TEST_QEMU" ;;
  'shell getprop ro.boot.qemu') printf '%s\r\n' "$PEPPY_TEST_BOOT_QEMU" ;;
  'shell getprop ro.build.version.sdk') printf '%s\r\n' "$PEPPY_TEST_SDK" ;;
  'uninstall dev.peppy.mobile')
    printf 'Failure [DELETE_FAILED_INTERNAL_ERROR]\n'
    exit "$PEPPY_TEST_UNINSTALL_STATUS" ;;
  'logcat -b main -b system -b crash -c') exit 0 ;;
  'push '*) exit 0 ;;
  'install -r -g '*)
    count=0
    [ ! -f "$PEPPY_TEST_STATE.installs" ] || count=$(cat "$PEPPY_TEST_STATE.installs")
    printf '%s\n' $((count + 1)) >"$PEPPY_TEST_STATE.installs"
    if [ "$PEPPY_TEST_INSTALL_STATUS" = 0 ]; then
      printf 'Performing Streamed Install\nSuccess\n'
      exit 0
    fi
    printf 'Failure [INSTALL_FAILED_INVALID_APK]\n'
    exit 1 ;;
  'shell am force-stop dev.peppy.mobile') exit 0 ;;
  'shell am start -W -n dev.peppy.mobile/.MainActivity') cat "$PEPPY_TEST_START_FILE"; exit "$PEPPY_TEST_START_STATUS" ;;
  'shell pidof dev.peppy.mobile')
    count=0
    [ ! -f "$PEPPY_TEST_STATE" ] || count=$(cat "$PEPPY_TEST_STATE")
    count=$((count + 1))
    printf '%s\n' "$count" >"$PEPPY_TEST_STATE"
    value=$(sed -n "${count}p" "$PEPPY_TEST_PIDS_FILE")
    [ -n "$value" ] || value=$(tail -n 1 "$PEPPY_TEST_PIDS_FILE")
    [ -n "$value" ] || exit 1
    printf '%s\n' "$value" ;;
  'shell CLASSPATH='*)
    cat "$(pick PEPPY_TEST_SWEEP_FILE)"
    exit "$PEPPY_TEST_SWEEP_STATUS" ;;
  'shell cmd notification allow_listener '*) exit "$PEPPY_TEST_ALLOW_STATUS" ;;
  'shell cmd notification post '*) exit 0 ;;
  'shell cmd notification disallow_listener '*) exit 0 ;;
  'shell rm -f '*) exit 0 ;;
  'shell getprop sys.boot_completed') printf '1\r\n' ;;
  'shell am get-started-user-state 0') printf 'RUNNING_UNLOCKED\r\n' ;;
  'shell pidof system_server') printf '812\r\n' ;;
  'logcat -b system -b crash -d') printf 'INSTALL_EVIDENCE_LOGCAT_TAIL\n' ;;
  'logcat -b crash -d') cat "$PEPPY_TEST_CRASH_FILE" ;;
  'logcat -b main -b system -d') cat "$(pick PEPPY_TEST_MAIN_FILE)" ;;
  'shell dumpsys activity exit-info dev.peppy.mobile') cat "$PEPPY_TEST_EXITINFO_FILE" ;;
  *) printf 'fake adb: unexpected call: %s\n' "$*" >&2; exit 99 ;;
esac
SH
cat >"$root/bin/aapt2" <<'SH'
#!/usr/bin/env bash
printf 'aapt2 %s\n' "$*" >>"$PEPPY_TEST_LOG"
[ "$1 $2" = 'dump xmltree' ] || exit 2
cat "$PEPPY_TEST_XMLTREE"
SH
cat >"$root/bin/javac" <<'SH'
#!/usr/bin/env bash
printf 'javac %s\n' "$*" >>"$PEPPY_TEST_LOG"
out=
while [ "$#" -gt 0 ]; do
  if [ "$1" = -d ]; then out=$2; shift; fi
  shift
done
mkdir -p "$out"
: >"$out/LinkSweep.class"
SH
cat >"$root/bin/d8" <<'SH'
#!/usr/bin/env bash
printf 'd8 %s\n' "$*" >>"$PEPPY_TEST_LOG"
out=
while [ "$#" -gt 0 ]; do
  if [ "$1" = --output ]; then out=$2; shift; fi
  shift
done
: >"$out"
SH
chmod +x "$root/bin/"*
: >"$root/android.jar"

python3 - "$fixtures/peppy.apk" "$fixtures/no-dex.apk" <<'PY'
import struct
import sys
import zipfile


def dex(class_count):
    header = bytearray(112)
    header[0:8] = b"dex\n035\x00"
    struct.pack_into("<I", header, 96, class_count)
    return bytes(header)


with zipfile.ZipFile(sys.argv[1], "w") as archive:
    archive.writestr("classes.dex", dex(10000))
    archive.writestr("classes2.dex", dex(7200))
    archive.writestr("AndroidManifest.xml", b"")
with zipfile.ZipFile(sys.argv[2], "w") as archive:
    archive.writestr("AndroidManifest.xml", b"")
PY
apk=$fixtures/peppy.apk
second_apk=$fixtures/peppy-second.apk
cp "$apk" "$second_apk"

cat >"$fixtures/xmltree.txt" <<'TXT'
N: android=http://schemas.android.com/apk/res/android (line=2)
  E: manifest (line=2)
    A: http://schemas.android.com/apk/res/android:versionCode(0x0101021b)=5500999
    A: package="dev.peppy.mobile" (Raw: "dev.peppy.mobile")
    A: platformBuildVersionCode=37
      E: uses-permission (line=11)
        A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.permission.INTERNET" (Raw: "android.permission.INTERNET")
      E: application (line=65)
        A: http://schemas.android.com/apk/res/android:name(0x01010003)="dev.peppy.mobile.PeppyApplication" (Raw: "dev.peppy.mobile.PeppyApplication")
          E: activity (line=115)
            A: http://schemas.android.com/apk/res/android:theme(0x01010000)=@0x7f100005
            A: http://schemas.android.com/apk/res/android:name(0x01010003)=".MainActivity" (Raw: ".MainActivity")
            A: http://schemas.android.com/apk/res/android:exported(0x01010010)=true
              E: intent-filter (line=119)
                E: action (line=120)
                  A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.intent.action.MAIN" (Raw: "android.intent.action.MAIN")
          E: receiver (line=136)
            A: http://schemas.android.com/apk/res/android:name(0x01010003)="IncomingSmsReceiver" (Raw: "IncomingSmsReceiver")
          E: provider (line=158)
            A: http://schemas.android.com/apk/res/android:name(0x01010003)="androidx.core.content.FileProvider" (Raw: "androidx.core.content.FileProvider")
          E: activity-alias (line=160)
            A: http://schemas.android.com/apk/res/android:name(0x01010003)=".Launcher" (Raw: ".Launcher")
          E: service (line=167)
            A: http://schemas.android.com/apk/res/android:name(0x01010003)="dev.peppy.mobile.NotificationMirrorService" (Raw: "dev.peppy.mobile.NotificationMirrorService")
              E: intent-filter (line=170)
                E: action (line=171)
                  A: http://schemas.android.com/apk/res/android:name(0x01010003)="android.service.notification.NotificationListenerService" (Raw: "android.service.notification.NotificationListenerService")
          E: receiver (line=175)
            A: http://schemas.android.com/apk/res/android:name(0x01010003)="androidx.work.impl.utils.ForceStopRunnable$BroadcastReceiver" (Raw: "androidx.work.impl.utils.ForceStopRunnable$BroadcastReceiver")
TXT

# Sweep fixture: base lines, then extra lines, then the summary (omitted when empty).
sweep_fixture() {
  local name=$1 summary=$2
  shift 2
  {
    printf '%s\n' 'LINK_SKIP androidx.window.reflection.Consumer2 java.lang.ClassNotFoundException: androidx.window.reflection.Consumer2'
    printf '%s\n' 'LINK_FAIL org.conscrypt.KitKatPlatformOpenSSLSocketImplAdapter java.lang.LinkageError: Method void org.conscrypt.KitKatPlatformOpenSSLSocketImplAdapter.connect(java.net.SocketAddress) overrides final method in class Lcom/android/org/conscrypt/AbstractConscryptSocket; (declaration of org.conscrypt.KitKatPlatformOpenSSLSocketImplAdapter appears in /data/local/tmp/peppy-smoke.apk!classes2.dex)'
    printf '%s\n' 'COMPONENT_OK dev.peppy.mobile.MainActivity'
    printf '%s\n' 'COMPONENT_OK dev.peppy.mobile.IncomingSmsReceiver'
    printf '%s\n' 'COMPONENT_OK androidx.core.content.FileProvider'
    printf '%s\n' 'COMPONENT_OK dev.peppy.mobile.NotificationMirrorService'
    # shellcheck disable=SC2016 # literal class name with a nested-class '$'
    printf '%s\n' 'COMPONENT_OK androidx.work.impl.utils.ForceStopRunnable$BroadcastReceiver'
    local line
    for line in "$@"; do printf '%s\n' "$line"; done
    if [ -n "$summary" ]; then printf '%s\n' "$summary"; fi
  } >"$fixtures/$name"
}
sweep_fixture sweep-pass.txt 'SWEEP listed=17200 loaded=17198 failed=1 skipped=1'
sweep_fixture sweep-unexpected.txt 'SWEEP listed=17200 loaded=17197 failed=2 skipped=1' \
  'LINK_FAIL dev.peppy.mobile.BrokenThing java.lang.LinkageError: Method void dev.peppy.mobile.BrokenThing.run() overrides final method in class Landroid/app/Service;'
sweep_fixture sweep-listed-mismatch.txt 'SWEEP listed=17199 loaded=17198 failed=1 skipped=0'
sweep_fixture sweep-skip-ratio.txt 'SWEEP listed=17200 loaded=17000 failed=1 skipped=199'
sweep_fixture sweep-bad-sum.txt 'SWEEP listed=17200 loaded=17000 failed=1 skipped=1'
sweep_fixture sweep-component-fail.txt 'SWEEP listed=17200 loaded=17198 failed=1 skipped=1' \
  'COMPONENT_FAIL dev.peppy.mobile.IncomingSmsReceiver java.lang.ClassNotFoundException: dev.peppy.mobile.IncomingSmsReceiver'
sweep_fixture sweep-no-summary.txt ''
sed -e '/^LINK_FAIL /d' -e 's/loaded=17198 failed=1/loaded=17199 failed=0/' "$fixtures/sweep-pass.txt" >"$fixtures/sweep-allowed-absent.txt"

printf '%s\n' 'ANDROID_START' 'Starting: Intent { cmp=dev.peppy.mobile/.MainActivity }' 'Status: ok' 'LaunchState: COLD' 'Activity: dev.peppy.mobile/.MainActivity' 'TotalTime: 173' 'WaitTime: 175' 'Complete' >"$fixtures/start-ok.txt"
printf '%s\n' 'Starting: Intent { cmp=dev.peppy.mobile/.MainActivity }' 'Error: Activity not started, unable to resolve Intent { cmp=dev.peppy.mobile/.MainActivity }' >"$fixtures/start-error.txt"
printf '%s\n' 'Starting: Intent { cmp=dev.peppy.mobile/.MainActivity }' 'LaunchState: COLD' 'Complete' >"$fixtures/start-no-status.txt"
printf '%s\n' '4886' '4886' '4886' >"$fixtures/pids-stable.txt"
printf '%s\n' '4886' '4980' '4980' >"$fixtures/pids-changed.txt"
printf '%s\n' '4886' '4886' '4980' >"$fixtures/pids-listener-changed.txt"
printf '%s\n' '4886' '4886' '' >"$fixtures/pids-listener-empty.txt"
printf '\n' >"$fixtures/pids-empty.txt"
# Three pid reads per APK (cold start before and after, listener bind): the second APK gets 5555.
printf '%s\n' '4886' '4886' '4886' '5555' '5555' '5555' >"$fixtures/pids-two-apps.txt"
: >"$fixtures/empty.txt"
printf '%s\n' \
  '--------- beginning of crash' \
  '11-28 13:10:24.534  4886  4886 E AndroidRuntime: FATAL EXCEPTION: main' \
  '11-28 13:10:24.534  4886  4886 E AndroidRuntime: Process: dev.peppy.mobile, PID: 4886' \
  '11-28 13:10:24.534  4886  4886 E AndroidRuntime: java.lang.LinkageError: Method android.os.Handler dev.peppy.mobile.NotificationMirrorService.getHandler() overrides final method in class Landroid/service/notification/NotificationListenerService;' \
  >"$fixtures/crash-ours.txt"
printf '%s\n' \
  '--------- beginning of crash' \
  '11-28 13:10:30.001  9001  9001 E AndroidRuntime: FATAL EXCEPTION: main' \
  '11-28 13:10:30.001  9001  9001 E AndroidRuntime: Process: com.example.other, PID: 9001' \
  >"$fixtures/crash-other.txt"
printf '%s\n' \
  'ACTIVITY MANAGER PROCESS EXIT INFO (dumpsys activity exit-info)' \
  'Last Timestamp of Persistence Into Persistent Storage: 2026-11-28 13:09:04.837' \
  '  package: dev.peppy.mobile' \
  '    Historical Process Exit for uid=10232' \
  '        ApplicationExitInfo #0:' \
  '          timestamp=2026-11-28 13:10:25.628 pid=4980 realUid=10232 packageUid=10232 definingUid=10232 user=0' \
  '          process=dev.peppy.mobile reason=4 (APP CRASH(EXCEPTION)) subreason=0 (UNKNOWN) status=0' \
  '          importance=125 pss=0.00 rss=0.00 state=empty trace=null' \
  '          description=crash' \
  >"$fixtures/exit-reason4.txt"
printf '%s\n' \
  'ACTIVITY MANAGER PROCESS EXIT INFO (dumpsys activity exit-info)' \
  '  package: dev.peppy.mobile' \
  '        ApplicationExitInfo #0:' \
  '          timestamp=2026-11-28 13:12:00.000 pid=5001 realUid=10232 packageUid=10232 definingUid=10232 user=0' \
  '          process=dev.peppy.mobile reason=6 (ANR) subreason=0 (UNKNOWN) status=0' \
  >"$fixtures/exit-reason6.txt"
printf '%s\n' \
  'ACTIVITY MANAGER PROCESS EXIT INFO (dumpsys activity exit-info)' \
  '  package: dev.peppy.mobile' \
  '        ApplicationExitInfo #0:' \
  '          timestamp=2026-11-28 13:13:00.000 pid=5002 realUid=10232 packageUid=10232 definingUid=10232 user=0' \
  '          process=dev.peppy.mobile reason=7 (INITIALIZATION FAILURE) subreason=0 (UNKNOWN) status=0' \
  >"$fixtures/exit-reason7.txt"
printf '%s\n' 'ACTIVITY MANAGER PROCESS EXIT INFO (dumpsys activity exit-info)' 'Last Timestamp of Persistence Into Persistent Storage: 1969-12-31 17:00:00.000' >"$fixtures/exit-none.txt"
printf '%s\n' '11-28 13:10:24.534  4886  4886 E AndroidRuntime: java.lang.VerifyError: Rejected dev.peppy.mobile.Foo' >"$fixtures/main-ours.txt"
printf '%s\n' '11-28 13:10:30.001  9001  9001 E AndroidRuntime: FATAL EXCEPTION: main' >"$fixtures/main-other.txt"
printf '%s\n' '11-28 13:12:10.000  1234  1300 E ActivityManager: ANR in dev.peppy.mobile (dev.peppy.mobile/.MainActivity)' >"$fixtures/main-anr-ours.txt"
printf '%s\n' '11-28 13:12:10.000  1234  1300 E ActivityManager: ANR in com.other.app (com.other.app/.Main)' >"$fixtures/main-anr-other.txt"

common_env=(
  "ADB=$root/bin/adb"
  "AAPT2=$root/bin/aapt2"
  "D8=$root/bin/d8"
  "JAVAC=$root/bin/javac"
  "ANDROID_JAR=$root/android.jar"
  "TMPDIR=$root/tmp"
  "PEPPY_TEST_LOG=$log"
  "PEPPY_TEST_STATE=$root/pid-state"
  "PEPPY_TEST_XMLTREE=$fixtures/xmltree.txt"
  "PEPPY_TEST_SWEEP_FILE=$fixtures/sweep-pass.txt"
  "PEPPY_TEST_START_FILE=$fixtures/start-ok.txt"
  "PEPPY_TEST_START_STATUS=0"
  "PEPPY_TEST_PIDS_FILE=$fixtures/pids-stable.txt"
  "PEPPY_TEST_CRASH_FILE=$fixtures/empty.txt"
  "PEPPY_TEST_MAIN_FILE=$fixtures/empty.txt"
  "PEPPY_TEST_EXITINFO_FILE=$fixtures/exit-none.txt"
  "PEPPY_TEST_QEMU=1"
  "PEPPY_TEST_BOOT_QEMU=0"
  "PEPPY_TEST_SDK=37"
  "PEPPY_TEST_INSTALL_STATUS=0"
  "PEPPY_TEST_UNINSTALL_STATUS=0"
  "PEPPY_TEST_SWEEP_STATUS=0"
  "PEPPY_TEST_ALLOW_STATUS=0"
  "PEPPY_SMOKE_START_WAIT_SECONDS=0"
  "PEPPY_SMOKE_LISTENER_WAIT_SECONDS=0"
)

# run_smoke <serial> <apk> [<apk> ...] [VAR=value ...]: sets smoke_status and smoke_output.
run_smoke() {
  local serial=$1 arg
  local apks=() env_args=()
  shift
  for arg in "$@"; do
    case "$arg" in
      *=*) env_args+=("$arg") ;;
      *) apks+=("$arg") ;;
    esac
  done
  : >"$log"
  rm -f "$root/pid-state" "$root/pid-state.installs"
  smoke_status=0
  smoke_output=$(env "${common_env[@]}" ${env_args[@]+"${env_args[@]}"} "$smoke" "$serial" "${apks[@]}" 2>&1) ||
    smoke_status=$?
}

# expect_run <name> <status> <text> <serial> <apk> [VAR=value ...]
expect_run() {
  local name=$1 want_status=$2 want_text=$3
  shift 3
  run_smoke "$@"
  if [ "$smoke_status" != "$want_status" ] || [[ $smoke_output != *"$want_text"* ]]; then
    printf 'case %s: status %s (want %s), wanted text %q, output:\n%s\n' \
      "$name" "$smoke_status" "$want_status" "$want_text" "$smoke_output" >&2
    exit 1
  fi
  printf 'ok: %s\n' "$name"
}

assert_log_has() {
  grep -Fq -- "$1" "$log" || {
    printf 'missing adb call: %s\nlog:\n' "$1" >&2
    cat "$log" >&2
    exit 1
  }
}

assert_log_lacks_device_writes() {
  local count
  count=$(grep -cE '^adb (install|uninstall|push)' "$log" || true)
  [ "$count" = 0 ] || {
    printf 'expected no install/uninstall/push calls, found %s\n' "$count" >&2
    cat "$log" >&2
    exit 1
  }
}

# assert_log_count <ERE> <count>: exactly that many adb calls match.
assert_log_count() {
  local count
  count=$(grep -cE -- "$1" "$log" || true)
  [ "$count" = "$2" ] || {
    printf 'expected %s adb calls matching %s, found %s\nlog:\n' "$2" "$1" "$count" >&2
    cat "$log" >&2
    exit 1
  }
}

# assert_ordered <pattern>...: each ERE pattern matches a log line after the previous pattern's line.
assert_ordered() {
  local start=0 pattern line
  for pattern in "$@"; do
    line=$(awk -v start="$start" -v pat="$pattern" 'NR > start && $0 ~ pat { print NR; exit }' "$log")
    if [ -z "$line" ]; then
      printf 'missing ordered adb call %s after line %s\nlog:\n' "$pattern" "$start" >&2
      cat "$log" >&2
      exit 1
    fi
    start=$line
  done
}

# Success path: all phases, allow-listed link failure passes, components passed to the sweep.
expect_run 'success path passes and runs the ordered calls' 0 'smoke passed' emulator-5572 "$apk"
assert_ordered \
  '^adb uninstall dev.peppy.mobile$' \
  '^adb install -r -g ' \
  '^adb push ' \
  '^adb shell CLASSPATH=.* app_process / LinkSweep ' \
  '^adb shell am start -W -n dev.peppy.mobile/.MainActivity$' \
  '^adb shell cmd notification allow_listener dev.peppy.mobile/dev.peppy.mobile.NotificationMirrorService$' \
  '^adb shell cmd notification post ' \
  '^adb shell cmd notification disallow_listener ' \
  '^adb uninstall dev.peppy.mobile$' \
  '^adb shell rm -f '
# shellcheck disable=SC2016 # literal escaped '$' in the adb command line
assert_log_has 'LinkSweep /data/local/tmp/peppy-smoke.apk dev.peppy.mobile.MainActivity dev.peppy.mobile.IncomingSmsReceiver androidx.core.content.FileProvider dev.peppy.mobile.NotificationMirrorService androidx.work.impl.utils.ForceStopRunnable\$BroadcastReceiver'
assert_log_has 'adb logcat -b main -b system -b crash -c'
assert_log_has 'adb logcat -b main -b system -d'
[ -z "$(ls -A "$root/tmp")" ] || { printf 'host temp dir not removed\n' >&2; exit 1; }
printf 'ok: components are the activity, receiver, provider and service only, with $ escaped\n'

expect_run 'success with a failed uninstall of an absent app' 0 'smoke passed' emulator-5572 "$apk" PEPPY_TEST_UNINSTALL_STATUS=1
expect_run 'allow-listed link failure does not fail' 0 'smoke passed' emulator-5572 "$apk" PEPPY_TEST_SWEEP_FILE="$fixtures/sweep-pass.txt"
expect_run 'ro.kernel.qemu=0 with ro.boot.qemu=1 is accepted' 0 'smoke passed' emulator-5572 "$apk" \
  PEPPY_TEST_QEMU=0 PEPPY_TEST_BOOT_QEMU=1
expect_run 'allow-listed class that does not fail is noted and passes' 0 \
  'note: allow-listed class org.conscrypt.KitKatPlatformOpenSSLSocketImplAdapter did not fail to link in this APK' \
  emulator-5572 "$apk" PEPPY_TEST_SWEEP_FILE="$fixtures/sweep-allowed-absent.txt"

if ! env "${common_env[@]}" "$smoke" emulator-5572 "$apk" >/dev/null 2>"$root/stderr.txt"; then
  printf 'LINK_SKIP case: smoke run failed\n' >&2
  exit 1
fi
grep -Fq 'LINK_SKIP androidx.window.reflection.Consumer2 ' "$root/stderr.txt" || {
  printf 'LINK_SKIP lines not on stderr:\n' >&2
  cat "$root/stderr.txt" >&2
  exit 1
}
printf 'ok: LINK_SKIP lines are echoed to stderr\n'

expect_run 'LINK_SKIP lines are echoed when the run fails' 1 'LINK_SKIP androidx.window.reflection.Consumer2' \
  emulator-5572 "$apk" PEPPY_TEST_SWEEP_FILE="$fixtures/sweep-unexpected.txt"

expect_run 'IP serial refused' 1 'refusing' 192.168.1.5:5555 "$apk"
assert_log_lacks_device_writes
expect_run 'USB serial refused' 1 'refusing' R58M123ABC "$apk"
assert_log_lacks_device_writes
expect_run 'non-QEMU device refused' 1 'not a QEMU emulator' emulator-5572 "$apk" PEPPY_TEST_QEMU=0
assert_log_lacks_device_writes
expect_run 'API 35 refused' 1 'below 37' emulator-5572 "$apk" PEPPY_TEST_SDK=35
assert_log_lacks_device_writes
expect_run 'API 35 refused even with PEPPY_SMOKE_MIN_SDK=30 (no override)' 1 'below 37' \
  emulator-5572 "$apk" PEPPY_TEST_SDK=35 PEPPY_SMOKE_MIN_SDK=30
assert_log_lacks_device_writes

expect_run 'non-allow-listed link failure fails and names the class' 1 'dev.peppy.mobile.BrokenThing' \
  emulator-5572 "$apk" PEPPY_TEST_SWEEP_FILE="$fixtures/sweep-unexpected.txt"
[[ $smoke_output != *'device state:'* ]] || { printf 'link failure printed device state:\n%s\n' "$smoke_output" >&2; exit 1; }
printf 'ok: link failure does not print device state\n'
expect_run 'listed count mismatch fails' 1 'declare 17200' \
  emulator-5572 "$apk" PEPPY_TEST_SWEEP_FILE="$fixtures/sweep-listed-mismatch.txt"
expect_run 'skip ratio over 1% fails' 1 'limit 1%' \
  emulator-5572 "$apk" PEPPY_TEST_SWEEP_FILE="$fixtures/sweep-skip-ratio.txt"
expect_run 'inconsistent sweep counts fail' 1 'do not add up' \
  emulator-5572 "$apk" PEPPY_TEST_SWEEP_FILE="$fixtures/sweep-bad-sum.txt"
expect_run 'COMPONENT_FAIL fails and names the component' 1 'dev.peppy.mobile.IncomingSmsReceiver' \
  emulator-5572 "$apk" PEPPY_TEST_SWEEP_FILE="$fixtures/sweep-component-fail.txt"
expect_run 'missing SWEEP summary fails' 1 'summary line missing' \
  emulator-5572 "$apk" PEPPY_TEST_SWEEP_FILE="$fixtures/sweep-no-summary.txt"
expect_run 'sweep command failure fails' 1 'did not complete' \
  emulator-5572 "$apk" PEPPY_TEST_SWEEP_STATUS=1

expect_run 'pid changed after cold start fails' 1 'pid changed' \
  emulator-5572 "$apk" PEPPY_TEST_PIDS_FILE="$fixtures/pids-changed.txt"
assert_ordered '^adb install -r -g ' '^adb shell cmd notification disallow_listener ' '^adb uninstall dev.peppy.mobile$' '^adb shell rm -f '
expect_run 'pid changed after the listener bind fails' 1 'pid changed after the listener bind: 4886 -> 4980' \
  emulator-5572 "$apk" PEPPY_TEST_PIDS_FILE="$fixtures/pids-listener-changed.txt"
assert_ordered '^adb install -r -g ' '^adb shell cmd notification disallow_listener ' '^adb uninstall dev.peppy.mobile$' '^adb shell rm -f '
expect_run 'empty pid after the listener bind fails' 1 'pid changed after the listener bind: 4886 -> none' \
  emulator-5572 "$apk" PEPPY_TEST_PIDS_FILE="$fixtures/pids-listener-empty.txt"
expect_run 'empty pid fails' 1 'not running' \
  emulator-5572 "$apk" PEPPY_TEST_PIDS_FILE="$fixtures/pids-empty.txt"
expect_run 'crash buffer entry for our app fails' 1 'crash buffer' \
  emulator-5572 "$apk" PEPPY_TEST_CRASH_FILE="$fixtures/crash-ours.txt"
expect_run 'crash buffer entry for another package passes' 0 'smoke passed' \
  emulator-5572 "$apk" PEPPY_TEST_CRASH_FILE="$fixtures/crash-other.txt"
expect_run 'exit-info reason=4 fails' 1 'exit-info' \
  emulator-5572 "$apk" PEPPY_TEST_EXITINFO_FILE="$fixtures/exit-reason4.txt"
expect_run 'exit-info reason=6 fails' 1 'exit-info' \
  emulator-5572 "$apk" PEPPY_TEST_EXITINFO_FILE="$fixtures/exit-reason6.txt"
expect_run 'exit-info reason=7 (initialization failure) fails' 1 'exit-info' \
  emulator-5572 "$apk" PEPPY_TEST_EXITINFO_FILE="$fixtures/exit-reason7.txt"
expect_run 'main log error from our pid fails' 1 'main log' \
  emulator-5572 "$apk" PEPPY_TEST_MAIN_FILE="$fixtures/main-ours.txt"
expect_run 'main log error from another pid passes' 0 'smoke passed' \
  emulator-5572 "$apk" PEPPY_TEST_MAIN_FILE="$fixtures/main-other.txt"
expect_run 'ANR of our package in the system buffer fails' 1 'records an ANR' \
  emulator-5572 "$apk" PEPPY_TEST_MAIN_FILE="$fixtures/main-anr-ours.txt"
expect_run 'ANR of another package passes' 0 'smoke passed' \
  emulator-5572 "$apk" PEPPY_TEST_MAIN_FILE="$fixtures/main-anr-other.txt"

# Two APKs: the first passes; the second fails on a link failure that is not allow-listed.
run_smoke emulator-5572 "$apk" "$second_apk" PEPPY_TEST_SWEEP_FILE_2="$fixtures/sweep-unexpected.txt" \
  PEPPY_TEST_PIDS_FILE="$fixtures/pids-two-apps.txt"
if [ "$smoke_status" != 1 ] || [[ $smoke_output != *"smoke passed: $apk"* ]] ||
  [[ $smoke_output == *"smoke passed: $second_apk"* ]] || [[ $smoke_output != *'dev.peppy.mobile.BrokenThing'* ]]; then
  printf 'multi-APK run with a failing second APK: status %s, output:\n%s\n' "$smoke_status" "$smoke_output" >&2
  exit 1
fi
assert_log_count '^adb shell cmd notification disallow_listener ' 2
assert_log_count '^adb uninstall dev.peppy.mobile$' 4
assert_log_count '^adb shell rm -f ' 2
printf 'ok: multi-APK run passes the first, fails the second, and cleans up both\n'

# The second APK's verdict ignores the first APK's pid: 4886 is only in the main log of the second run.
run_smoke emulator-5572 "$apk" "$second_apk" PEPPY_TEST_PIDS_FILE="$fixtures/pids-two-apps.txt" \
  PEPPY_TEST_MAIN_FILE_2="$fixtures/main-ours.txt"
if [ "$smoke_status" != 0 ] || [[ $smoke_output != *"smoke passed: $second_apk"* ]]; then
  printf 'multi-APK run with a first-APK pid in the second main log: status %s, output:\n%s\n' \
    "$smoke_status" "$smoke_output" >&2
  exit 1
fi
printf 'ok: second APK verdict is not polluted by the first APK pids\n'
expect_run 'install failure fails' 1 'install failed' \
  emulator-5572 "$apk" PEPPY_TEST_INSTALL_STATUS=1
for want in 'Failure [INSTALL_FAILED_INVALID_APK]' 'sys.boot_completed=1' 'user 0 state=RUNNING_UNLOCKED' 'system_server pid=812' 'INSTALL_EVIDENCE_LOGCAT_TAIL'; do
  [[ $smoke_output == *"$want"* ]] || {
    printf 'install failure lacks device evidence %s:\n%s\n' "$want" "$smoke_output" >&2
    exit 1
  }
done
assert_log_has 'adb logcat -b system -b crash -d'
printf 'ok: install failure prints device state evidence\n'

expect_run 'am start error fails with the output and device state' 1 'am start failed' \
  emulator-5572 "$apk" PEPPY_TEST_START_FILE="$fixtures/start-error.txt" PEPPY_TEST_START_STATUS=1
for want in 'Error: Activity not started, unable to resolve Intent' 'user 0 state=RUNNING_UNLOCKED' 'system_server pid=812'; do
  [[ $smoke_output == *"$want"* ]] || {
    printf 'am start failure lacks %s:\n%s\n' "$want" "$smoke_output" >&2
    exit 1
  }
done
assert_log_has 'adb shell rm -f '
printf 'ok: am start failure prints its output and device state, then cleans up\n'

expect_run 'am start without Status: ok fails with the output' 1 'cold start did not report Status: ok' \
  emulator-5572 "$apk" PEPPY_TEST_START_FILE="$fixtures/start-no-status.txt"
[[ $smoke_output == *'LaunchState: COLD'* ]] || { printf 'missing am start output:\n%s\n' "$smoke_output" >&2; exit 1; }
printf 'ok: am start without Status: ok prints its output\n'
expect_run 'APK without dex fails before touching the device' 1 'could not count' \
  emulator-5572 "$fixtures/no-dex.apk"
assert_log_lacks_device_writes

for args in "" "emulator-5572"; do
  rc=0
  # shellcheck disable=SC2086
  output=$(env "${common_env[@]}" "$smoke" $args 2>&1) || rc=$?
  [ "$rc" = 2 ] || { printf 'expected usage exit 2 for "%s", got %s: %s\n' "$args" "$rc" "$output" >&2; exit 1; }
done
printf 'ok: wrong argument count exits 2\n'

printf 'android smoke tests passed\n'
