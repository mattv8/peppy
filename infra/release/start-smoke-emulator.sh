#!/usr/bin/env bash
# Provisions and boots the smoke-test Android emulator, leaving it running.
# Ready means boot completed, user 0 unlocked, package service answering, and a stable system_server for the window.
# Stdout is only the emulator serial; all other output goes to stderr.
# PEPPY_SMOKE_KVM_DEVICE, PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS, PEPPY_SMOKE_BOOT_POLL_SECONDS and
# PEPPY_SMOKE_BOOT_STABLE_SECONDS (default 20, the system_server stability window) exist for the tests.
set -euo pipefail

[ "$#" -eq 0 ] || { echo "usage: $0" >&2; exit 2; }

avd_name=peppy-smoke-api37
port=5554
serial=emulator-$port
kvm_device=${PEPPY_SMOKE_KVM_DEVICE:-/dev/kvm}

if [ "$(uname -s)" = Linux ]; then
  if [ ! -r "$kvm_device" ] || [ ! -w "$kvm_device" ]; then
    echo 'KVM is unavailable; the workflow must enable KVM' >&2
    exit 1
  fi
fi

case "$(uname -m)" in
  x86_64) abi=x86_64 ;;
  arm64|aarch64) abi=arm64-v8a ;;
  *) echo 'unsupported host architecture' >&2; exit 1 ;;
esac

sdk=${ANDROID_HOME:-}
[ -n "$sdk" ] || { echo 'ANDROID_HOME is required' >&2; exit 1; }
sdkmanager="$sdk/cmdline-tools/latest/bin/sdkmanager"
[ -x "$sdkmanager" ] || { echo "required Android tool missing: $sdkmanager" >&2; exit 1; }

avd_target=android-37.0
image="system-images;$avd_target;google_apis;$abi"
# With XDG_CONFIG_HOME set, as on hosted runners, avdmanager and the emulator pick different AVD directories.
export ANDROID_AVD_HOME="${ANDROID_AVD_HOME:-$HOME/.android/avd}"
mkdir -p "$ANDROID_AVD_HOME"
log="${RUNNER_TEMP:-${TMPDIR:-/tmp}}/peppy-smoke-emulator.log"
timeout=${PEPPY_SMOKE_BOOT_TIMEOUT_SECONDS:-300}
poll=${PEPPY_SMOKE_BOOT_POLL_SECONDS:-2}
stable=${PEPPY_SMOKE_BOOT_STABLE_SECONDS:-20}

require_positive_integer() {
  case "$1" in ''|0*|*[!0-9]*) return 1 ;; esac
  [ "${#1}" -le 6 ]
}

if ! require_positive_integer "$timeout" || ! require_positive_integer "$poll" || ! require_positive_integer "$stable"; then
  echo 'boot timeout, poll interval and stability window must be positive integer seconds' >&2
  exit 1
fi

cmdline_tools_major() {
  local revision
  revision=$(sed -n 's/^Pkg\.Revision=//p' "$1/source.properties" 2>/dev/null) || revision=
  revision=${revision%%.*}
  case "$revision" in ''|0*|*[!0-9]*) revision=0 ;; esac
  printf '%s\n' "$revision"
}

find_modern_avdmanager() {
  local dir major best=0 selected=
  for dir in "$sdk"/cmdline-tools/*; do
    [ -x "$dir/bin/avdmanager" ] || continue
    major=$(cmdline_tools_major "$dir")
    if [ "$major" -ge 20 ] && [ "$major" -gt "$best" ]; then
      best=$major
      selected="$dir/bin/avdmanager"
    fi
  done
  [ -n "$selected" ] || return 1
  printf '%s\n' "$selected"
}

verify_avd_target() {
  local ini="$ANDROID_AVD_HOME/$avd_name.ini"
  if [ -f "$ini" ] && tr -d '\r' < "$ini" | grep -Fqx "target=$avd_target"; then
    return 0
  fi
  echo "AVD target is not $avd_target: $ini" >&2
  if [ -f "$ini" ]; then grep '^target=' "$ini" >&2 || :; fi
  return 1
}

install_sdk() {
  local status modern_avdmanager
  modern_avdmanager=$(find_modern_avdmanager) || modern_avdmanager=
  set +e
  set +o pipefail
  if [ -n "$modern_avdmanager" ]; then
    yes | "$sdkmanager" emulator platform-tools "$image" >&2
    status=${PIPESTATUS[1]}
  else
    # cmdline-tools < 20 writes target=android-0 for android-37.0, causing a SurfaceFlinger crash loop.
    yes | "$sdkmanager" 'cmdline-tools;latest' emulator platform-tools "$image" >&2
    status=${PIPESTATUS[1]}
  fi
  set -o pipefail
  set -e
  [ "$status" -eq 0 ] || { echo 'sdkmanager failed' >&2; return 1; }
  modern_avdmanager=$(find_modern_avdmanager) || { echo "cmdline-tools >= 20 is required for $avd_target AVD creation" >&2; return 1; }
  echo "using avdmanager: $modern_avdmanager" >&2
  echo no | "$modern_avdmanager" create avd --force --name "$avd_name" --package "$image" --device pixel_6 >&2
  verify_avd_target
  size_avd
}

# avdmanager's defaults leave too little memory and data space to install and run the app.
size_avd() {
  local config="$ANDROID_AVD_HOME/$avd_name.avd/config.ini"
  [ -f "$config" ] || { echo "AVD config missing: $config" >&2; return 1; }
  grep -v -E '^(hw\.ramSize|hw\.cpu\.ncore|disk\.dataPartition\.size)=' "$config" > "$config.sized" || :
  printf '%s\n' hw.ramSize=3072 hw.cpu.ncore=4 disk.dataPartition.size=6G >> "$config.sized"
  mv "$config.sized" "$config"
}

emulator_alive() {
  kill -0 "$emulator_pid" 2>/dev/null
}

# Uses the deadline of the calling wait_for_boot.
sleep_before_deadline() {
  local remaining=$((deadline - SECONDS))
  if [ "$remaining" -le 0 ]; then
    return 0
  fi
  if [ "$remaining" -lt "$poll" ]; then
    sleep "$remaining"
  else
    sleep "$poll"
  fi
}

# Runs the command with stdout in the output file. A watchdog kills it if the deadline passes or the emulator exits first.
run_before_deadline() {
  local output=$1 pid watchdog status=0
  shift
  : > "$output" || return 1
  [ "$SECONDS" -lt "$deadline" ] || return 1
  emulator_alive || return 1
  "$sdk/platform-tools/adb" -s "$serial" "$@" > "$output" 2>/dev/null &
  pid=$!
  (
    timer=
    trap 'if [ -n "$timer" ]; then kill "$timer" 2>/dev/null || :; wait "$timer" 2>/dev/null || :; fi; exit 0' TERM
    while [ "$SECONDS" -lt "$deadline" ] && emulator_alive; do
      sleep 1 & timer=$!
      wait "$timer" || :
      timer=
    done
    kill "$pid" 2>/dev/null || exit 0
    sleep 1 & timer=$!
    wait "$timer" || :
    timer=
    kill -KILL "$pid" 2>/dev/null || :
  ) > /dev/null 2>&1 &
  watchdog=$!
  wait "$pid" || status=$?
  kill "$watchdog" 2>/dev/null || :
  wait "$watchdog" 2>/dev/null || :
  [ "$SECONDS" -lt "$deadline" ] || return 1
  emulator_alive || return 1
  return "$status"
}

# Prints the trimmed output of an adb command; fails if adb fails. Uses the result file of the calling wait_for_boot.
adb_output() {
  run_before_deadline "$result_file" "$@" || return 1
  tr -d '\r\n' < "$result_file"
}

# Succeeds when boot is complete, user 0 is unlocked and the package service answers. Uses the result file of the calling wait_for_boot.
system_ready() {
  local result
  result=$(adb_output shell getprop sys.boot_completed) || return 1
  [ "$result" = 1 ] || return 1
  result=$(adb_output shell am get-started-user-state 0) || return 1
  [ "$result" = RUNNING_UNLOCKED ] || return 1
  run_before_deadline "$result_file" shell pm path android || return 1
  grep -q '^package:' "$result_file"
}

# Prints the system_server pid; fails if adb fails or reports none.
system_server_pid() {
  local pid
  run_before_deadline "$result_file" shell pidof system_server || return 1
  pid=$(tr -d '\r\n' < "$result_file")
  [ -n "$pid" ] || return 1
  printf '%s\n' "$pid"
}

# One line of boot facts for the log; every probe is best effort.
boot_state() {
  local boot user starts server
  boot=$(adb_output shell getprop sys.boot_completed) || :
  user=$(adb_output shell am get-started-user-state 0) || :
  starts=$(adb_output shell getprop sys.system_server.start_count) || :
  server=$(adb_output shell pidof system_server) || :
  echo "boot_completed=${boot:-?} user=${user:-?} system_server=${server:-none} starts=${starts:-?}"
}

# Evidence for a boot that never became stable: guest crashes and restarts, guest and host resources.
print_boot_diagnostics() {
  local deadline=$((SECONDS + 3)) result_file
  result_file=$(mktemp "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/peppy-smoke-adb.XXXXXX") || result_file=
  {
    if [ -n "$result_file" ]; then
      echo "boot diagnostics: $(boot_state)"
      run_before_deadline "$result_file" logcat -b crash -d -t 120 || :
      cat "$result_file" || :
      run_before_deadline "$result_file" logcat -b all -d || :
      grep -E 'FATAL EXCEPTION IN SYSTEM PROCESS|WATCHDOG|Watchdog.*(KILL|Blocked)|system_server.*(died|crash)|Zygote.*(exit|died)|Shutting down VM|lowmemorykiller|lmkd.*[Kk]ill|Entered the Android system server|Out of memory|No space left' "$result_file" | tail -n 80 || :
      run_before_deadline "$result_file" shell 'df -h /data; head -n 3 /proc/meminfo; nproc' || :
      cat "$result_file" || :
    fi
    df -h "$ANDROID_AVD_HOME" || :
    grep -E 'WARNING|ERROR|FATAL' "$log" | head -n 30 || :
  } >&2
  if [ -n "$result_file" ]; then rm -f "$result_file" || :; fi
}

# Returns 0 once the system is ready with the same system_server pid for the whole stability window.
wait_for_boot() {
  local deadline=$((SECONDS + timeout)) result_file pid window_pid="" window_start=0
  result_file=$(mktemp "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/peppy-smoke-adb.XXXXXX")
  if run_before_deadline "$result_file" wait-for-device; then
    while [ "$SECONDS" -lt "$deadline" ] && emulator_alive; do
      pid=
      if system_ready; then
        pid=$(system_server_pid) || pid=
      fi
      if [ -n "$pid" ] && [ "$pid" = "$window_pid" ]; then
        if [ $((SECONDS - window_start)) -ge "$stable" ] && [ "$SECONDS" -lt "$deadline" ] && emulator_alive; then
          rm -f "$result_file"
          return 0
        fi
      else
        if [ -n "$window_pid" ]; then
          echo "boot not stable: system_server $window_pid -> ${pid:-not ready} after $((SECONDS - window_start)) s; $(boot_state)" >&2
        fi
        window_pid=$pid
        window_start=$SECONDS
      fi
      sleep_before_deadline
    done
  fi
  rm -f "$result_file"
  return 1
}

install_sdk
for tool in "$sdk/emulator/emulator" "$sdk/platform-tools/adb"; do
  [ -x "$tool" ] || { echo "required Android tool missing: $tool" >&2; exit 1; }
done
for attempt in 1 2; do
  echo "starting emulator (attempt $attempt)" >&2
  nohup "$sdk/emulator/emulator" -avd "$avd_name" -port "$port" -no-window -no-audio -no-boot-anim -no-snapshot -gpu swiftshader_indirect > "$log" 2>&1 < /dev/null &
  emulator_pid=$!
  if wait_for_boot; then
    printf '%s\n' "$serial"
    exit 0
  fi
  if emulator_alive; then
    echo "emulator boot timed out or adb failed (attempt $attempt)" >&2
    print_boot_diagnostics
  else
    echo "emulator exited before boot completed (attempt $attempt)" >&2
  fi
  kill "$emulator_pid" 2>/dev/null || :
  (
    timer=
    trap 'if [ -n "$timer" ]; then kill "$timer" 2>/dev/null || :; wait "$timer" 2>/dev/null || :; fi; exit 0' TERM
    sleep 1 & timer=$!
    wait "$timer" || :
    kill -KILL "$emulator_pid" 2>/dev/null || :
  ) > /dev/null 2>&1 &
  killer=$!
  wait "$emulator_pid" 2>/dev/null || :
  kill "$killer" 2>/dev/null || :
  wait "$killer" 2>/dev/null || :
done
tail -n 50 "$log" >&2
exit 1
