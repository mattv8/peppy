#!/usr/bin/env bash
set -euo pipefail
set +x
umask 077

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
script="$script_dir/publish-github-release.sh"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin" "$tmp/assets"
printf 'notes\n' > "$tmp/notes"
printf 'asset\n' > "$tmp/assets/file.zip"
export PATH="$tmp/bin:$PATH" TEST_TMP="$tmp" GITHUB_REPOSITORY=example/peppy GH_TOKEN=secret-token
export GITHUB_OUTPUT="$tmp/output"

cat > "$tmp/bin/gh" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "$TEST_TMP/gh.log"
case "$*" in
  'api --method POST repos/example/peppy/releases --input -')
    cat > "$TEST_TMP/request"
    jq -n --slurpfile request "$TEST_TMP/request" --arg url "${UPLOAD_URL:-https://uploads.github.com/repos/example/peppy/releases/123/assets{?name,label}}" --arg mode "${POST_MODE:-valid}" \
      '{id:123, upload_url:$url, draft:true, tag_name:$request[0].tag_name, target_commitish:$request[0].target_commitish} |
       if $mode == "tag" then .tag_name = "wrong" elif $mode == "sha" then .target_commitish = "wrong" elif $mode == "draft" then .draft = false elif $mode == "id" then .id = "123" else . end' ;;
  'api --method PATCH repos/example/peppy/releases/123 --input -')
    cat > "$TEST_TMP/request"
    jq -n --arg tag "${RESPONSE_TAG:-v1.2.3}" --argjson prerelease "${RESPONSE_PRERELEASE:-false}" '{id:123,tag_name:$tag,draft:false,prerelease:$prerelease}' ;;
  'api repos/example/peppy/releases/123')
    case "${FETCH_MODE:-draft}" in
      missing) echo 'HTTP 404' >&2; exit 1 ;;
      error) echo 'HTTP 500' >&2; exit 1 ;;
      published) echo '{"id":123,"tag_name":"v1.2.3","draft":false}' ;;
      mismatch) echo '{"id":123,"tag_name":"v9.9.9","draft":true}' ;;
      *) jq -n --arg tag "${CURRENT_TAG:-${RESPONSE_TAG:-v1.2.3}}" --argjson draft "${CURRENT_DRAFT:-true}" --argjson pre "${CURRENT_PRERELEASE:-${RESPONSE_PRERELEASE:-false}}" '{id:123,tag_name:$tag,draft:$draft,prerelease:$pre}' ;;
    esac ;;
  'api --paginate repos/example/peppy/releases/123/assets?per_page=100')
    jq -n --arg state "${EXISTING_STATE:-starter}" '[{id:456,name:"file.zip",state:$state},{id:789,name:"other.zip",state:"uploaded"}]' ;;
  'api --method DELETE repos/example/peppy/releases/assets/456'|'api --method DELETE repos/example/peppy/releases/123') ;;
  *) echo "unexpected gh: $*" >&2; exit 1 ;;
esac
MOCK
cat > "$tmp/bin/curl" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$@" >> "$TEST_TMP/curl.log"
cat > "$TEST_TMP/curl.config"
output=
while [ "$#" -gt 0 ]; do
  if [ "$1" = --output ]; then output=$2; shift; fi
  shift
done
count=0
[ ! -f "$TEST_TMP/count" ] || count=$(cat "$TEST_TMP/count")
count=$((count + 1))
echo "$count" > "$TEST_TMP/count"
if [ "${CURL_MODE:-ok}" = fail ] || { [ "${CURL_MODE:-ok}" = retry ] && [ "$count" -eq 1 ]; }; then
  echo '{}' > "$output"; printf 500; exit 0
fi
jq -n --arg state "${ASSET_STATE:-uploaded}" --arg name "${ASSET_NAME:-file.zip}" '{state:$state,name:$name}' > "$output"
printf 201
MOCK
chmod +x "$tmp/bin/gh" "$tmp/bin/curl"
printf '#!/usr/bin/env bash\nexit 0\n' > "$tmp/bin/sleep"
chmod +x "$tmp/bin/sleep"

reset_logs() { rm -f "$tmp/gh.log" "$tmp/curl.log" "$tmp/count" "$tmp/output"; }
expect_fail() { if "$@" > "$tmp/stdout" 2> "$tmp/stderr"; then echo "unexpected success: $*" >&2; exit 1; fi; }
sha=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
for component in desktop android; do
  for channel in stable staging; do
    version=1.2.3; prerelease=false; prefix=v; title='Peppy v1.2.3'
    [ "$channel" = stable ] || { version=1.2.3-staging.1; prerelease=true; title="Peppy v$version"; }
    [ "$component" = desktop ] || { prefix=android-v; title="Peppy Android v$version"; }
    reset_logs
    bash "$script" create-draft "$component" "$channel" "$version" "$sha" "$tmp/notes" "$tmp/assets"
    jq -e --arg tag "$prefix$version" --arg title "$title" --argjson pre "$prerelease" '.tag_name == $tag and .name == $title and .body == "notes\n" and .draft == true and .prerelease == $pre and .make_latest == "false"' "$tmp/request" >/dev/null
    grep -qx 'release_id=123' "$tmp/output"
    if grep -Fq "$GH_TOKEN" "$tmp/curl.log"; then echo 'token leaked in curl arguments' >&2; exit 1; fi
    grep -qx -- '--proto' "$tmp/curl.log"
    [ "$(head -n 1 "$tmp/curl.log")" = --disable ]
    grep -qx -- '--proto-redir' "$tmp/curl.log"
    [ "$(grep -cx '=https' "$tmp/curl.log")" -eq 2 ]
    export RESPONSE_TAG="$prefix$version" RESPONSE_PRERELEASE="$prerelease"
    bash "$script" finalize "$component" "$channel" "$version" 123
    latest=false; [ "$component:$channel" != desktop:stable ] || latest=true
    jq -e --arg latest "$latest" --argjson pre "$prerelease" '.draft == false and .make_latest == $latest and .prerelease == $pre' "$tmp/request" >/dev/null
    grep -Fq 'api --method PATCH repos/example/peppy/releases/123' "$tmp/gh.log"
  done
done
unset RESPONSE_TAG RESPONSE_PRERELEASE
reset_logs
expect_fail env CURL_MODE=fail bash "$script" create-draft desktop stable 1.2.3 "$sha" "$tmp/notes" "$tmp/assets"
grep -qx 'release_id=123' "$tmp/output"
reset_logs
expect_fail env UPLOAD_URL=https://evil.example/assets bash "$script" create-draft desktop stable 1.2.3 "$sha" "$tmp/notes" "$tmp/assets"
[ ! -e "$tmp/curl.log" ]
grep -qx 'release_id=123' "$tmp/output"
for mode in tag sha draft id; do
  reset_logs
  expect_fail env POST_MODE="$mode" bash "$script" create-draft desktop stable 1.2.3 "$sha" "$tmp/notes" "$tmp/assets"
  [ ! -e "$tmp/output" ] && [ ! -e "$tmp/curl.log" ]
done
reset_logs
env CURL_MODE=retry bash "$script" create-draft desktop stable 1.2.3 "$sha" "$tmp/notes" "$tmp/assets"
grep -Fq 'DELETE repos/example/peppy/releases/assets/456' "$tmp/gh.log"
if grep -Fq 'DELETE repos/example/peppy/releases/assets/789' "$tmp/gh.log"; then exit 1; fi
reset_logs
expect_fail env CURL_MODE=retry EXISTING_STATE=uploaded bash "$script" create-draft desktop stable 1.2.3 "$sha" "$tmp/notes" "$tmp/assets"
if grep -Fq DELETE "$tmp/gh.log"; then echo 'deleted a completed asset' >&2; exit 1; fi
for bad in starter wrong; do
  reset_logs
  if [ "$bad" = starter ]; then
    expect_fail env ASSET_STATE=starter bash "$script" create-draft desktop stable 1.2.3 "$sha" "$tmp/notes" "$tmp/assets"
  else
    expect_fail env ASSET_NAME=wrong bash "$script" create-draft desktop stable 1.2.3 "$sha" "$tmp/notes" "$tmp/assets"
  fi
done
mkdir "$tmp/assets/subdir"
expect_fail bash "$script" create-draft desktop stable 1.2.3 "$sha" "$tmp/notes" "$tmp/assets"
rmdir "$tmp/assets/subdir"
ln -s file.zip "$tmp/assets/link"
expect_fail bash "$script" create-draft desktop stable 1.2.3 "$sha" "$tmp/notes" "$tmp/assets"
rm "$tmp/assets/link"
ln -s "$tmp/notes" "$tmp/notes-link"
expect_fail bash "$script" create-draft desktop stable 1.2.3 "$sha" "$tmp/notes-link" "$tmp/assets"
ln -s "$tmp/assets" "$tmp/assets-link"
for path in "$tmp/assets-link" "$tmp/assets-link/" "$tmp/assets-link/." "$tmp/assets-link/./"; do
  expect_fail bash "$script" create-draft desktop stable 1.2.3 "$sha" "$tmp/notes" "$path"
done
touch "$tmp/assets/bad name"
expect_fail bash "$script" create-draft desktop stable 1.2.3 "$sha" "$tmp/notes" "$tmp/assets"
rm "$tmp/assets/bad name"
for token in $'bad\nvalue' 'bad"value' 'bad\value'; do
  expect_fail env GH_TOKEN="$token" bash "$script" finalize desktop stable 1.2.3 123
done
expect_fail bash "$script" finalize desktop stable 1.2.3 abc
for mismatch in tag draft prerelease; do
  reset_logs
  case "$mismatch" in
    tag) expect_fail env CURRENT_TAG=v9.9.9 bash "$script" finalize desktop stable 1.2.3 123 ;;
    draft) expect_fail env CURRENT_DRAFT=false bash "$script" finalize desktop stable 1.2.3 123 ;;
    prerelease) expect_fail env CURRENT_PRERELEASE=true bash "$script" finalize desktop stable 1.2.3 123 ;;
  esac
  if grep -Fq PATCH "$tmp/gh.log"; then echo "PATCH on $mismatch mismatch" >&2; exit 1; fi
done
reset_logs
expect_fail env RESPONSE_TAG=v9.9.9 CURRENT_TAG=v1.2.3 bash "$script" finalize desktop stable 1.2.3 123
reset_logs
bash "$script" cleanup-draft desktop 1.2.3 123
grep -Fq 'DELETE repos/example/peppy/releases/123' "$tmp/gh.log"
for mode in published missing; do
  reset_logs
  env FETCH_MODE="$mode" bash "$script" cleanup-draft desktop 1.2.3 123
  if grep -Fq DELETE "$tmp/gh.log"; then echo 'unexpected deletion' >&2; exit 1; fi
done
for mode in mismatch error; do
  reset_logs
  expect_fail env FETCH_MODE="$mode" bash "$script" cleanup-draft desktop 1.2.3 123
  if grep -Fq DELETE "$tmp/gh.log"; then echo 'unexpected deletion' >&2; exit 1; fi
done
echo 'GitHub release publishing tests passed'
