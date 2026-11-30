#!/usr/bin/env bash
set -euo pipefail

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
fake_bin="$root/bin"
log="$root/pnpm.log"
mkdir -p "$fake_bin"
mkdir -p "$root/macos/Peppy.app/Contents"
mkdir -p "$root/macos/Peppy.app/Contents/MacOS"
mkdir -p "$root/xcode/Developer"
mkdir -p "$root/dmg"
touch "$root/dmg/Peppy.dmg"
printf 'Peppy executable\n' > "$root/macos/Peppy.app/Contents/MacOS/Peppy"
cat > "$root/macos/Peppy.app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>org.peppy.desktop</string><key>CFBundleName</key><string>Peppy</string><key>CFBundleExecutable</key><string>Peppy</string></dict></plist>
PLIST
cat > "$root/xcode/version.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>26.0</string><key>ProductBuildVersion</key><string>26A1</string></dict></plist>
PLIST

cat > "$fake_bin/pnpm" <<'PNPM'
#!/usr/bin/env bash
set -euo pipefail
printf 'ENV|%s|%s|%s|%s|%s|%s|%s\n' "${APPLE_CERTIFICATE+x}" "${APPLE_SIGNING_IDENTITY-}" "${APPLE_ID+x}" "${TAURI_SIGNING_PRIVATE_KEY+x}" "${PEPPY_UPDATE_PUBLIC_KEY-}" "${RUNNER_OS-}" "${TRUSTED_UPDATE_BUILD-}" >> "$PNPM_LOG"
printf 'ARGV' >> "$PNPM_LOG"
printf '|%s' "$@" >> "$PNPM_LOG"
printf '\n' >> "$PNPM_LOG"
if [[ " $* " == *' tauri build '* ]] && [ -n "${BUILD_ERROR:-}" ]; then
  printf '%s\n' "$BUILD_ERROR" >&2
  exit 42
fi
if [[ " $* " == *' tauri bundle '* ]]; then exit "${BUNDLE_EXIT:-0}"; fi
PNPM
chmod +x "$fake_bin/pnpm"

cat > "$fake_bin/sleep" <<'SLEEP'
#!/usr/bin/env bash
printf 'sleep|%s\n' "$*" >> "$PNPM_LOG"
SLEEP
chmod +x "$fake_bin/sleep"

cat > "$fake_bin/tee" <<'TEE'
#!/usr/bin/env bash
if [ "${TEE_FAIL:-false}" = true ]; then cat >/dev/null; exit 91; fi
exec /usr/bin/tee "$@"
TEE
chmod +x "$fake_bin/tee"

cat > "$fake_bin/codesign" <<'CODESIGN'
#!/usr/bin/env bash
printf 'codesign|%s\n' "$*" >> "$PNPM_LOG"
[ "${PEPPY_APP_STORE_FAIL-}" != sign ] || { [[ "$*" == *'--force --sign'* ]] && exit 74; }
[ "${PEPPY_APP_STORE_FAIL-}" != verify ] || { [[ "$*" == *'--verify --deep'* ]] && exit 74; }
if [[ "$*" == *-dvvv* ]]; then
  if [[ "$*" == *'.app'* ]]; then
    authority="${CODESIGN_APP_AUTHORITY-Developer ID Application: Peppy (team)}"
    team_id="${CODESIGN_APP_TEAM_ID-team}"
    flags="${CODESIGN_APP_FLAGS-0x10000(runtime)}"
  else
    authority="${CODESIGN_DMG_AUTHORITY-Developer ID Application: Peppy (team)}"
    team_id="${CODESIGN_DMG_TEAM_ID-team}"
    flags="${CODESIGN_DMG_FLAGS-0x0(none)}"
  fi
  printf 'Authority=%s\n' "$authority" >&2
  printf 'TeamIdentifier=%s\n' "$team_id" >&2
  printf 'CodeDirectory v=20500 size=123 flags=%s hashes=4+7 location=embedded\n' "$flags" >&2
fi
if [[ "$*" == *'--entitlements :-'* ]]; then
  printf '<plist><dict><key>com.apple.security.app-sandbox</key><%s/><key>com.apple.application-identifier</key><string>%s</string><key>com.apple.developer.team-identifier</key><string>%s</string></dict></plist>\n' "${CODESIGN_SANDBOX_VALUE-true}" "${CODESIGN_APPLICATION_IDENTIFIER-team.org.peppy.desktop}" "${CODESIGN_TEAM_IDENTIFIER-team}"
fi
if [[ "$*" == *'--entitlements '* && "$*" != *'--entitlements :-'* ]]; then
  entitlements=''
  previous=''
  for argument in "$@"; do
    [ "$previous" != --entitlements ] || { entitlements="$argument"; break; }
    previous="$argument"
  done
  printf 'entitlements|%s|%s\n' "$(/usr/bin/plutil -extract 'com\.apple\.application-identifier' raw -o - "$entitlements")" "$(/usr/bin/plutil -extract 'com\.apple\.developer\.team-identifier' raw -o - "$entitlements")" >> "$PNPM_LOG"
fi
if [[ "$*" == *'-d -r-'* ]]; then printf 'designated => certificate leaf[subject.OU] = "team"\n' >&2; fi
CODESIGN
chmod +x "$fake_bin/codesign"

cat > "$fake_bin/spctl" <<'SPCTL'
#!/usr/bin/env bash
printf 'spctl|%s\n' "$*" >> "$PNPM_LOG"
if [[ "$*" == *'--type open'* && "$*" == *.dmg ]] && [ "${SPCTL_DMG_EXIT-0}" != 0 ]; then exit "${SPCTL_DMG_EXIT}"; fi
SPCTL
chmod +x "$fake_bin/spctl"

cat > "$fake_bin/xcrun" <<'XCRUN'
#!/usr/bin/env bash
printf 'xcrun|%s\n' "$*" >> "$PNPM_LOG"
if [ "$1" = --sdk ] && [ "$2" = macosx ] && [ "$3" = --show-sdk-version ]; then
  printf '26.0\n'
fi
if [ "$1" = --sdk ] && [ "$2" = macosx ] && [ "$3" = --show-sdk-build-version ]; then
  printf '26A1\n'
fi
if [ "$1" = notarytool ] && [ "$2" = submit ]; then
  if [ "${NOTARY_MALFORMED-false}" = true ]; then
    printf '{bad json\n'
  else
    printf '{"id":"%s","status":"%s"}\n' "${NOTARY_ID-stub-submission-id}" "${NOTARY_STATUS-Accepted}"
  fi
  [ "${NOTARY_EXIT-0}" = 0 ] || exit "${NOTARY_EXIT}"
fi
if [ "$1" = stapler ] && [ "$2" = staple ] && [[ "$3" == *.dmg ]]; then
  [ "${STAPLER_STAPLE_EXIT-0}" = 0 ] || exit "${STAPLER_STAPLE_EXIT}"
fi
if [ "$1" = stapler ] && [ "$2" = validate ] && [[ "$3" == *.dmg ]]; then
  [ "${STAPLER_VALIDATE_EXIT-0}" = 0 ] || exit "${STAPLER_VALIDATE_EXIT}"
fi
XCRUN
chmod +x "$fake_bin/xcrun"

cat > "$fake_bin/xcode-select" <<'XCODESELECT'
#!/usr/bin/env bash
printf '%s/xcode/Developer\n' "$(dirname "$PNPM_LOG")"
XCODESELECT
chmod +x "$fake_bin/xcode-select"

cat > "$fake_bin/security" <<'SECURITY'
#!/usr/bin/env bash
set -euo pipefail
if [ "$1" = import ]; then
  printf 'security|import\n' >> "$PNPM_LOG"
else
  printf 'security|%s\n' "$*" >> "$PNPM_LOG"
fi
if [ "$1" = list-keychains ]; then
  if [[ " $* " == *' -s '* ]]; then
    [ "${PEPPY_APP_STORE_FAIL-}" != search-list-update ] || exit 80
    [ -z "${SEARCH_LIST_STATE:-}" ] || printf '%s\n' "$@" > "$SEARCH_LIST_STATE"
  else
    [ "${PEPPY_APP_STORE_FAIL-}" != search-list-capture ] || exit 79
    printf '    "%s"\n' "${INITIAL_KEYCHAIN-original.keychain-db}"
  fi
fi
if [ "$1" = create-keychain ]; then
  [ "${PEPPY_APP_STORE_FAIL-}" != create-foreign ] || exit 78
  [ -z "${KEYCHAIN_STATE:-}" ] || touch "$KEYCHAIN_STATE/$(basename "${!#}")"
fi
if [ "$1" = delete-keychain ]; then
  [ "${SECURITY_DELETE_EXIT-0}" = 0 ] || exit "${SECURITY_DELETE_EXIT}"
  [ -z "${KEYCHAIN_STATE:-}" ] || rm -f "$KEYCHAIN_STATE/$(basename "${!#}")"
fi
if [ "$1" = import ]; then
  import_count=1
  if [ -n "${IMPORT_COUNT:-}" ]; then
    import_count=$(cat "$IMPORT_COUNT")
    import_count=$((import_count + 1))
    printf '%s' "$import_count" > "$IMPORT_COUNT"
  fi
  format='' type=''
  shift
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -f) format=$2; shift 2 ;;
      -t) type=$2; shift 2 ;;
      -k|-P|-T) shift 2 ;;
      *) shift ;;
    esac
  done
  if [ "$format" != pkcs12 ] || [ "$type" != agg ]; then
    printf 'security import requires explicit PKCS12 aggregate format\n' >&2
    exit 72
  fi
  [ "${PEPPY_APP_STORE_FAIL-}" != "import-$import_count" ] || exit 73
  exit 0
fi
if [ "$1" = cms ]; then
  printf '<plist><dict><key>Entitlements</key><dict><key>com.apple.developer.team-identifier</key><string>%s</string><key>com.apple.application-identifier</key><string>%s</string></dict></dict></plist>\n' "${SECURITY_PROFILE_TEAM-team}" "${SECURITY_PROFILE_APPLICATION_IDENTIFIER-team.org.peppy.desktop}"
fi
SECURITY
chmod +x "$fake_bin/security"

cat > "$fake_bin/uuidgen" <<'UUIDGEN'
#!/usr/bin/env bash
set -euo pipefail
count=1
if [ -n "${UUIDGEN_COUNT:-}" ]; then
  count=$(cat "$UUIDGEN_COUNT")
  count=$((count + 1))
  printf '%s' "$count" > "$UUIDGEN_COUNT"
fi
[ "${PEPPY_APP_STORE_FAIL-}" != uuid ] || exit 77
if [ "$count" = 1 ]; then
  printf 'fixture-keychain\n'
else
  printf 'fixture-password\n'
fi
UUIDGEN
chmod +x "$fake_bin/uuidgen"

cat > "$fake_bin/productbuild" <<'PRODUCTBUILD'
#!/usr/bin/env bash
printf 'productbuild|%s\n' "$*" >> "$PNPM_LOG"
[ "${PEPPY_APP_STORE_FAIL-}" != package ] || exit 75
touch "${!#}"
PRODUCTBUILD
chmod +x "$fake_bin/productbuild"

cat > "$fake_bin/pkgutil" <<'PKGUTIL'
#!/usr/bin/env bash
set -euo pipefail
printf 'pkgutil|%s\n' "$*" >> "$PNPM_LOG"
if [ "$1" = --expand-full ]; then
  [ ! -e "$3" ] || exit 78
  mkdir -p "$3/Payload/Applications"
  cp -R "$(dirname "$PNPM_LOG")/macos/Peppy.app" "$3/Payload/Applications/"
fi
PKGUTIL
chmod +x "$fake_bin/pkgutil"

cat > "$fake_bin/xattr" <<'XATTR'
#!/usr/bin/env bash
if [ "${TEST_XATTR_MODE:-}" = fail ]; then exit 7; fi
if [ "${TEST_XATTR_MODE:-}" = marker ]; then printf 'com.apple.quarantine\n'; head -c 131072 /dev/zero | tr '\0' x; fi
exit 0
XATTR
chmod +x "$fake_bin/xattr"

cat > "$fake_bin/lipo" <<'LIPO'
#!/usr/bin/env bash
printf 'x86_64 arm64\n'
LIPO
chmod +x "$fake_bin/lipo"

cat > "$fake_bin/strings" <<'STRINGS'
#!/usr/bin/env bash
if [ "${TEST_STRINGS_MODE:-}" = fail ]; then exit 7; fi
if [ "${TEST_STRINGS_MODE:-}" = marker ]; then printf 'latest.json\n'; head -c 131072 /dev/zero | tr '\0' x; exit 0; fi
cat "$1"
STRINGS
chmod +x "$fake_bin/strings"

cat > "$fake_bin/python3" <<'PYTHON'
#!/usr/bin/env bash
if [ "$1" = -m ] && [ "$2" = venv ]; then
  mkdir -p "$3/bin"
  cat > "$3/bin/pip" <<'PIP'
#!/usr/bin/env bash
exit 0
PIP
cat > "$3/bin/python" <<'PY'
#!/usr/bin/env bash
printf 'repair|%s\n' "$*" >> "$PNPM_LOG"
[ "${PEPPY_DMG_REPAIR_TEST_FAIL:-}" != true ] || exit 1
PY
  chmod +x "$3/bin/pip" "$3/bin/python"
  exit 0
fi
if [[ "$*" == *repair_dmg.py* ]]; then
  printf 'repair|%s\n' "$*" >> "$PNPM_LOG"
  exit 0
fi
exec /usr/bin/python3 "$@"
PYTHON
chmod +x "$fake_bin/python3"

cat > "$fake_bin/mktemp" <<'MKTEMP'
#!/usr/bin/env bash
set -euo pipefail
count=0
if [ -n "${MKTEMP_COUNT:-}" ]; then
  count=$(cat "$MKTEMP_COUNT")
  count=$((count + 1))
  printf '%s' "$count" > "$MKTEMP_COUNT"
  [ "${PEPPY_APP_STORE_FAIL-}" != "allocation-$count" ] || exit 76
fi
if [ -n "${PRIVATE_PATHS:-}" ] && [ "$#" = 0 ]; then
  path=$(/usr/bin/mktemp "$TMPDIR/peppy-test.XXXXXX")
else
  path=$(/usr/bin/mktemp "$@")
fi
[ -z "${PRIVATE_PATHS:-}" ] || printf '%s\n' "$path" >> "$PRIVATE_PATHS"
printf '%s\n' "$path"
MKTEMP
chmod +x "$fake_bin/mktemp"

sourceable="$root/build-desktop-bundles-functions.sh"
sed '/^if \[ "\$macos_distribution" = app-store \]; then/,$d' "$script_dir/build-desktop-bundles.sh" > "$sourceable"
# shellcheck source=/dev/null
source "$sourceable"
test "$(xcode_dtxcode 16.2)" = 1620
test "$(xcode_dtxcode 26.0.1)" = 2601
test "$(xcode_dtxcode 26.1)" = 2610
if xcode_dtxcode 26.1.2.3 >/dev/null 2>&1; then
  printf 'expected invalid Xcode version to fail\n' >&2
  exit 1
fi

run_bundles() {
  local macos_mode="${8-developer-id}"
  local windows_mode="${9-authenticode}"
  : > "$log"
  PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS="$1" BUNDLES="$2" VERSION="$3" \
    TRUSTED_UPDATE_BUILD="$4" PEPPY_UPDATE_CHANNEL="${5-}" \
    PEPPY_UPDATE_PUBLIC_KEY="${6-}" TAURI_SIGNING_PRIVATE_KEY="${7-}" \
    PEPPY_MACOS_SIGNING_MODE="$macos_mode" PEPPY_WINDOWS_SIGNING_MODE="$windows_mode" \
    PEPPY_DMG_OUTPUT_DIR="$root/dmg" \
    "$script_dir/build-desktop-bundles.sh"
}

assert_trusted_updater_config() {
  node -e 'const updater = JSON.parse(process.argv[1]).plugins?.updater; if (updater?.pubkey !== "public-key" || JSON.stringify(updater?.endpoints) !== JSON.stringify(["https://github.com/mattv8/peppy/releases/latest/download/latest.json"])) process.exit(1)' "$1" || {
    echo 'trusted updater config must keep the public key and stable endpoint' >&2
    exit 1
  }
}

assert_effective_macos_metadata() {
  node -e 'const fs = require("fs"); const object = value => value && typeof value === "object" && !Array.isArray(value); const merge = (target, patch) => { if (!object(patch)) return patch; const result = object(target) ? {...target} : {}; for (const [key, value] of Object.entries(patch)) { if (value === null) delete result[key]; else result[key] = object(value) ? merge(result[key], value) : value; } return result; }; const base = JSON.parse(fs.readFileSync("apps/desktop/src-tauri/tauri.conf.json", "utf8")); const macos = JSON.parse(fs.readFileSync("apps/desktop/src-tauri/tauri.macos.conf.json", "utf8")); const release = JSON.parse(process.argv[1]); const config = merge(merge(base, macos), release); if (config.bundle.category !== "SocialNetworking" || config.bundle.macOS?.minimumSystemVersion !== "11.0") process.exit(1);' "$1"
}

run_macos_developer_id() {
  local bundle_targets="${BUNDLE_TARGETS:-app,dmg}"
  env "$@" PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES="$bundle_targets" VERSION=1.2.3 TRUSTED_UPDATE_BUILD=true \
    PEPPY_UPDATE_CHANNEL=stable PEPPY_UPDATE_PUBLIC_KEY=public-key TAURI_SIGNING_PRIVATE_KEY=private-key \
    PEPPY_MACOS_SIGNING_MODE=developer-id APPLE_CERTIFICATE=certificate APPLE_CERTIFICATE_PASSWORD=password \
    APPLE_SIGNING_IDENTITY=identity APPLE_ID=id APPLE_PASSWORD=notary-password APPLE_TEAM_ID=team \
    PEPPY_BUNDLE_OUTPUT_DIR="$root/macos" PEPPY_DMG_OUTPUT_DIR="$root/dmg" "$script_dir/build-desktop-bundles.sh"
}

run_macos_target() {
  : > "$log"
  PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=app,dmg VERSION=1.2.3 TRUSTED_UPDATE_BUILD=false \
    PEPPY_TAURI_TARGET=x86_64-apple-darwin PEPPY_DMG_OUTPUT_DIR="$root/dmg" "$script_dir/build-desktop-bundles.sh"
}

run_macos_target_without_version() {
  : > "$log"
  PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=app,dmg VERSION='' TRUSTED_UPDATE_BUILD=false \
    PEPPY_TAURI_TARGET=x86_64-apple-darwin PEPPY_DMG_OUTPUT_DIR="$root/dmg" "$script_dir/build-desktop-bundles.sh"
}

busy_error=$'error running bundle_dmg.sh\nhdiutil: create failed - Resource busy'
mkdir -p "$root/capture"
: > "$log"
run_macos_developer_id "BUILD_ERROR=$busy_error" PEPPY_TAURI_TARGET=x86_64-apple-darwin TMPDIR="$root/capture"
test "$(grep -c '^ARGV' "$log")" = 2
test "$(grep -c '^sleep|2$' "$log")" = 1
awk '/^sleep\|2$/ { delay = NR } /^ARGV.*\|bundle\|/ { if (!delay || delay >= NR) exit 1; found = 1 } END { if (!found) exit 1 }' "$log"
build_args=$(grep '^ARGV.*|build|' "$log" | sed 's/|build|/|bundle|/; s/|--|--locked$//')
bundle_args=$(grep '^ARGV.*|bundle|' "$log")
test "$build_args" = "$bundle_args"
test "$(grep '^ENV|' "$log" | sort -u | wc -l | tr -d ' ')" = 1
grep -Fq 'repair|' "$log"
grep -Fq "codesign|--verify --strict --verbose=2 $root/dmg/Peppy.dmg" "$log"
grep -Fq 'xcrun|notarytool submit' "$log"
grep -Fq 'xcrun|stapler validate' "$log"
grep -Fq 'spctl|--assess --type open' "$log"
test -z "$(find "$root/capture" -type f -print -quit)"

: > "$log"
BUILD_ERROR="$busy_error" run_macos_target_without_version
test "$(grep -c '^ARGV' "$log")" = 2
grep -Fq '|bundle|--bundles|app,dmg|--target|x86_64-apple-darwin' "$log"
if grep '^ARGV.*|bundle|' "$log" | grep -Eq -- '\|--config\||\|--locked|\|--no-sign|\|--no-default-features'; then
  echo 'unexpected recovery arguments' >&2; exit 1
fi

: > "$log"
if run_macos_developer_id "BUILD_ERROR=$busy_error" CODESIGN_APP_TEAM_ID=wrong-team >/dev/null 2>&1; then
  echo 'recovery must retain strict signature validation' >&2; exit 1
fi
test "$(grep -c '^ARGV' "$log")" = 2
grep -Fq 'repair|' "$log"

: > "$log"
if run_macos_developer_id "BUILD_ERROR=$busy_error" BUNDLE_EXIT=53 TMPDIR="$root/capture" >/dev/null 2>&1; then
  echo 'expected bundle recovery failure' >&2; exit 1
else
  test "$?" = 53
fi
test "$(grep -c '^ARGV' "$log")" = 2
if grep -Eq '^(repair|codesign|xcrun|spctl)\|' "$log"; then echo 'unexpected downstream verification after failed recovery' >&2; exit 1; fi
test -z "$(find "$root/capture" -type f -print -quit)"

for error in 'compilation failed' 'signing failed' 'Resource busy' $'error running bundle_dmg.sh\nhdiutil: create failed - Permission denied' 'hdiutil: create failed - Resource busy'; do
  : > "$log"
  if run_macos_developer_id "BUILD_ERROR=$error" TMPDIR="$root/capture" >/dev/null 2>&1; then
    echo 'unexpected recovery of unmatched failure' >&2; exit 1
  else
    test "$?" = 42
  fi
  test "$(grep -c '^ARGV' "$log")" = 1
  test -z "$(find "$root/capture" -type f -print -quit)"
done
for bundles in app dmg dmg,app app,dmg,deb; do
  : > "$log"
  if BUNDLE_TARGETS="$bundles" run_macos_developer_id "BUILD_ERROR=$busy_error" >/dev/null 2>&1; then
    echo 'unexpected recovery for bundle mode' >&2; exit 1
  fi
  test "$(grep -c '^ARGV' "$log")" = 1
done
for os in Linux Windows; do
  if BUILD_ERROR="$busy_error" run_bundles "$os" app,dmg 1.2.3 false >/dev/null 2>&1; then
    echo 'unexpected recovery on non-macOS runner' >&2; exit 1
  fi
  test "$(grep -c '^ARGV' "$log")" = 1
done
for error in '' "$busy_error"; do
  : > "$log"
  if run_macos_developer_id TEE_FAIL=true "BUILD_ERROR=$error" TMPDIR="$root/capture" >/dev/null 2>&1; then
    echo 'capture failure must fail closed' >&2; exit 1
  else
    test "$?" = 91
  fi
  test "$(grep -c '^ARGV' "$log")" = 1
  if grep -Eq '^(sleep|repair|codesign|xcrun|spctl)\|' "$log"; then
    echo 'capture failure must not retry or run downstream checks' >&2; exit 1
  fi
  test -z "$(find "$root/capture" -type f -print -quit)"
done

assert_developer_id_failure() {
  local expected_diagnostic="$1"
  shift
  local output="$root/developer-id-failure.log"
  : > "$log"
  if run_macos_developer_id "$@" >"$output" 2>&1; then
    printf 'expected Developer ID validation to fail: %s\n' "$expected_diagnostic" >&2
    exit 1
  fi
  grep -Fqx "$expected_diagnostic" "$output"
}

run_bundles Linux 'appimage,deb,rpm' 1.2.3 false
test "$(grep -c '^ARGV' "$log")" = 1
grep -Fq '|build|--bundles|appimage,deb,rpm|--config|{"version":"1.2.3"}|--|--locked' "$log"
grep -Fq 'Linux|false' "$log"
config=$(grep '^ARGV' "$log" | sed -n 's/.*|--config|\(.*\)|--|--locked/\1/p')
node -e 'const config = JSON.parse(process.argv[1]); if (config.productName || config.identifier || config.plugins?.updater?.pubkey) process.exit(1)' "$config"

run_macos_target
grep -Fq '|build|--bundles|app,dmg|--target|x86_64-apple-darwin|--config|{"version":"1.2.3"}|--|--locked' "$log"
if grep -Fq '|--no-sign|' "$log"; then
  printf 'direct-download builds must not disable Tauri signing\n' >&2
  exit 1
fi
run_macos_target_without_version
grep -Fq '|build|--bundles|app,dmg|--target|x86_64-apple-darwin|--|--locked' "$log"

run_bundles Linux 'appimage,deb,rpm' 1.2.3-dev.4 false
test "$(grep -c '^ARGV' "$log")" = 2
grep -Fq '|build|--bundles|appimage,deb|--config|{"version":"1.2.3-dev.4"}|--|--locked' "$log"
grep -Fq '|bundle|--bundles|rpm|--config|' "$log"
grep -Fq '"version":"1.2.3"' "$log"
grep -Fq '"release":"0~dev.4"' "$log"
grep -Fq '"createUpdaterArtifacts":false' "$log"
if grep -Fq -- '--locked' <(grep '|bundle|' "$log") || grep -Fq -- '--no-binary-patching' "$log"; then
  printf 'RPM packaging must use default binary patching without Cargo arguments\n' >&2
  exit 1
fi

run_bundles Linux rpm 1.2.3-staging.5 true staging public-key private-key
grep -Fq '|build|--no-bundle|--config|' "$log"
grep -Fq '"version":"1.2.3-staging.5"' "$log"
grep -Fq '"createUpdaterArtifacts":true' "$log"
grep -Fq '|bundle|--bundles|rpm|--config|' "$log"
grep -Fq '"version":"1.2.3"' "$log"
grep -Fq '"release":"0~staging.5"' "$log"
grep -Fq '"createUpdaterArtifacts":false' "$log"
staging_build_config=$(grep '^ARGV' "$log" | sed -n 's/.*|--config|\(.*\)|--|--locked/\1/p' | head -n 1)
assert_trusted_updater_config "$staging_build_config"
staging_bundle_config=$(grep '^ARGV' "$log" | grep '|bundle|' | sed -n 's/.*|--config|\(.*\)$/\1/p' | head -n 1)
assert_trusted_updater_config "$staging_bundle_config"
node -e 'const entries = require("fs").readFileSync(process.argv[1], "utf8").split("\n").filter(line => line.startsWith("ARGV")); if (!entries.every(line => line.includes("\"productName\":\"Peppy\"") && line.includes("\"identifier\":\"org.peppy.desktop\""))) process.exit(1)' "$log"

: > "$log"
APPLE_CERTIFICATE=stale TAURI_SIGNING_PRIVATE_KEY=stale PATH="$fake_bin:$PATH" PNPM_LOG="$log" \
  RUNNER_OS=macOS BUNDLES=app,dmg VERSION=1.2.3 TRUSTED_UPDATE_BUILD=false \
  PEPPY_MACOS_SIGNING_MODE='' PEPPY_WINDOWS_SIGNING_MODE='' \
  PEPPY_DMG_OUTPUT_DIR="$root/dmg" \
  "$script_dir/build-desktop-bundles.sh"
grep -Fq 'macOS|false' "$log"
grep -Fq 'repair|packaging/macos/dmg/repair_dmg.py --dmg' "$log"

before_repair_failure=$(shasum -a 256 "$root/dmg/Peppy.dmg")
if PEPPY_DMG_REPAIR_TEST_FAIL=true PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=dmg VERSION=1.2.3 \
  TRUSTED_UPDATE_BUILD=false PEPPY_DMG_OUTPUT_DIR="$root/dmg" "$script_dir/build-desktop-bundles.sh" >/dev/null 2>&1; then
  printf 'expected failed DMG repair to fail the build\n' >&2
  exit 1
fi
test "$before_repair_failure" = "$(shasum -a 256 "$root/dmg/Peppy.dmg")"

PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=Windows BUNDLES=nsis,msi VERSION=1.2.3 TRUSTED_UPDATE_BUILD=false \
  PEPPY_MACOS_SIGNING_MODE=invalid PEPPY_WINDOWS_SIGNING_MODE=none APPLE_CERTIFICATE=stale TAURI_SIGNING_PRIVATE_KEY=stale \
  "$script_dir/build-desktop-bundles.sh"
if grep -Fq 'sign-windows-artifact.ps1' "$log"; then
  printf 'untrusted builds must ignore stale signing policy and omit Authenticode configuration\n' >&2
  exit 1
fi

: > "$log"
PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=app,dmg VERSION=1.2.3 TRUSTED_UPDATE_BUILD=true \
  PEPPY_UPDATE_CHANNEL=stable PEPPY_UPDATE_PUBLIC_KEY=public-key TAURI_SIGNING_PRIVATE_KEY=private-key \
  PEPPY_MACOS_SIGNING_MODE=adhoc APPLE_CERTIFICATE=stale APPLE_ID=stale APPLE_PASSWORD=stale APPLE_TEAM_ID=stale \
  PEPPY_BUNDLE_OUTPUT_DIR="$root/macos" PEPPY_DMG_OUTPUT_DIR="$root/dmg" \
  "$script_dir/build-desktop-bundles.sh"
grep -Fq '|-||x|public-key|macOS|true' "$log"
grep -Fq "repair|packaging/macos/dmg/repair_dmg.py --dmg $root/dmg/Peppy.dmg --signing-mode adhoc" "$log"
grep -Fq '"createUpdaterArtifacts":true' "$log"
test "$(grep -c '^spctl|' "$log")" = 0
test "$(grep -c '^xcrun|' "$log")" = 0
macos_adhoc_config=$(grep '^ARGV' "$log" | sed -n 's/.*|--config|\(.*\)|--|--locked/\1/p' | head -n 1)
assert_trusted_updater_config "$macos_adhoc_config"
test "$(grep -c '^codesign|' "$log")" = 1

if PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=app,dmg VERSION=1.2.3 TRUSTED_UPDATE_BUILD=true \
  PEPPY_UPDATE_CHANNEL=stable PEPPY_UPDATE_PUBLIC_KEY=public-key TAURI_SIGNING_PRIVATE_KEY=private-key \
  PEPPY_MACOS_SIGNING_MODE=developer-id "$script_dir/build-desktop-bundles.sh" >/dev/null 2>&1; then
  printf 'expected strict macOS mode without credentials to fail\n' >&2
  exit 1
fi

if PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=Windows BUNDLES=nsis,msi VERSION=1.2.3 TRUSTED_UPDATE_BUILD=true \
  PEPPY_UPDATE_CHANNEL=stable PEPPY_UPDATE_PUBLIC_KEY=public-key TAURI_SIGNING_PRIVATE_KEY=private-key \
  PEPPY_MACOS_SIGNING_MODE=invalid PEPPY_WINDOWS_SIGNING_MODE=none "$script_dir/build-desktop-bundles.sh" >/dev/null 2>&1; then
  printf 'expected trusted unknown mode to fail\n' >&2
  exit 1
fi

: > "$log"
run_macos_developer_id 'CODESIGN_APP_FLAGS=0x10000(library-validation,runtime)'
if grep -Fq '|--no-sign|' "$log"; then
  printf 'Developer ID builds must not disable Tauri signing\n' >&2
  exit 1
fi
test "$(grep -c '^codesign|' "$log")" = 4
test "$(grep -c '^spctl|' "$log")" = 2
test "$(grep -c '^xcrun|' "$log")" = 4
grep -Fq "repair|packaging/macos/dmg/repair_dmg.py --dmg $root/dmg/Peppy.dmg --signing-mode developer-id --identity identity" "$log"
grep -Fq "codesign|-dvvv $root/macos/Peppy.app" "$log"
grep -Fq "codesign|--verify --strict --verbose=2 $root/dmg/Peppy.dmg" "$log"
grep -Fq "codesign|-dvvv $root/dmg/Peppy.dmg" "$log"
grep -Fq "xcrun|notarytool submit $root/dmg/Peppy.dmg --wait --output-format json" "$log"
grep -Fq "xcrun|stapler staple $root/dmg/Peppy.dmg" "$log"
grep -Fq "xcrun|stapler validate $root/dmg/Peppy.dmg" "$log"
grep -Fq "spctl|--assess --type open --verbose=4 $root/dmg/Peppy.dmg" "$log"
config=$(grep '^ARGV' "$log" | sed -n 's/.*|--config|\(.*\)|--|--locked/\1/p' | head -n 1)
node -e 'const config = JSON.parse(process.argv[1]); if (config.productName !== "Peppy" || config.identifier !== "org.peppy.desktop") process.exit(1)' "$config"
assert_effective_macos_metadata "$config"

assert_developer_id_failure "Developer ID signature for $root/macos/Peppy.app does not match APPLE_TEAM_ID" CODESIGN_APP_TEAM_ID=wrong-team
assert_developer_id_failure "$root/macos/Peppy.app is not signed with a Developer ID Application identity" CODESIGN_APP_AUTHORITY='Apple Development: Peppy (team)'
assert_developer_id_failure "$root/macos/Peppy.app is not signed with the hardened runtime" 'CODESIGN_APP_FLAGS=0x0(none)'
assert_developer_id_failure "Developer ID signature for $root/dmg/Peppy.dmg does not match APPLE_TEAM_ID" CODESIGN_DMG_TEAM_ID=wrong-team
assert_developer_id_failure "$root/dmg/Peppy.dmg is not signed with a Developer ID Application identity" CODESIGN_DMG_AUTHORITY='Apple Development: Peppy (team)'
assert_developer_id_failure "repaired DMG notarization status was Invalid, expected Accepted (submission stub-submission-id)" NOTARY_STATUS=Invalid
if grep -Fq "xcrun|stapler staple $root/dmg/Peppy.dmg" "$log" || grep -Fq "xcrun|stapler validate $root/dmg/Peppy.dmg" "$log"; then
  printf 'invalid notarization must not staple the DMG\n' >&2
  exit 1
fi
assert_developer_id_failure "repaired DMG notarization submission failed for $root/dmg/Peppy.dmg (submission stub-submission-id)" NOTARY_EXIT=1
assert_developer_id_failure "repaired DMG notarization returned malformed JSON for $root/dmg/Peppy.dmg" NOTARY_MALFORMED=true
assert_developer_id_failure "could not staple repaired DMG $root/dmg/Peppy.dmg" STAPLER_STAPLE_EXIT=1
assert_developer_id_failure "repaired DMG stapling validation failed for $root/dmg/Peppy.dmg" STAPLER_VALIDATE_EXIT=1
assert_developer_id_failure "Gatekeeper rejected repaired DMG $root/dmg/Peppy.dmg" SPCTL_DMG_EXIT=1

: > "$log"
BUNDLE_TARGETS=app run_macos_developer_id
test "$(grep -c '^codesign|' "$log")" = 2
test "$(grep -c '^spctl|' "$log")" = 1
test "$(grep -c '^xcrun|' "$log")" = 1
if grep -Fq "notarytool submit $root/dmg/Peppy.dmg" "$log" || grep -Fq "codesign|-dvvv $root/dmg/Peppy.dmg" "$log"; then
  printf 'app-only build must not process a stale DMG\n' >&2
  exit 1
fi

: > "$log"
/usr/bin/plutil -replace CFBundleIdentifier -string org.peppy.desktop.dev "$root/macos/Peppy.app/Contents/Info.plist"
if PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=app,dmg VERSION=1.2.3 TRUSTED_UPDATE_BUILD=true \
  PEPPY_UPDATE_CHANNEL=stable PEPPY_UPDATE_PUBLIC_KEY=public-key TAURI_SIGNING_PRIVATE_KEY=private-key \
  PEPPY_MACOS_SIGNING_MODE=adhoc PEPPY_BUNDLE_OUTPUT_DIR="$root/macos" \
  PEPPY_DMG_OUTPUT_DIR="$root/dmg" "$script_dir/build-desktop-bundles.sh" >/dev/null 2>&1; then
  printf 'expected trusted macOS bundle with development identity to fail\n' >&2
  exit 1
fi
/usr/bin/plutil -replace CFBundleIdentifier -string org.peppy.desktop "$root/macos/Peppy.app/Contents/Info.plist"
grep -Fq 'codesign|' "$log"
test "$(grep -c '^spctl|' "$log")" = 0

: > "$log"
if PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=Linux BUNDLES=rpm VERSION=1.2.3-staging.5 \
  TRUSTED_UPDATE_BUILD=true PEPPY_UPDATE_CHANNEL=staging PEPPY_UPDATE_PUBLIC_KEY=public-key \
  "$script_dir/build-desktop-bundles.sh" >"$root/missing-credentials.log" 2>&1; then
  printf 'expected trusted build without credentials to fail\n' >&2
  exit 1
fi
test ! -s "$log"
grep -Fq 'TAURI_SIGNING_PRIVATE_KEY is required for trusted update builds' "$root/missing-credentials.log"

if PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=Linux BUNDLES=rpm VERSION=1.2.3-preview.1 \
  TRUSTED_UPDATE_BUILD=false "$script_dir/build-desktop-bundles.sh" >/dev/null 2>&1; then
  printf 'expected unsupported Linux RPM prerelease to fail\n' >&2
  exit 1
fi

GITHUB_WORKSPACE='/fixture path' WIX_VERSION=1.2.3.4 run_bundles Windows 'nsis,msi' 1.2.3 true stable public-key private-key
grep -Fq '"wix":{"version":"1.2.3.4"}' "$log"
grep -Fq 'sign-windows-artifact.ps1' "$log"
grep -Fq '/fixture path' "$log"
config=$(grep '^ARGV' "$log" | sed -n 's/.*|--config|\(.*\)|--|--locked/\1/p' | head -n 1)
node -e 'const config = JSON.parse(process.argv[1]); if (!config.bundle.windows.signCommand) process.exit(1)' "$config"
assert_trusted_updater_config "$config"

GITHUB_WORKSPACE='/fixture path' run_bundles Windows 'nsis,msi' 1.2.3 true stable public-key private-key developer-id none
config=$(grep '^ARGV' "$log" | sed -n 's/.*|--config|\(.*\)|--|--locked/\1/p' | head -n 1)
node -e 'const config = JSON.parse(process.argv[1]); if (config.bundle.createUpdaterArtifacts !== true || config.bundle.windows?.signCommand) process.exit(1)' "$config"
assert_trusted_updater_config "$config"

: > "$log"
env -u PEPPY_MACOS_SIGNING_MODE -u PEPPY_WINDOWS_SIGNING_MODE PATH="$fake_bin:$PATH" PNPM_LOG="$log" \
  RUNNER_OS=Windows BUNDLES=nsis,msi VERSION=1.2.3 TRUSTED_UPDATE_BUILD=true PEPPY_UPDATE_CHANNEL=stable \
  PEPPY_UPDATE_PUBLIC_KEY=public-key TAURI_SIGNING_PRIVATE_KEY=private-key GITHUB_WORKSPACE='/fixture path' \
  "$script_dir/build-desktop-bundles.sh"
config=$(grep '^ARGV' "$log" | sed -n 's/.*|--config|\(.*\)|--|--locked/\1/p' | head -n 1)
node -e 'const config = JSON.parse(process.argv[1]); if (!config.bundle.windows?.signCommand) process.exit(1)' "$config"

: > "$log"
if PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=Linux BUNDLES=appimage,deb,rpm VERSION=1.2.3 TRUSTED_UPDATE_BUILD=true \
  PEPPY_UPDATE_CHANNEL=stable PEPPY_UPDATE_PUBLIC_KEY=public-key TAURI_SIGNING_PRIVATE_KEY=private-key \
  TAURI_SIGNING_PRIVATE_KEY='   ' \
  "$script_dir/build-desktop-bundles.sh" >/dev/null 2>&1; then
  printf 'expected whitespace updater key to fail before build\n' >&2
  exit 1
fi
test ! -s "$log"

: > "$log"
PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=app VERSION=1.2.3 GITHUB_ACTIONS=true MACOS_BUILD_NUMBER=42 \
  TRUSTED_UPDATE_BUILD=false PEPPY_MACOS_DISTRIBUTION=app-store \
  APPLE_MAS_CERTIFICATE_P12=YXBwbGljYXRpb24tY2VydGlmaWNhdGU= APPLE_MAS_CERTIFICATE_PASSWORD=password \
  APPLE_MAS_INSTALLER_CERTIFICATE=aW5zdGFsbGVyLWNlcnRpZmljYXRl APPLE_MAS_PROVISIONING_PROFILE_BASE64=cHJvZmlsZQ== \
  APPLE_MAS_SIGNING_IDENTITY='3rd Party Mac Developer Application: Peppy (team)' APPLE_MAS_INSTALLER_IDENTITY='3rd Party Mac Developer Installer: Peppy (team)' \
  PEPPY_BUNDLE_OUTPUT_DIR="$root/macos" PEPPY_PKG_OUTPUT_DIR="$root/pkg" \
  "$script_dir/build-desktop-bundles.sh"
app_store_config=$(grep '^ARGV' "$log" | sed -n 's/.*|--config|\(.*\)|--|--locked|--no-default-features$/\1/p')
node -e 'const config = JSON.parse(process.argv[1]); if (config.productName !== "Peppy" || config.identifier !== "org.peppy.desktop" || config.bundle?.createUpdaterArtifacts !== false || config.bundle?.macOS?.minimumSystemVersion !== "13.0" || config.bundle?.macOS?.entitlements !== "../../../packaging/macos/app-store/entitlements.plist" || config.bundle?.macOS?.infoPlist !== "../../../packaging/macos/app-store/Info.plist" || config.bundle?.macOS?.files?.["Resources/PrivacyInfo.xcprivacy"] !== "../../../packaging/macos/app-store/PrivacyInfo.xcprivacy" || JSON.stringify(config.plugins?.updater?.endpoints) !== "[]") process.exit(1)' "$app_store_config"
grep -Fq '|build|--bundles|app|--target|universal-apple-darwin|' "$log"
if ! grep -Eq '^ARGV\|.*\|build\|.*\|--no-sign\|.*\|--\|' "$log"; then
  printf 'App Store Tauri assembly must use --no-sign\n' >&2
  exit 1
fi
grep -Fq '|--|--locked|--no-default-features' "$log"
grep -Fq 'productbuild|--component' "$log"
grep -Fq 'security|cms -D' "$log"
grep -Fq 'security|create-keychain' "$log"
grep -Fq 'security|import' "$log"
grep -Fq 'security|list-keychains -d user -s' "$log"
grep -Fq 'security|delete-keychain' "$log"
grep -Fq 'codesign|--force --sign 3rd Party Mac Developer Application: Peppy (team) --keychain' "$log"
grep -Fqx 'entitlements|team.org.peppy.desktop|team' "$log"
grep -Fq 'productbuild|--component' "$log"
grep -Fq 'pkgutil|--check-signature' "$log"
grep -Fq 'pkgutil|--expand-full' "$log"
test -f "$root/pkg/Peppy.pkg"
test -f "$root/pkg/Peppy.Info.plist"
/usr/bin/plutil -extract ITSAppUsesNonExemptEncryption raw -o - "$root/pkg/Peppy.Info.plist" | grep -Fqx false
/usr/bin/plutil -extract LSMinimumSystemVersion raw -o - "$root/pkg/Peppy.Info.plist" | grep -Fqx 13.0
/usr/bin/plutil -extract CFBundleSupportedPlatforms.0 raw -o - "$root/pkg/Peppy.Info.plist" | grep -Fqx MacOSX
if grep -Fq 'repair|' "$log" || grep -Eq '^xcrun\|(notarytool|stapler)' "$log" || grep -Fq 'notarytool' "$log"; then
  printf 'App Store packaging must not repair DMGs or notarize artifacts\n' >&2
  exit 1
fi

if PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=app VERSION=1.2.3 GITHUB_ACTIONS=true MACOS_BUILD_NUMBER=42 \
  TRUSTED_UPDATE_BUILD=false PEPPY_MACOS_DISTRIBUTION=app-store \
  APPLE_MAS_CERTIFICATE_P12=YXBwbGljYXRpb24tY2VydGlmaWNhdGU= APPLE_MAS_CERTIFICATE_PASSWORD=password \
  APPLE_MAS_INSTALLER_CERTIFICATE=aW5zdGFsbGVyLWNlcnRpZmljYXRl APPLE_MAS_PROVISIONING_PROFILE_BASE64=cHJvZmlsZQ== \
  APPLE_MAS_SIGNING_IDENTITY='Apple Distribution: Peppy (team)' APPLE_MAS_INSTALLER_IDENTITY='3rd Party Mac Developer Installer: Peppy (team)' \
  SECURITY_PROFILE_APPLICATION_IDENTIFIER=team.org.peppy.other \
  PEPPY_BUNDLE_OUTPUT_DIR="$root/macos" PEPPY_PKG_OUTPUT_DIR="$root/pkg" \
  "$script_dir/build-desktop-bundles.sh" >"$root/app-store-profile-mismatch.log" 2>&1; then
  printf 'App Store packaging must reject a provisioning profile for another application identifier\n' >&2
  exit 1
fi
grep -Fq 'App Store provisioning profile application identifier must equal team.org.peppy.desktop' "$root/app-store-profile-mismatch.log"

if PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=app VERSION=1.2.3 GITHUB_ACTIONS=true MACOS_BUILD_NUMBER=42 \
  TRUSTED_UPDATE_BUILD=false PEPPY_MACOS_DISTRIBUTION=app-store \
  APPLE_MAS_CERTIFICATE_P12=YXBwbGljYXRpb24tY2VydGlmaWNhdGU= APPLE_MAS_CERTIFICATE_PASSWORD=password \
  APPLE_MAS_INSTALLER_CERTIFICATE=aW5zdGFsbGVyLWNlcnRpZmljYXRl APPLE_MAS_PROVISIONING_PROFILE_BASE64=cHJvZmlsZQ== \
  APPLE_MAS_SIGNING_IDENTITY='Apple Distribution: Peppy (team)' APPLE_MAS_INSTALLER_IDENTITY='3rd Party Mac Developer Installer: Peppy (team)' \
  CODESIGN_TEAM_IDENTIFIER=other-team \
  PEPPY_BUNDLE_OUTPUT_DIR="$root/macos" PEPPY_PKG_OUTPUT_DIR="$root/pkg" \
  "$script_dir/build-desktop-bundles.sh" >"$root/app-store-signed-team-mismatch.log" 2>&1; then
  printf 'App Store packaging must reject a signed bundle with another team identifier\n' >&2
  exit 1
fi
grep -Fq 'App Store bundle team identifier does not match the provisioning profile' "$root/app-store-signed-team-mismatch.log"

if PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=app VERSION=1.2.3 GITHUB_ACTIONS=true MACOS_BUILD_NUMBER=42 \
  TRUSTED_UPDATE_BUILD=false PEPPY_MACOS_DISTRIBUTION=app-store \
  APPLE_MAS_CERTIFICATE_P12=YXBwbGljYXRpb24tY2VydGlmaWNhdGU= APPLE_MAS_CERTIFICATE_PASSWORD=password \
  APPLE_MAS_INSTALLER_CERTIFICATE=aW5zdGFsbGVyLWNlcnRpZmljYXRl APPLE_MAS_PROVISIONING_PROFILE_BASE64=cHJvZmlsZQ== \
  APPLE_MAS_SIGNING_IDENTITY='Apple Distribution: Peppy (team)' APPLE_MAS_INSTALLER_IDENTITY='3rd Party Mac Developer Installer: Peppy (team)' \
  CODESIGN_APPLICATION_IDENTIFIER=team.org.peppy.other \
  PEPPY_BUNDLE_OUTPUT_DIR="$root/macos" PEPPY_PKG_OUTPUT_DIR="$root/pkg" \
  "$script_dir/build-desktop-bundles.sh" >"$root/app-store-signed-app-mismatch.log" 2>&1; then
  printf 'App Store packaging must reject a signed bundle with another application identifier\n' >&2
  exit 1
fi
grep -Fq 'App Store bundle application identifier does not match the provisioning profile' "$root/app-store-signed-app-mismatch.log"

if PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=app,dmg VERSION=1.2.3 GITHUB_ACTIONS=true MACOS_BUILD_NUMBER=42 \
  TRUSTED_UPDATE_BUILD=false PEPPY_MACOS_DISTRIBUTION=app-store "$script_dir/build-desktop-bundles.sh" >/dev/null 2>&1; then
  printf 'App Store packaging must reject DMG targets\n' >&2
  exit 1
fi

app_store_env=(
  APPLE_MAS_CERTIFICATE_P12=YXBwbGljYXRpb24tY2VydGlmaWNhdGU= APPLE_MAS_CERTIFICATE_PASSWORD=password
  APPLE_MAS_INSTALLER_CERTIFICATE=aW5zdGFsbGVyLWNlcnRpZmljYXRl APPLE_MAS_PROVISIONING_PROFILE_BASE64=cHJvZmlsZQ==
  APPLE_MAS_SIGNING_IDENTITY='Apple Distribution: Peppy (team)'
  APPLE_MAS_INSTALLER_IDENTITY='3rd Party Mac Developer Installer: Peppy (team)'
)
assert_app_store_failure() {
  local expected_diagnostic="$1"
  local version=1.2.3
  shift
  if [[ "${1:-}" == VERSION=* ]]; then
    version=${1#VERSION=}
    shift
  fi
  local output="$root/app-store-failure.log"
  : > "$log"
  if env GITHUB_ACTIONS=true MACOS_BUILD_NUMBER=42 "${app_store_env[@]}" "$@" \
    PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=app VERSION="$version" TRUSTED_UPDATE_BUILD=false \
    PEPPY_MACOS_DISTRIBUTION=app-store PEPPY_BUNDLE_OUTPUT_DIR="$root/macos" PEPPY_PKG_OUTPUT_DIR="$root/pkg" \
    "$script_dir/build-desktop-bundles.sh" >"$output" 2>&1; then
    printf 'expected App Store validation to fail: %s\n' "$expected_diagnostic" >&2
    exit 1
  fi
  grep -Fqx "$expected_diagnostic" "$output"
}

assert_app_store_failure 'app-store distribution must run in GitHub Actions' GITHUB_ACTIONS=
assert_app_store_failure 'app-store distribution must run in GitHub Actions' GITHUB_ACTIONS=false
assert_app_store_failure 'MACOS_BUILD_NUMBER is required for app-store builds' MACOS_BUILD_NUMBER=
assert_app_store_failure 'MACOS_BUILD_NUMBER must be a positive integer' MACOS_BUILD_NUMBER=0
assert_app_store_failure 'MACOS_BUILD_NUMBER must be a positive integer' MACOS_BUILD_NUMBER=1.2
assert_app_store_failure 'App Store version must match X.Y.Z' VERSION=1.2.3-staging.1
assert_app_store_failure 'App Store bundle is missing the app sandbox entitlement' CODESIGN_APPLICATION_IDENTIFIER=team.org.peppy.desktop CODESIGN_TEAM_IDENTIFIER=team CODESIGN_SANDBOX_VALUE=false
assert_app_store_failure 'App Store package contains quarantine attributes' TEST_XATTR_MODE=marker
assert_app_store_failure 'could not inspect App Store package attributes' TEST_XATTR_MODE=fail
assert_app_store_failure 'App Store executable contains updater markers' TEST_STRINGS_MODE=marker
assert_app_store_failure 'could not inspect App Store executable strings' TEST_STRINGS_MODE=fail

app_store_cleanup_dir="$root/app-store-cleanup"
password_sentinel='fixture-password-must-not-appear-in-diagnostics'
run_app_store_cleanup_case() {
  local target="$1"
  local selector="$2"
  local expected_status="$3"
  local output="$app_store_cleanup_dir/output"
  rm -rf "$app_store_cleanup_dir"
  mkdir -p "$app_store_cleanup_dir/private" "$app_store_cleanup_dir/keychains"
  if [ "$selector" = create-foreign ]; then touch "$app_store_cleanup_dir/keychains/peppy-mas-fixture-keychain.keychain-db"; fi
  : > "$app_store_cleanup_dir/private-paths"
  : > "$app_store_cleanup_dir/import-count"
  : > "$app_store_cleanup_dir/mktemp-count"
  : > "$app_store_cleanup_dir/uuidgen-count"
  : > "$app_store_cleanup_dir/search-list"
  : > "$log"
  set +e
  env GITHUB_ACTIONS=true MACOS_BUILD_NUMBER=42 "${app_store_env[@]}" \
    APPLE_MAS_CERTIFICATE_PASSWORD="$password_sentinel" PEPPY_APP_STORE_FAIL="$selector" \
    SECURITY_DELETE_EXIT="${SECURITY_DELETE_EXIT:-0}" \
    PATH="$fake_bin:$PATH" PNPM_LOG="$log" RUNNER_OS=macOS BUNDLES=app VERSION=1.2.3 TRUSTED_UPDATE_BUILD=false \
    PEPPY_MACOS_DISTRIBUTION=app-store PEPPY_BUNDLE_OUTPUT_DIR="$root/macos" PEPPY_PKG_OUTPUT_DIR="$root/pkg" \
    TMPDIR="$app_store_cleanup_dir/private" PRIVATE_PATHS="$app_store_cleanup_dir/private-paths" \
    KEYCHAIN_STATE="$app_store_cleanup_dir/keychains" SEARCH_LIST_STATE="$app_store_cleanup_dir/search-list" \
    IMPORT_COUNT="$app_store_cleanup_dir/import-count" MKTEMP_COUNT="$app_store_cleanup_dir/mktemp-count" UUIDGEN_COUNT="$app_store_cleanup_dir/uuidgen-count" \
    "$target" >"$output" 2>&1
  local status=$?
  set -e
  test "$status" = "$expected_status"
  printf '%s\n' "$status"
}

assert_app_store_cleanup() {
  local selector="$1"
  local expected_status="$2"
  test "$(run_app_store_cleanup_case "$script_dir/build-desktop-bundles.sh" "$selector" "$expected_status")" = "$expected_status"
  test -z "$(find "$app_store_cleanup_dir/private" -type f -print -quit)"
  test -z "$(find "$app_store_cleanup_dir/keychains" -type f -print -quit)"
  if [ "$selector" != allocation-2 ]; then
    test "$(tr '\n' '|' < "$app_store_cleanup_dir/search-list")" = 'list-keychains|-d|user|-s|original.keychain-db|'
  fi
  if grep -Fq "$password_sentinel" "$app_store_cleanup_dir/output"; then
    printf 'App Store failure diagnostics must not expose the certificate password\n' >&2
    exit 1
  fi
}

assert_app_store_cleanup '' 0
test "$(INITIAL_KEYCHAIN='original keychain with spaces.keychain-db' run_app_store_cleanup_case "$script_dir/build-desktop-bundles.sh" '' 0)" = 0
test "$(tr '\n' '|' < "$app_store_cleanup_dir/search-list")" = 'list-keychains|-d|user|-s|original keychain with spaces.keychain-db|'
assert_app_store_cleanup allocation-2 76
assert_app_store_cleanup import-1 73
grep -Fq 'App Store application certificate import failed' "$app_store_cleanup_dir/output"
assert_app_store_cleanup import-2 73
grep -Fq 'App Store installer certificate import failed' "$app_store_cleanup_dir/output"
assert_app_store_cleanup sign 74
assert_app_store_cleanup verify 74
assert_app_store_cleanup package 75
test "$(SECURITY_DELETE_EXIT=99 run_app_store_cleanup_case "$script_dir/build-desktop-bundles.sh" import-1 73)" = 73
grep -Fq 'App Store application certificate import failed' "$app_store_cleanup_dir/output"
test -z "$(find "$app_store_cleanup_dir/private" -type f -print -quit)"
test "$(tr '\n' '|' < "$app_store_cleanup_dir/search-list")" = 'list-keychains|-d|user|-s|original.keychain-db|'
test "$(SECURITY_DELETE_EXIT=99 run_app_store_cleanup_case "$script_dir/build-desktop-bundles.sh" import-2 73)" = 73
grep -Fq 'App Store installer certificate import failed' "$app_store_cleanup_dir/output"
test -z "$(find "$app_store_cleanup_dir/private" -type f -print -quit)"
test "$(tr '\n' '|' < "$app_store_cleanup_dir/search-list")" = 'list-keychains|-d|user|-s|original.keychain-db|'

test "$(run_app_store_cleanup_case "$script_dir/build-desktop-bundles.sh" uuid 77)" = 77
test -z "$(find "$app_store_cleanup_dir/private" -type f -print -quit)"
test -z "$(find "$app_store_cleanup_dir/keychains" -type f -print -quit)"
test ! -s "$app_store_cleanup_dir/search-list"

foreign_keychain='peppy-mas-fixture-keychain.keychain-db'
test "$(run_app_store_cleanup_case "$script_dir/build-desktop-bundles.sh" create-foreign 78)" = 78
test -f "$app_store_cleanup_dir/keychains/$foreign_keychain"
test ! -s "$app_store_cleanup_dir/search-list"
if grep -Fq "delete-keychain $app_store_cleanup_dir/private/$foreign_keychain" "$log"; then
  printf 'App Store cleanup must not delete a foreign keychain candidate\n' >&2
  exit 1
fi

test "$(run_app_store_cleanup_case "$script_dir/build-desktop-bundles.sh" search-list-capture 79)" = 79
test -z "$(find "$app_store_cleanup_dir/private" -type f -print -quit)"
test -z "$(find "$app_store_cleanup_dir/keychains" -type f -print -quit)"
test ! -s "$app_store_cleanup_dir/search-list"

test "$(run_app_store_cleanup_case "$script_dir/build-desktop-bundles.sh" search-list-update 80)" = 80
test -z "$(find "$app_store_cleanup_dir/private" -type f -print -quit)"
test -z "$(find "$app_store_cleanup_dir/keychains" -type f -print -quit)"
test ! -s "$app_store_cleanup_dir/search-list"
printf 'desktop bundle orchestration tests passed\n'
