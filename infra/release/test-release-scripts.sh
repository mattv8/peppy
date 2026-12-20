#!/usr/bin/env bash
set -euo pipefail
script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
# shellcheck source=infra/release/lib.sh
# shellcheck disable=SC1091
source "${PEPPY_RELEASE_LIB:-$script_dir/lib.sh}"
test "$(release_linux_package_version 0.2.0)" = 0.2.0
test "$(release_linux_package_version 0.2.0-staging.5)" = 0.2.0~staging.5
test "$(release_linux_rpm_release 0.2.0-staging.5)" = 1
if release_linux_package_version 0.2.0-dev.1 >/dev/null 2>&1; then printf 'expected invalid Linux package version failure\n' >&2; exit 1; fi
root=$(mktemp -d); trap 'rm -rf "$root"' EXIT
fixture="$root/download"
mkdir -p "$fixture/android-release-artifacts" "$fixture/desktop-linux-release-artifacts" "$fixture/desktop-macos-arm64-release-artifacts/apps/desktop/src-tauri/target/aarch64-apple-darwin/release/bundle/dmg" "$fixture/desktop-macos-x64-release-artifacts/apps/desktop/src-tauri/target/x86_64-apple-darwin/release/bundle/dmg" "$fixture/desktop-windows-release-artifacts/nsis" "$fixture/desktop-windows-release-artifacts/msi"
printf release > "$fixture/android-release-artifacts/peppy-android.apk"
printf bundle > "$fixture/android-release-artifacts/peppy-android.aab"
printf release > "$fixture/android-release-artifacts/peppy-android-arm64-v8a.apk"
printf release > "$fixture/android-release-artifacts/peppy-android-x86_64.apk"
mkdir -p "$root/linux/appimage/tools" "$root/linux/deb" "$root/linux/rpm"
printf appimage > "$root/linux/appimage/Peppy_0.2.0-staging.5_amd64.AppImage"; printf deb > "$root/linux/deb/peppy.deb"; printf rpm > "$root/linux/rpm/peppy.rpm"
printf linuxdeploy > "$root/linux/appimage/tools/linuxdeploy-07333c6-x86_64.AppImage"
printf plugin > "$root/linux/appimage/tools/linuxdeploy-plugin-appimage.AppImage"
tar -C "$root/linux" -czf "$fixture/desktop-linux-release-artifacts/desktop-linux-bundles.tar.gz" appimage deb rpm
printf arm64 > "$fixture/desktop-macos-arm64-release-artifacts/apps/desktop/src-tauri/target/aarch64-apple-darwin/release/bundle/dmg/Peppy_X_aarch64.dmg"
printf x64 > "$fixture/desktop-macos-x64-release-artifacts/apps/desktop/src-tauri/target/x86_64-apple-darwin/release/bundle/dmg/Peppy_X_x64.dmg"
printf arm64-archive > "$fixture/desktop-macos-arm64-release-artifacts/desktop-macos-arm64.app.tar.gz"
printf x64-archive > "$fixture/desktop-macos-x64-release-artifacts/desktop-macos-x64.app.tar.gz"
printf exe > "$fixture/desktop-windows-release-artifacts/nsis/Peppy_X_x64-setup.exe"; printf msi > "$fixture/desktop-windows-release-artifacts/msi/Peppy_X_x64_en-US.msi"
"$script_dir/stage-assets.sh" 0.2.0-staging.5 staging "$fixture" "$root/prerelease"
test "$(cat "$root/prerelease/peppy-0.2.0-staging.5-linux-x86_64.AppImage")" = appimage
test -f "$root/prerelease/peppy-0.2.0-staging.5-linux-x86_64.deb"; test -f "$root/prerelease/peppy-0.2.0-staging.5-linux-x86_64.rpm"; test -s "$root/prerelease/SHA256SUMS"
test -f "$root/prerelease/peppy-0.2.0-staging.5-android.apk"; test -f "$root/prerelease/peppy-0.2.0-staging.5-android.aab"
test -f "$root/prerelease/peppy-0.2.0-staging.5-android-arm64-v8a.apk"; test -f "$root/prerelease/peppy-0.2.0-staging.5-android-x86_64.apk"
test ! -e "$root/prerelease/peppy-0.2.0-staging.5-android-debug.apk"
test "$(find "$root/prerelease" -type f | wc -l | tr -d ' ')" = 14; test "$(grep -c . "$root/prerelease/SHA256SUMS")" = 13
grep -Fq 'peppy-0.2.0-staging.5-android.apk' "$root/prerelease/SHA256SUMS"; grep -Fq 'peppy-0.2.0-staging.5-android.aab' "$root/prerelease/SHA256SUMS"
grep -Fq 'peppy-0.2.0-staging.5-android-arm64-v8a.apk' "$root/prerelease/SHA256SUMS"; grep -Fq 'peppy-0.2.0-staging.5-android-x86_64.apk' "$root/prerelease/SHA256SUMS"
test -f "$root/prerelease/peppy-0.2.0-staging.5-macos-arm64.dmg"
test -f "$root/prerelease/peppy-0.2.0-staging.5-macos-x64.dmg"
mv "$root/linux/appimage/Peppy_0.2.0-staging.5_amd64.AppImage" "$root/linux/appimage/Peppy_0.2.0_amd64.AppImage"
tar -C "$root/linux" -czf "$fixture/desktop-linux-release-artifacts/desktop-linux-bundles.tar.gz" appimage deb rpm
"$script_dir/stage-assets.sh" 0.2.0 stable "$fixture" "$root/stable"; test -f "$root/stable/peppy-0.2.0-linux-x86_64.rpm"
test "$(cat "$root/stable/peppy-0.2.0-linux-x86_64.AppImage")" = appimage
if "$script_dir/sign-update-assets.sh" 0.2.0 stable "$root/stable" >/dev/null 2>&1; then printf 'expected unsigned signing failure\n' >&2; exit 1; fi
key="$root/test-updater.key"; alternate_key="$root/alternate-updater.key"
CI=true pnpm --dir apps/desktop exec tauri signer generate --ci --write-keys "$key"
CI=true pnpm --dir apps/desktop exec tauri signer generate --ci --write-keys "$alternate_key"
export TAURI_SIGNING_PRIVATE_KEY
TAURI_SIGNING_PRIVATE_KEY=$(<"$key")
export PEPPY_UPDATE_PUBLIC_KEY
PEPPY_UPDATE_PUBLIC_KEY=$(<"$key.pub")
"$script_dir/sign-update-assets.sh" 0.2.0 stable "$root/stable"
"$script_dir/generate-update-manifest.sh" 0.2.0 stable "$root/stable"
"$script_dir/verify-update-assets.sh" 0.2.0 stable "$root/stable"
grep -Fq 'darwin-aarch64-app' "$root/stable/latest.json"
grep -Fq 'darwin-x86_64-app' "$root/stable/latest.json"
relative_stable="$root/relative assets/stable"
mkdir -p "$relative_stable"
while IFS='|' read -r _ asset; do cp "$root/stable/$asset" "$relative_stable/$asset"; done < <(release_update_targets 0.2.0)
relative_stable_from_caller=$(python3 - "$relative_stable" "$PWD" <<'PY'
import os
import sys

print(os.path.relpath(sys.argv[1], sys.argv[2]))
PY
)
mutated_signer="$root/sign-update-assets-without-path-normalization.sh"
# shellcheck disable=SC2016
sed '/^asset_dir=$(CDPATH=.*pwd -P)$/d' "$script_dir/sign-update-assets.sh" > "$mutated_signer"
chmod +x "$mutated_signer"
if PEPPY_RELEASE_LIB="$script_dir/lib.sh" "$mutated_signer" 0.2.0 stable "$relative_stable_from_caller" >/dev/null 2>&1; then printf 'expected relative signing failure without asset path normalization\n' >&2; exit 1; fi
"$script_dir/sign-update-assets.sh" 0.2.0 stable "$relative_stable_from_caller"
test "$(find "$relative_stable" -maxdepth 1 -type f -name '*.sig' | wc -l | tr -d ' ')" = 7
"$script_dir/generate-update-manifest.sh" 0.2.0 stable "$relative_stable_from_caller"
"$script_dir/verify-update-assets.sh" 0.2.0 stable "$relative_stable_from_caller"
grep -Fq 'linux-x86_64-appimage' "$root/stable/latest.json"
grep -Fq '"signature"' "$root/stable/latest.json"
cp "$root/stable/latest.json" "$root/latest.json"
# The publisher's seven targets must all be independently required by the
# signature verifier, and the manifest verifier must enforce their exact keys.
test "$(release_update_targets 0.2.0 | wc -l | tr -d ' ')" = 7
while IFS='|' read -r target asset; do
  cp "$root/latest.json" "$root/stable/latest.json"
  mv "$root/stable/$asset" "$root/missing-target-asset"
  if err=$(cargo run --quiet --locked --manifest-path "$script_dir/manifest-verifier/Cargo.toml" -- 0.2.0 "$root/stable" 2>&1); then printf 'expected missing signed asset failure: %s\n' "$target" >&2; exit 1; fi
  grep -Fq "cannot read $root/stable/$asset:" <<<"$err"
  mv "$root/missing-target-asset" "$root/stable/$asset"
  jq --arg key "$target" 'del(.platforms[$key])' "$root/latest.json" > "$root/stable/latest.json"
  if "$script_dir/verify-update-assets.sh" 0.2.0 stable "$root/stable" >/dev/null 2>&1; then printf 'expected missing manifest target failure: %s\n' "$target" >&2; exit 1; fi
  jq --arg key "$target" '.platforms[$key + "-renamed"] = .platforms[$key] | del(.platforms[$key])' "$root/latest.json" > "$root/stable/latest.json"
  if "$script_dir/verify-update-assets.sh" 0.2.0 stable "$root/stable" >/dev/null 2>&1; then printf 'expected renamed manifest target failure: %s\n' "$target" >&2; exit 1; fi
done < <(release_update_targets 0.2.0)
jq '.platforms["extra-target"] = .platforms["linux-x86_64-appimage"]' "$root/latest.json" > "$root/stable/latest.json"
if "$script_dir/verify-update-assets.sh" 0.2.0 stable "$root/stable" >/dev/null 2>&1; then printf 'expected extra manifest target failure\n' >&2; exit 1; fi
jq '.platforms["linux-x86_64-appimage"].url = "https://invalid.example/payload"' "$root/latest.json" > "$root/stable/latest.json"
if "$script_dir/verify-update-assets.sh" 0.2.0 stable "$root/stable" >/dev/null 2>&1; then printf 'expected invalid manifest URL failure\n' >&2; exit 1; fi
jq '.version = "0.2.1"' "$root/latest.json" > "$root/stable/latest.json"
if "$script_dir/verify-update-assets.sh" 0.2.0 stable "$root/stable" >/dev/null 2>&1; then printf 'expected invalid manifest version failure\n' >&2; exit 1; fi
jq '.platforms["linux-x86_64-appimage"].signature = "invalid"' "$root/latest.json" > "$root/stable/latest.json"
if "$script_dir/verify-update-assets.sh" 0.2.0 stable "$root/stable" >/dev/null 2>&1; then printf 'expected invalid embedded signature failure\n' >&2; exit 1; fi
cp "$root/latest.json" "$root/stable/latest.json"
PEPPY_UPDATE_PUBLIC_KEY=$(<"$alternate_key.pub")
if "$script_dir/verify-update-assets.sh" 0.2.0 stable "$relative_stable_from_caller" >/dev/null 2>&1; then printf 'expected wrong-key verification failure\n' >&2; exit 1; fi
PEPPY_UPDATE_PUBLIC_KEY=$(<"$key.pub")
cp "$relative_stable/peppy-0.2.0-darwin-x86_64.app.tar.gz" "$root/original-macos-archive"
printf tampered >> "$relative_stable/peppy-0.2.0-darwin-x86_64.app.tar.gz"
if "$script_dir/verify-update-assets.sh" 0.2.0 stable "$relative_stable_from_caller" >/dev/null 2>&1; then printf 'expected tampered-asset verification failure\n' >&2; exit 1; fi
cp "$root/original-macos-archive" "$relative_stable/peppy-0.2.0-darwin-x86_64.app.tar.gz"
"$script_dir/verify-update-assets.sh" 0.2.0 stable "$relative_stable_from_caller"
if err=$(cargo run --quiet --locked --manifest-path "$script_dir/manifest-verifier/Cargo.toml" -- 0.2.0 "$relative_stable_from_caller" 0.2.1 2>&1); then printf 'expected version-binding verification failure\n' >&2; exit 1; fi
grep -Fq 'is not signed for version 0.2.1' <<<"$err"
floor_repo="$root/prerelease-floor"
git init -q "$floor_repo"
git -C "$floor_repo" config user.name release-test
git -C "$floor_repo" config user.email release-test@example.com
git -C "$floor_repo" commit --allow-empty -qm init
git -C "$floor_repo" tag v0.1.0
branch=$(git -C "$floor_repo" branch --show-current)
git -C "$floor_repo" checkout -q --orphan staging-only
git -C "$floor_repo" commit --allow-empty -qm 'feat: staging only'
git -C "$floor_repo" tag v0.3.0-staging.1
git -C "$floor_repo" checkout -q "$branch"
(cd "$floor_repo" && VERSION=0.2.0 bash "$script_dir/check-stable-prerelease-floor.sh")
git -C "$floor_repo" tag v0.3.0-staging.2
if (cd "$floor_repo" && VERSION=0.2.0 bash "$script_dir/check-stable-prerelease-floor.sh") >/dev/null 2>&1; then printf 'expected reachable prerelease floor failure\n' >&2; exit 1; fi
rm "$root/stable/peppy-0.2.0-linux-x86_64.rpm.sig"
if "$script_dir/generate-update-manifest.sh" 0.2.0 stable "$root/stable" >/dev/null 2>&1; then printf 'expected missing signature failure\n' >&2; exit 1; fi
rm "$fixture/android-release-artifacts/peppy-android.apk"
if "$script_dir/stage-assets.sh" 0.2.0 stable "$fixture" "$root/missing" >/dev/null 2>&1; then printf 'expected missing asset failure\n' >&2; exit 1; fi
printf release > "$fixture/android-release-artifacts/peppy-android.apk"; mkdir "$fixture/android-release-artifacts/duplicate"; cp "$fixture/android-release-artifacts/peppy-android.apk" "$fixture/android-release-artifacts/duplicate/peppy-android.apk"
if "$script_dir/stage-assets.sh" 0.2.0 stable "$fixture" "$root/duplicate" >/dev/null 2>&1; then printf 'expected duplicate asset failure\n' >&2; exit 1; fi
rm -rf "$fixture/android-release-artifacts/duplicate"
for abi in arm64-v8a x86_64; do
  rm "$fixture/android-release-artifacts/peppy-android-$abi.apk"
  if "$script_dir/stage-assets.sh" 0.2.0 stable "$fixture" "$root/missing-abi" >/dev/null 2>&1; then printf 'expected missing ABI asset failure\n' >&2; exit 1; fi
  printf release > "$fixture/android-release-artifacts/peppy-android-$abi.apk"
  mkdir "$fixture/android-release-artifacts/duplicate"
  cp "$fixture/android-release-artifacts/peppy-android-$abi.apk" "$fixture/android-release-artifacts/duplicate/peppy-android-$abi.apk"
  if "$script_dir/stage-assets.sh" 0.2.0 stable "$fixture" "$root/duplicate-abi" >/dev/null 2>&1; then printf 'expected duplicate ABI asset failure\n' >&2; exit 1; fi
  rm -rf "$fixture/android-release-artifacts/duplicate"
done
grep -Fq 'shell: bash' "$script_dir/../../.github/workflows/build-artifacts.yml"
grep -Fq 'refs/heads/production:stable|push:refs/heads/staging:staging' "$script_dir/../../.github/workflows/build-artifacts.yml"
grep -Fq "[ \"\$REQUESTED_REF\" = \"\$GITHUB_SHA\" ]" "$script_dir/../../.github/workflows/build-artifacts.yml"
grep -Fq 'Windows Kits\10\bin' "$script_dir/sign-windows-artifact.ps1"
grep -Fq -- '--passphrase-fd 3' "$script_dir/sign-checksums.sh"
selected=$(printf '%s\n' '' v0.2.0-staging.9 v0.2.0-staging.10 v0.1.0-staging.99 v0.2.0 other | "$script_dir/prune-prereleases.sh" --keep 2 --select)
test "$selected" = v0.1.0-staging.99
test "$(printf '%s\n' 'v0.2.0-staging.6' | "$script_dir/prune-prereleases.sh" --keep 10 --select)" = ''
check_guard() { expected=$1; tags=$2; actual=$(printf '%s\n' "$tags" | "$script_dir/prerelease-guard.sh" --tags-from-stdin 0.2.0-staging.5); test "$actual" = "skip=$expected"; }
check_guard true v0.2.0-staging.6; check_guard true v0.2.0-staging.5; check_guard true v0.2.0; check_guard false v0.1.9-staging.99; check_guard false ''
checksum_root="$root/checksum"
checksum_dir="$checksum_root/checksum assets"
checksum_names=(peppy-0.2.0-linux-x86_64.AppImage peppy-0.2.0-linux-x86_64.AppImage.sig peppy-0.2.0-linux-x86_64.rpm)
verify_checksum_hashes() {
  (cd "$1" && if command -v sha256sum >/dev/null 2>&1; then sha256sum -c SHA256SUMS; else shasum -a 256 -c SHA256SUMS; fi) >/dev/null
}
assert_checksum_manifest() {
  local dir=$1
  test "$(grep -c . "$dir/SHA256SUMS")" = 3
  diff <(sed -E 's/^[0-9a-f]{64}  //' "$dir/SHA256SUMS" | LC_ALL=C sort) <(printf '%s\n' "${checksum_names[@]}" | LC_ALL=C sort)
  test ! -e "$dir/SHA256SUMS.tmp"
  verify_checksum_hashes "$dir"
}
mkdir -p "$checksum_dir"
echo appimage > "$checksum_dir/${checksum_names[0]}"
echo minisig > "$checksum_dir/${checksum_names[1]}"
echo rpm > "$checksum_dir/${checksum_names[2]}"
echo stale > "$checksum_dir/SHA256SUMS"
echo stale > "$checksum_dir/SHA256SUMS.sig"
echo stale > "$checksum_dir/SHA256SUMS.tmp"
"$script_dir/write-checksums.sh" "$checksum_dir"
assert_checksum_manifest "$checksum_dir"
cp "$checksum_dir/SHA256SUMS" "$checksum_root/first-SHA256SUMS"
echo stale > "$checksum_dir/SHA256SUMS.tmp"
echo stale > "$checksum_dir/SHA256SUMS.sig"
"$script_dir/write-checksums.sh" "$checksum_dir"
assert_checksum_manifest "$checksum_dir"
cmp "$checksum_dir/SHA256SUMS" "$checksum_root/first-SHA256SUMS"
echo stale > "$checksum_dir/SHA256SUMS.tmp"
(cd "$checksum_root" && "$script_dir/write-checksums.sh" "checksum assets")
assert_checksum_manifest "$checksum_dir"
echo stale > "$checksum_dir/SHA256SUMS.tmp"
(cd "$checksum_dir" && "$script_dir/write-checksums.sh" .)
assert_checksum_manifest "$checksum_dir"
cmp "$checksum_dir/SHA256SUMS" "$checksum_root/first-SHA256SUMS"
decoy_root="$checksum_root/cdpath-decoy"
mkdir -p "$decoy_root/checksum assets"
echo decoy > "$decoy_root/checksum assets/decoy.bin"
rm -f "$checksum_dir/SHA256SUMS"
(cd "$checksum_root" && CDPATH="$decoy_root" "$script_dir/write-checksums.sh" "checksum assets")
assert_checksum_manifest "$checksum_dir"
cmp "$checksum_dir/SHA256SUMS" "$checksum_root/first-SHA256SUMS"
test ! -e "$decoy_root/checksum assets/SHA256SUMS"
test ! -e "$decoy_root/checksum assets/SHA256SUMS.tmp"
dash_dir="$checksum_root/-dash-assets"
mkdir -p "$dash_dir"
echo dashed > "$dash_dir/only.bin"
(cd "$checksum_root" && "$script_dir/write-checksums.sh" "-dash-assets")
test "$(grep -c . "$dash_dir/SHA256SUMS")" = 1
verify_checksum_hashes "$dash_dir"
bash_bin=$(command -v bash)
fallback_bin="$checksum_root/shasum-only-bin"
mkdir -p "$fallback_bin"
for tool in find sed sort mv shasum; do ln -s "$(command -v "$tool")" "$fallback_bin/$tool"; done
test -z "$(PATH="$fallback_bin" "$bash_bin" -c 'command -v sha256sum || true')"
echo stale > "$checksum_dir/SHA256SUMS.tmp"
PATH="$fallback_bin" "$bash_bin" "$script_dir/write-checksums.sh" "$checksum_dir"
assert_checksum_manifest "$checksum_dir"
cmp "$checksum_dir/SHA256SUMS" "$checksum_root/first-SHA256SUMS"
real_shasum=$(command -v shasum)
mismatch_bin="$checksum_root/shasum-mismatch-bin"
mkdir -p "$mismatch_bin"
for tool in find sed sort mv; do ln -s "$(command -v "$tool")" "$mismatch_bin/$tool"; done
cat > "$mismatch_bin/shasum" <<SH
#!/bin/sh
for arg in "\$@"; do if [ "\$arg" = -c ]; then echo 'simulated checksum mismatch' >&2; exit 1; fi; done
exec "$real_shasum" "\$@"
SH
chmod +x "$mismatch_bin/shasum"
test -z "$(PATH="$mismatch_bin" "$bash_bin" -c 'command -v sha256sum || true')"
if err=$(PATH="$mismatch_bin" "$bash_bin" "$script_dir/write-checksums.sh" "$checksum_dir" 2>&1 >/dev/null); then printf 'expected checksum self-validation failure\n' >&2; exit 1; fi
grep -Fq 'simulated checksum mismatch' <<<"$err"
parity_dir="$checksum_root/parity assets"
mkdir -p "$parity_dir"
printf a > "$parity_dir/-dash file"
printf b > "$parity_dir/space name"
cat > "$checksum_root/expected-parity" <<'EOF'
3e23e8160039594a33894f6564e1b1348bbd7a0088d42c4acb73eeaed59c009d  space name
ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb  -dash file
EOF
for checksum_path in "$PATH" "$fallback_bin"; do
  for output in SHA256SUMS SHA256SUMS.tmp SHA256SUMS.sig; do printf stale > "$parity_dir/$output"; done
  (cd "$checksum_root" && PATH="$checksum_path" CDPATH="$decoy_root" "$bash_bin" "$script_dir/write-checksums.sh" 'parity assets')
  cmp "$checksum_root/expected-parity" "$parity_dir/SHA256SUMS"
  test ! -e "$parity_dir/SHA256SUMS.tmp"
done
for tool in bash dirname mkdir rm cp wc tr; do ln -s "$(command -v "$tool")" "$fallback_bin/$tool"; done
stage_parity="$checksum_root/stage parity"
mkdir -p "$stage_parity"
stage_bin="$checksum_root/stage-bin"
mkdir -p "$stage_bin"
real_cp=$(command -v cp)
cat > "$stage_bin/cp" <<SH
#!/bin/sh
"$real_cp" "\$@" || exit
printf signature > "\${2%/*}/SHA256SUMS.sig"
SH
chmod +x "$stage_bin/cp"
cat > "$checksum_root/stage-parity-expected" <<'EOF'
1a2fc26dc7ea5a2a4748b7cb2b1ef193d96ab2c99f93092f69e63075b28d1278  SHA256SUMS.sig
1e6ed65d77d6364eeaed5a745ba5c4985ae2b700dd85d7cf7f027bdf294a33fc  peppy-v 1-dash-android.aab
a4d451ec23463726f72c43d64c710968f6b602cd653b4de8adee1b556240a829  peppy-v 1-dash-android-arm64-v8a.apk
a4d451ec23463726f72c43d64c710968f6b602cd653b4de8adee1b556240a829  peppy-v 1-dash-android-x86_64.apk
a4d451ec23463726f72c43d64c710968f6b602cd653b4de8adee1b556240a829  peppy-v 1-dash-android.apk
EOF
for checksum_path in "$PATH" "$fallback_bin"; do
  for output in SHA256SUMS SHA256SUMS.tmp SHA256SUMS.sig; do printf stale > "$stage_parity/$output"; done
  (cd "$checksum_root" && PATH="$stage_bin:$checksum_path" CDPATH="$decoy_root" "$bash_bin" "$script_dir/stage-assets.sh" --group android 'v 1-dash' stable "$fixture" './stage parity')
  cmp "$checksum_root/stage-parity-expected" "$stage_parity/SHA256SUMS"
  verify_checksum_hashes "$stage_parity"
  if grep -Fq './' "$stage_parity/SHA256SUMS"; then printf 'unexpected checksum path prefix\n' >&2; exit 1; fi
  test ! -e "$stage_parity/SHA256SUMS.tmp"
done
printf 'release script tests passed\n'
