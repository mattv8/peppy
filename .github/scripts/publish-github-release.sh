#!/usr/bin/env bash
set -euo pipefail
set +x
umask 077

script_dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
repo_root=$(git -C "$script_dir/../.." rev-parse --show-toplevel)
# shellcheck source=infra/release/lib.sh
# shellcheck disable=SC1091
source "$repo_root/infra/release/lib.sh"

fail() { printf '%s\n' "$1" >&2; exit 1; }
reject_symlink_target() {
  local trimmed=$1 label=$2
  while [ "$trimmed" != "/" ]; do
    if [ "${trimmed%/}" != "$trimmed" ]; then
      trimmed=${trimmed%/}
      continue
    fi
    if [ "${trimmed%/.}" != "$trimmed" ]; then
      trimmed=${trimmed%/.}
      continue
    fi
    break
  done
  [ -n "$trimmed" ] || trimmed='/'
  [ ! -L "$trimmed" ] || fail "$label must not be a symlink" 2
}
tmp_dir=$(mktemp -d)
# shellcheck disable=SC2317,SC2329 # Invoked by the EXIT trap; diagnostic differs between ShellCheck 0.9 and 0.11.
cleanup() { rm -rf "$tmp_dir"; }
trap cleanup EXIT

[[ "${GITHUB_REPOSITORY:-}" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || fail 'invalid repository'
token=${GH_TOKEN:-}
case "$token" in
  ''|*$'\r'*|*$'\n'*|*\"*|*\\*) fail 'invalid token' ;;
esac

command=${1:-}
shift || fail 'missing command'
case "$command" in
  create-draft) [ "$#" -eq 6 ] || fail 'invalid arguments'; component=$1; channel=$2; version=$3; sha=$4; notes_file=$5; assets_dir=$6 ;;
  finalize) [ "$#" -eq 4 ] || fail 'invalid arguments'; component=$1; channel=$2; version=$3; release_id=$4 ;;
  cleanup-draft) [ "$#" -eq 3 ] || fail 'invalid arguments'; component=$1; version=$2; release_id=$3 ;;
  *) fail 'invalid command' ;;
esac
case "$component" in desktop|android) ;; *) fail 'invalid component' ;; esac
if [ "$command" = cleanup-draft ]; then
  regex='^[0-9]+\.[0-9]+\.[0-9]+(-staging\.[0-9]+)?$'
else
  case "$channel" in
    stable) regex='^[0-9]+\.[0-9]+\.[0-9]+$'; prerelease=false ;;
    staging) regex='^[0-9]+\.[0-9]+\.[0-9]+-staging\.[0-9]+$'; prerelease=true ;;
    *) fail 'invalid channel' ;;
  esac
fi
[[ "$version" =~ $regex ]] || fail 'invalid version'
prefix=$(peppy_tag_prefix "$component")
tag="${prefix}${version}"

case "$command" in
  create-draft)
    [[ "$sha" =~ ^[0-9a-f]{40}$ ]] || fail 'invalid sha'
    reject_symlink_target "$notes_file" 'notes file'
    reject_symlink_target "$assets_dir" 'assets directory'
    if [ ! -f "$notes_file" ] || [ ! -r "$notes_file" ]; then fail 'invalid notes file'; fi
    [ -d "$assets_dir" ] || fail 'invalid assets directory'
    export LC_ALL=C
    shopt -s nullglob dotglob
    assets=("$assets_dir"/*)
    [ "${#assets[@]}" -gt 0 ] || fail 'empty assets directory'
    for asset in "${assets[@]}"; do
      if [ ! -f "$asset" ] || [ -L "$asset" ]; then fail 'invalid asset'; fi
      base=${asset##*/}
      [[ "$base" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]*$ ]] || fail 'invalid asset name'
    done
    title="Peppy v$version"
    [ "$component" = desktop ] || title="Peppy Android v$version"
    jq -n --arg tag "$tag" --arg target "$sha" --arg name "$title" --rawfile body "$notes_file" --argjson prerelease "$prerelease" \
      '{tag_name: $tag, target_commitish: $target, name: $name, body: $body, draft: true, prerelease: $prerelease, make_latest: "false"}' \
      | gh api --method POST "repos/$GITHUB_REPOSITORY/releases" --input - > "$tmp_dir/release"
    jq -e --arg tag "$tag" --arg sha "$sha" '(.id | type == "number") and .draft == true and .tag_name == $tag and .target_commitish == $sha' "$tmp_dir/release" >/dev/null || fail 'invalid draft response'
    release_id=$(jq -r '.id' "$tmp_dir/release")
    [[ "$release_id" =~ ^[0-9]+$ ]] || fail 'invalid release ID'
    [ -z "${GITHUB_OUTPUT:-}" ] || printf 'release_id=%s\n' "$release_id" >> "$GITHUB_OUTPUT"
    printf 'release_id=%s\n' "$release_id"
    upload_url=$(jq -r '.upload_url | sub("\\{[^}]*\\}$"; "")' "$tmp_dir/release")
    [ "$upload_url" = "https://uploads.github.com/repos/${GITHUB_REPOSITORY}/releases/${release_id}/assets" ] || fail 'invalid upload URL'
    for asset in "${assets[@]}"; do
      base=${asset##*/}
      encoded_name=$(jq -rn --arg name "$base" '$name | @uri')
      uploaded=false
      for attempt in 1 2 3; do
        if [ "$attempt" -gt 1 ]; then
          sleep 2
          existing_assets=$(gh api --paginate "repos/$GITHUB_REPOSITORY/releases/$release_id/assets?per_page=100")
          printf '%s\n' "$existing_assets" | jq -e -s 'length > 0 and all(.[]; type == "array")' >/dev/null || fail 'invalid asset list'
          if printf '%s\n' "$existing_assets" | jq -e -s --arg name "$base" 'any(.[][]; .name == $name and .state != "starter")' >/dev/null; then
            fail "refusing to delete non-starter asset: $base"
          fi
          printf '%s\n' "$existing_assets" | jq -r --arg name "$base" '.[] | select(.name == $name and .state == "starter") | .id' > "$tmp_dir/ids"
          while IFS= read -r asset_id; do
            [[ "$asset_id" =~ ^[0-9]+$ ]] || fail 'invalid asset ID'
            gh api --method DELETE "repos/$GITHUB_REPOSITORY/releases/assets/$asset_id"
          done < "$tmp_dir/ids"
        fi
        status=$(printf 'header = "Authorization: Bearer %s"\nheader = "Accept: application/vnd.github+json"\nheader = "X-GitHub-Api-Version: 2022-11-28"\nheader = "Content-Type: application/octet-stream"\nheader = "Expect:"\n' "$token" |
          curl --disable --config - --proto '=https' --proto-redir '=https' --silent --show-error --connect-timeout 30 --max-time 600 --request POST --upload-file "$asset" --output "$tmp_dir/response" --write-out '%{http_code}' "${upload_url}?name=${encoded_name}") || status=
        if [ "$status" = 201 ] && jq -e --arg name "$base" '.state == "uploaded" and .name == $name' "$tmp_dir/response" >/dev/null; then
          uploaded=true
          break
        fi
      done
      [ "$uploaded" = true ] || fail "failed to upload asset: $base"
    done ;;
  finalize)
    [[ "$release_id" =~ ^[0-9]+$ ]] || fail 'invalid release ID'
    current_json=$(gh api "repos/$GITHUB_REPOSITORY/releases/$release_id")
    printf '%s\n' "$current_json" | jq -e --argjson id "$release_id" --arg tag "$tag" --argjson prerelease "$prerelease" '.id == $id and .draft == true and .tag_name == $tag and .prerelease == $prerelease' >/dev/null || fail 'draft identity mismatch'
    make_latest=false
    [ "$component:$channel" != desktop:stable ] || make_latest=true
    jq -n --argjson prerelease "$prerelease" --arg make_latest "$make_latest" '{draft: false, prerelease: $prerelease, make_latest: $make_latest}' |
      gh api --method PATCH "repos/$GITHUB_REPOSITORY/releases/$release_id" --input - |
      jq -e --argjson id "$release_id" --arg tag "$tag" --argjson prerelease "$prerelease" '.id == $id and .draft == false and .tag_name == $tag and .prerelease == $prerelease' >/dev/null ;;
  cleanup-draft)
    [[ "$release_id" =~ ^[0-9]+$ ]] || fail 'invalid release ID'
    if ! gh api "repos/$GITHUB_REPOSITORY/releases/$release_id" > "$tmp_dir/release" 2> "$tmp_dir/error"; then
      if grep -Eq 'HTTP 404|"status"[[:space:]]*:[[:space:]]*"?404"?' "$tmp_dir/error"; then exit 0; fi
      cat "$tmp_dir/error" >&2
      exit 1
    fi
    jq -e --arg id "$release_id" --arg tag "$tag" '.id == ($id | tonumber) and .tag_name == $tag' "$tmp_dir/release" >/dev/null || fail 'release ID or tag mismatch'
    if ! jq -e '.draft == true' "$tmp_dir/release" >/dev/null; then
      echo 'release is not a draft; refusing deletion' >&2
      exit 0
    fi
    gh api --method DELETE "repos/$GITHUB_REPOSITORY/releases/$release_id" ;;
esac
