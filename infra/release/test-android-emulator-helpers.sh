#!/usr/bin/env bash
set -euo pipefail
script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(mktemp -d "${TMPDIR:-/tmp}/peppy-emulator-test.XXXXXX")
cleanup() {
  for file in "$root/pids" "$root/hung-adb"; do
    if [ -f "$file" ]; then while read -r pid; do kill -KILL "$pid" 2>/dev/null || :; done < "$file"; fi
  done
  rm -rf "$root"
}
trap cleanup EXIT
export ANDROID_HOME="$root/sdk" PATH="$root/bin:$PATH" TEST_ROOT="$root" RUNNER_TEMP="$root" HOME="$root/home" XDG_CONFIG_HOME="$root/home/.config"
unset ANDROID_AVD_HOME
export PEPPY_SMOKE_KVM_DEVICE="$root/kvm" PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS=16 PEPPY_SMOKE_BOOT_POLL_SECONDS=1 PEPPY_SMOKE_BOOT_STABLE_SECONDS=2
mkdir -p "$root/bin" "$ANDROID_HOME/cmdline-tools/latest/bin" "$ANDROID_HOME/emulator" "$ANDROID_HOME/platform-tools"
printf '%s\n' 'Pkg.Revision=23.0' > "$ANDROID_HOME/cmdline-tools/latest/source.properties"
touch "$root/kvm" "$root/aab" "$root/bundletool.jar"
export BUNDLETOOL_JAR="$root/bundletool.jar"
cat > "$root/bin/uname" <<'SH'
#!/usr/bin/env bash
case "$1" in -s) echo "${TEST_OS:-Linux}" ;; -m) echo "${TEST_ARCH:-x86_64}" ;; esac
SH
cat > "$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" <<'SH'
#!/usr/bin/env bash
printf 'sdkmanager %s\n' "$*" >> "$TEST_ROOT/calls"
for arg in "$@"; do
  if [ "$arg" = 'cmdline-tools;latest' ] && [ "${SDK_SKIP_CLT:-0}" = 0 ]; then
    mkdir -p "$ANDROID_HOME/cmdline-tools/latest-2/bin"
    printf '%s\n' 'Pkg.Revision=23.0' > "$ANDROID_HOME/cmdline-tools/latest-2/source.properties"
    cp "$ANDROID_HOME/cmdline-tools/latest/bin/avdmanager" "$ANDROID_HOME/cmdline-tools/latest-2/bin/avdmanager"
  fi
done
[ "${SDK_FAIL:-0}" = 0 ]
SH
cat > "$ANDROID_HOME/cmdline-tools/latest/bin/avdmanager" <<'SH'
#!/usr/bin/env bash
case "$0" in */latest-2/*) label=avdmanager-modern ;; *) label=avdmanager ;; esac
printf '%s %s\n' "$label" "$*" >> "$TEST_ROOT/calls"
printf '%s\n' "${ANDROID_AVD_HOME:-unset}" > "$TEST_ROOT/avdmanager-avd-home"
read -r answer
[ "$answer" = no ] || exit 1
if [ "${AVD_INI:-write}" != none ]; then
  printf 'target=%s\n' "${AVD_TARGET:-android-37.0}" > "$ANDROID_AVD_HOME/peppy-smoke-api37.ini"
fi
[ "${AVD_CONFIG:-write}" = write ] || exit 0
mkdir -p "$ANDROID_AVD_HOME/peppy-smoke-api37.avd"
printf '%s\n' 'hw.ramSize=1536' 'hw.lcd.density=420' 'disk.dataPartition.size=2G' > "$ANDROID_AVD_HOME/peppy-smoke-api37.avd/config.ini"
SH
cat > "$ANDROID_HOME/emulator/emulator" <<'SH'
#!/usr/bin/env bash
printf 'emulator %s\n' "$*" >> "$TEST_ROOT/calls"
printf '%s\n' "$$" >> "$TEST_ROOT/pids"
printf '%s\n' "${ANDROID_AVD_HOME:-unset}" > "$TEST_ROOT/emulator-avd-home"
echo 'emulator log sentinel'
[ "${EMU_MODE:-run}" = run ] || exit 1
if [ "${RESIST_TERM:-0}" = 1 ]; then trap '' TERM; exec sleep 60; fi
trap 'echo killed >> "$TEST_ROOT/killed"; kill "$sleeper" 2>/dev/null || :; exit 0' TERM
sleep 30 & sleeper=$!
wait "$sleeper" || :
SH
cat > "$ANDROID_HOME/platform-tools/adb" <<'SH'
#!/usr/bin/env bash
printf 'adb %s\n' "$*" >> "$TEST_ROOT/calls"
attempt=$(grep -c '^starting emulator (attempt ' "$TEST_ROOT/err" || :)
if [ "$attempt" = 1 ] && {
  [ "${HANG_ADB:-0}" = 1 ] ||
    { [ "${HANG_ADB:-0}" = diagnostics ] && [ "$3" = logcat ]; } ||
    { [ "${HANG_ADB:-0}" = state ] && [ "${5:-}" = sys.system_server.start_count ]; }
}; then
  printf '%s\n' "$$" >> "$TEST_ROOT/hung-adb"
  trap '' TERM
  exec sleep 60
fi
if [ "$3" = wait-for-device ]; then exit 0; fi
if [ "$4" = pm ]; then
  count=$(grep -c 'shell pm path' "$TEST_ROOT/calls")
  case "${PM_MODE:-ok}" in
    ok) ;;
    flaky) [ "$count" -ge 2 ] || exit 1 ;;
    gap) [ "$count" -ne 2 ] || exit 1 ;;
    *) exit 1 ;;
  esac
  echo 'package:/system/framework/framework-res.apk'; exit 0
fi
if [ "$4" = am ]; then
  count=$(grep -c 'shell am get-started-user-state' "$TEST_ROOT/calls")
  if [ "${USER_MODE:-}" = never ] || { [ "${USER_MODE:-}" = slow ] && [ "$count" -le 3 ]; }; then echo RUNNING_UNLOCKING; else echo RUNNING_UNLOCKED; fi
  exit 0
fi
if [ "$4" = pidof ]; then
  count=$(grep -c 'shell pidof system_server' "$TEST_ROOT/calls")
  if [ "${LATE_PID:-0}" = 1 ] && [ "$count" = 2 ]; then
    trap 'kill "$sleeper" 2>/dev/null || :; echo 100; exit 0' TERM
    sleep 60 & sleeper=$!
    wait "$sleeper"
  fi
  value=$(sed -n "${count}p" "$TEST_ROOT/system-pids")
  [ -n "$value" ] || value=$(tail -n 1 "$TEST_ROOT/system-pids")
  [ -n "$value" ] || exit 1
  echo "$value"; exit 0
fi
if [ "${BOOT_MODE:-success}" = success ] || { [ "${BOOT_MODE:-}" = second ] && [ "$attempt" -ge 2 ]; }; then echo 1; else echo 0; fi
SH
cat > "$root/bin/keytool" <<'SH'
#!/usr/bin/env bash
printf 'keytool %s\n' "$*" >> "$TEST_ROOT/calls"
while [ "$#" -gt 0 ]; do if [ "$1" = -keystore ]; then shift; echo "$1" > "$TEST_ROOT/keystore-path"; touch "$1"; fi; shift; done
SH
cat > "$root/bin/java" <<'SH'
#!/usr/bin/env bash
printf 'java %s\n' "$*" >> "$TEST_ROOT/calls"
for arg in "$@"; do case "$arg" in --output=*) output=${arg#--output=} ;; esac; done
mkdir -p "$TEST_ROOT/zip"
if [ "${NO_APK:-0}" = 0 ]; then echo apk-content > "$TEST_ROOT/zip/universal.apk"; else rm -f "$TEST_ROOT/zip/universal.apk"; echo other > "$TEST_ROOT/zip/other"; fi
(cd "$TEST_ROOT/zip" && zip -q "$output" ./*)
SH
chmod +x "$root/bin/"* "$ANDROID_HOME/cmdline-tools/latest/bin/"* "$ANDROID_HOME/emulator/emulator" "$ANDROID_HOME/platform-tools/adb"
fail() { echo "test failed: $*" >&2; exit 1; }
reset_case() { : > "$root/calls"; : > "$root/err"; rm -f "$root/killed"; printf '%s\n' 100 > "$root/system-pids"; }
run_start() { "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"; }
expect_failure() { if "$@"; then fail 'expected failure'; fi; }
reset_case
printf '%s\n' 'Pkg.Revision=12.0' > "$ANDROID_HOME/cmdline-tools/latest/source.properties"
PEPPY_SMOKE_BOOT_STABLE_SECONDS=1 run_start
grep -Fq 'sdkmanager cmdline-tools;latest emulator platform-tools' "$root/calls" || fail 'modern tools not installed'
grep -q '^avdmanager-modern ' "$root/calls" || fail 'modern avdmanager not used'
if grep -q '^avdmanager ' "$root/calls"; then fail 'old avdmanager used'; fi
[ "$(cat "$root/out")" = emulator-5554 ] || fail 'modern tools boot'
rm -rf "$ANDROID_HOME/cmdline-tools/latest-2"
reset_case
for pair in old:9.0 rev19:19.0 v20:20.0 v23:23.0; do
  dir=${pair%%:*}
  rev=${pair#*:}
  mkdir -p "$ANDROID_HOME/cmdline-tools/$dir/bin"
  cp "$ANDROID_HOME/cmdline-tools/latest/bin/avdmanager" "$ANDROID_HOME/cmdline-tools/$dir/bin/avdmanager"
  printf 'Pkg.Revision=%s\r\n' "$rev" > "$ANDROID_HOME/cmdline-tools/$dir/source.properties"
done
mkdir -p "$ANDROID_HOME/cmdline-tools/no-props/bin"
cp "$ANDROID_HOME/cmdline-tools/latest/bin/avdmanager" "$ANDROID_HOME/cmdline-tools/no-props/bin/avdmanager"
PEPPY_SMOKE_BOOT_STABLE_SECONDS=1 run_start
grep -Fq "using avdmanager: $ANDROID_HOME/cmdline-tools/v23/bin/avdmanager" "$root/err" || fail 'highest modern avdmanager not chosen'
if grep -Fq 'cmdline-tools;latest' "$root/calls"; then fail 'reinstalled cmdline-tools when v23 existed'; fi
rm -rf "$ANDROID_HOME/cmdline-tools/old" "$ANDROID_HOME/cmdline-tools/rev19" "$ANDROID_HOME/cmdline-tools/v20" "$ANDROID_HOME/cmdline-tools/v23" "$ANDROID_HOME/cmdline-tools/no-props"
reset_case
expect_failure env SDK_SKIP_CLT=1 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
grep -Fq 'cmdline-tools >= 20' "$root/err" || fail 'missing modern tools message'
if grep -Eq '^(avdmanager|emulator)' "$root/calls"; then fail 'started without modern tools'; fi
printf '%s\n' 'Pkg.Revision=23.0' > "$ANDROID_HOME/cmdline-tools/latest/source.properties"
for invalid in bad missing; do
  reset_case
  rm -f "$root/home/.android/avd/peppy-smoke-api37.ini"
  if [ "$invalid" = bad ]; then
    expect_failure env AVD_TARGET=android-0 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
  else
    expect_failure env AVD_INI=none "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
  fi
  grep -Fq 'AVD target is not android-37.0' "$root/err" || fail "$invalid AVD target message"
  if grep -q '^emulator ' "$root/calls"; then fail "$invalid AVD started emulator"; fi
done
reset_case
env LATE_PID=1 PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS=3 PEPPY_SMOKE_BOOT_STABLE_SECONDS=1 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err" || fail 'late successful adb run failed'
[ "$(grep -c '^emulator ' "$root/calls")" = 2 ] || fail 'late successful adb accepted as readiness'
grep -Fq 'emulator boot timed out' "$root/err" || fail 'late successful adb timeout log'
reset_case
cat > "$root/bin/mktemp" <<'SH'
#!/usr/bin/env bash
if [ "${FAIL_DIAGNOSTIC_MKTEMP:-0}" = 1 ] && [ "$(grep -c '^starting emulator (attempt ' "$TEST_ROOT/err" || :)" = 1 ]; then
  if [ -e "$TEST_ROOT/boot-temp-created" ]; then
    touch "$TEST_ROOT/diagnostic-mktemp-failed"
    exit 1
  fi
  touch "$TEST_ROOT/boot-temp-created"
fi
exec /usr/bin/mktemp "$@"
SH
chmod +x "$root/bin/mktemp"
rm -f "$root/boot-temp-created" "$root/diagnostic-mktemp-failed"
env FAIL_DIAGNOSTIC_MKTEMP=1 BOOT_MODE=second PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS=3 PEPPY_SMOKE_BOOT_STABLE_SECONDS=1 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err" || fail 'diagnostic mktemp prevented retry'
[ -e "$root/diagnostic-mktemp-failed" ] || fail 'diagnostic mktemp failure not exercised'
[ "$(grep -c '^emulator ' "$root/calls")" = 2 ] || fail 'diagnostic mktemp prevented retry'
grep -q 'Filesystem' "$root/err" || fail 'host diagnostics missing after mktemp failure'
rm "$root/bin/mktemp"
reset_case
start=$SECONDS
env HANG_ADB=1 RESIST_TERM=1 PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS=4 PEPPY_SMOKE_BOOT_STABLE_SECONDS=1 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err" &
runner=$!
( sleep 20 & timer=$!; trap 'kill "$timer" 2>/dev/null || :; wait "$timer" 2>/dev/null || :; exit 0' TERM; wait "$timer" || :; kill -KILL "$runner" 2>/dev/null || : ) &
guard=$!
status=0
wait "$runner" || status=$?
kill "$guard" 2>/dev/null || :
wait "$guard" 2>/dev/null || :
[ "$status" = 0 ] || fail 'hung adb or TERM-resistant emulator blocked retry'
[ $((SECONDS - start)) -lt 20 ] || fail 'hung boot exceeded budget'
[ "$(grep -c '^emulator ' "$root/calls")" = 2 ] || fail 'hung boot did not retry'
while read -r pid; do kill -0 "$pid" 2>/dev/null && fail 'hung adb leaked'; done < "$root/hung-adb"
first_pid=$(tail -n 2 "$root/pids" | head -n 1)
kill -0 "$first_pid" 2>/dev/null && fail 'TERM-resistant emulator leaked'
for mode in state diagnostics; do
  reset_case
  : > "$root/hung-adb"
  if [ "$mode" = state ]; then
    printf '%s\n' 100 200 > "$root/system-pids"
    boot_mode=success
  else
    boot_mode=second
  fi
  env HANG_ADB="$mode" BOOT_MODE="$boot_mode" PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS=4 PEPPY_SMOKE_BOOT_STABLE_SECONDS=1 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err" &
  runner=$!
  ( sleep 20 & timer=$!; trap 'kill "$timer" 2>/dev/null || :; wait "$timer" 2>/dev/null || :; exit 0' TERM; wait "$timer" || :; kill -KILL "$runner" 2>/dev/null || : ) &
  guard=$!
  status=0
  wait "$runner" || status=$?
  kill "$guard" 2>/dev/null || :
  wait "$guard" 2>/dev/null || :
  [ "$status" = 0 ] || fail "hung $mode blocked retry"
  [ -s "$root/hung-adb" ] || fail "hung $mode fixture not exercised"
  [ "$(grep -c '^emulator ' "$root/calls")" = 2 ] || fail "hung $mode did not retry"
  while read -r pid; do kill -0 "$pid" 2>/dev/null && fail "hung $mode adb leaked"; done < "$root/hung-adb"
done
reset_case
for bad in 00 08 999999999999999999999999999999; do
  for variable in PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS PEPPY_SMOKE_BOOT_POLL_SECONDS PEPPY_SMOKE_BOOT_STABLE_SECONDS; do
    expect_failure env "$variable=$bad" "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
    grep -Fq 'positive integer seconds' "$root/err" || fail "invalid timing $variable=$bad"
  done
done
reset_case
run_start
[ "$(cat "$root/avdmanager-avd-home")" = "$root/home/.android/avd" ] || fail 'avdmanager AVD directory'
[ "$(cat "$root/emulator-avd-home")" = "$root/home/.android/avd" ] || fail 'emulator AVD directory'
[ -d "$root/home/.android/avd" ] || fail 'AVD directory not created'
avd_config="$root/home/.android/avd/peppy-smoke-api37.avd/config.ini"
[ "$(sort "$avd_config" | tr '\n' ' ')" = 'disk.dataPartition.size=6G hw.cpu.ncore=4 hw.lcd.density=420 hw.ramSize=3072 ' ] || fail 'AVD sizing'
[ "$(cat "$root/out")" = emulator-5554 ] || fail stdout
[ "$(wc -l < "$root/out" | tr -d ' ')" = 1 ] || fail stdout
grep -Fq 'sdkmanager emulator platform-tools system-images;android-37.0;google_apis;x86_64' "$root/calls" || fail image
grep -Fq 'avdmanager create avd --force --name peppy-smoke-api37 --package system-images;android-37.0;google_apis;x86_64 --device pixel_6' "$root/calls" || fail avd
grep -Fxq 'emulator -avd peppy-smoke-api37 -port 5554 -no-window -no-audio -no-boot-anim -no-snapshot -gpu swiftshader_indirect' "$root/calls" || fail emulator
[ "$(grep -c 'shell pidof system_server' "$root/calls")" -ge 2 ] || fail 'stability window not observed'
[ "$(grep -c 'shell am get-started-user-state 0' "$root/calls")" -ge 1 ] || fail 'user unlock not checked'
reset_case
USER_MODE=slow run_start
[ "$(cat "$root/out")" = emulator-5554 ] || fail 'slow user unlock'
[ "$(grep -c 'shell am get-started-user-state 0' "$root/calls")" -ge 4 ] || fail 'slow user unlock not awaited'
reset_case
expect_failure env USER_MODE=never PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS=3 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
[ "$(grep -c '^emulator ' "$root/calls")" = 2 ] || fail 'user never unlocked launch count'
grep -Fq 'emulator boot timed out or adb failed (attempt 2)' "$root/err" || fail 'user never unlocked timeout'
grep -Fq 'emulator log sentinel' "$root/err" || fail 'user never unlocked log'
reset_case
rm -rf "$root/home/.android/avd/peppy-smoke-api37.avd"
AVD_CONFIG=none expect_failure run_start
grep -Fq 'AVD config missing' "$root/err" || fail 'missing AVD config message'
if grep -q '^emulator ' "$root/calls"; then fail 'emulator started without an AVD config'; fi
reset_case
(serial=$("$script_dir/start-smoke-emulator.sh" 2> "$root/err"); printf '%s' "$serial" > "$root/serial") &
capture=$!
for _ in $(seq 1 30); do
  kill -0 "$capture" 2>/dev/null || break
  sleep 1
done
if kill -0 "$capture" 2>/dev/null; then kill "$capture" 2>/dev/null || :; fail 'command substitution hung'; fi
wait "$capture" || fail 'command substitution failed'
[ "$(cat "$root/serial")" = emulator-5554 ] || fail 'command substitution serial'
reset_case
TEST_OS=Darwin TEST_ARCH=arm64 PEPPY_SMOKE_KVM_DEVICE="$root/missing" run_start
grep -Fq 'system-images;android-37.0;google_apis;arm64-v8a' "$root/calls" || fail arm64
reset_case
expect_failure env TEST_ARCH=unknown "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
expect_failure env PEPPY_SMOKE_KVM_DEVICE="$root/missing" "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
[ ! -s "$root/calls" ] || fail 'KVM check ran tools'
expect_failure env SDK_FAIL=1 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
reset_case
BOOT_MODE=second PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS=9 run_start
[ "$(grep -c '^emulator ' "$root/calls")" = 2 ] || fail retry
[ -s "$root/killed" ] || fail retry
reset_case
PM_MODE=flaky run_start
[ "$(cat "$root/out")" = emulator-5554 ] || fail 'pm retry'
[ "$(grep -c 'shell pm path' "$root/calls")" -ge 2 ] || fail 'pm retry'
reset_case
printf '%s\n' 100 200 > "$root/system-pids"
run_start
[ "$(cat "$root/out")" = emulator-5554 ] || fail 'system server restart'
grep -Fq 'boot not stable: system_server' "$root/err" || fail 'system server restart log'
[ "$(grep -c 'shell pidof system_server' "$root/calls")" -ge 3 ] || fail 'system server window reset'
reset_case
PM_MODE=gap run_start
[ "$(cat "$root/out")" = emulator-5554 ] || fail 'package service gap'
grep -Fq 'boot not stable: system_server' "$root/err" || fail 'package service gap log'
[ "$(grep -c 'shell pm path' "$root/calls")" -ge 3 ] || fail 'package service gap window reset'
reset_case
: > "$root/system-pids"
for pid in $(seq 100 199); do printf '%s\n' "$pid" >> "$root/system-pids"; done
expect_failure env PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS=9 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
grep -Fq 'boot not stable: system_server' "$root/err" || fail 'churning pid log'
grep -Fq 'emulator boot timed out or adb failed (attempt 2)' "$root/err" || fail 'churning pid timeout'
reset_case
expect_failure env PEPPY_SMOKE_BOOT_STABLE_SECONDS=0 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
grep -Fq 'boot timeout, poll interval and stability window must be positive integer seconds' "$root/err" || fail 'stability zero'
[ ! -s "$root/calls" ] || fail 'stability validation ran tools'
expect_failure env PEPPY_SMOKE_BOOT_STABLE_SECONDS=soon "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
grep -Fq 'boot timeout, poll interval and stability window must be positive integer seconds' "$root/err" || fail 'stability word'
reset_case
expect_failure env PM_MODE=never PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS=5 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
if [ "$(grep -c '^emulator ' "$root/calls")" != 2 ] || ! grep -Fq 'emulator boot timed out or adb failed (attempt 2)' "$root/err"; then fail 'pm timeout'; fi
reset_case
start=$SECONDS
expect_failure env EMU_MODE=exit PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS=30 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
[ $((SECONDS - start)) -lt 10 ] || fail 'early exit waited for timeout'
if [ "$(grep -c '^emulator ' "$root/calls")" != 2 ] || ! grep -Fq 'emulator exited before boot completed (attempt 1)' "$root/err" || ! grep -Fq 'emulator log sentinel' "$root/err"; then fail 'early exit'; fi
reset_case
expect_failure env BOOT_MODE=never PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS=5 "$script_dir/start-smoke-emulator.sh" > "$root/out" 2> "$root/err"
[ "$(grep -c '^emulator ' "$root/calls")" = 2 ] || fail 'failure launch count'
grep -q 'emulator log sentinel' "$root/err" || fail 'failure log'
mv "$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" "$root/sdkmanager"
expect_failure run_start
grep -q 'required Android tool missing' "$root/err" || fail 'missing sdkmanager'

reset_case
"$script_dir/universal-apk-from-aab.sh" "$root/aab" "$root/output.apk" > "$root/out" 2> "$root/err"
[ "$(cat "$root/output.apk")" = apk-content ] || fail 'APK content'
grep -Fq 'build-apks --mode=universal' "$root/calls" || fail bundletool
grep -Fq -- '--ks-pass=pass:peppy-smoke --ks-key-alias=peppy-smoke --key-pass=pass:peppy-smoke' "$root/calls" || fail 'bundletool signing'
[ ! -e "$(cat "$root/keystore-path")" ] || fail 'keystore cleanup'
expect_failure env BUNDLETOOL_JAR= "$script_dir/universal-apk-from-aab.sh" "$root/aab" "$root/new.apk" 2> "$root/err"
grep -Fq 'BUNDLETOOL_JAR must name the verified bundletool JAR' "$root/err" || fail jar
expect_failure "$script_dir/universal-apk-from-aab.sh" "$root/missing" "$root/new.apk" 2> "$root/err"
expect_failure "$script_dir/universal-apk-from-aab.sh" "$root/aab" "$root/output.apk" 2> "$root/err"
expect_failure env NO_APK=1 "$script_dir/universal-apk-from-aab.sh" "$root/aab" "$root/new.apk" 2> "$root/err"
grep -q 'missing universal.apk' "$root/err" || fail 'missing apk'
status=0
"$script_dir/universal-apk-from-aab.sh" > "$root/out" 2> "$root/err" || status=$?
[ "$status" = 2 ] || fail usage
printf 'android emulator helper tests passed\n'
