#!/usr/bin/env bash
# Create a consistent Compose backup without deleting data or creating volumes.
set -euo pipefail
umask 077
recovery_metadata=(python3 "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/recovery_metadata.py")

usage() { echo "usage: $0 DESTINATION_DIRECTORY" >&2; exit 64; }
test "$#" = 1 || usage
root=$(pwd -P)
destination_arg=$1
destination=$(cd "$destination_arg" && pwd -P) || { echo "destination must already exist" >&2; exit 64; }
test -f "$root/.env" || { echo ".env is required" >&2; exit 64; }
compose=(docker compose --project-directory "$root" --env-file "$root/.env")
config=$(mktemp)
layout_file=$(mktemp)
state_file=$(mktemp)
trap 'rm -f "$config" "$layout_file" "$state_file"' EXIT
"${compose[@]}" config --format json > "$config"

"${recovery_metadata[@]}" backup-config "$config" > "$layout_file"
{
  IFS= read -r project
  IFS= read -r postgres_image
  IFS= read -r seaweed_image
  IFS= read -r mcp_image
  layout=()
  while IFS= read -r entry; do layout[${#layout[@]}]="$entry"; done
} < "$layout_file"
case "${#layout[@]}" in 3) mcp_enabled=0 ;; 5) mcp_enabled=1 ;; *) echo "unexpected Compose storage layout" >&2; exit 65 ;; esac

# Refuse before stopping anything when the source project/volumes are absent.
for entry in "${layout[@]}"; do
  IFS=$'\t' read -r _ _ volume <<< "$entry"
  docker volume inspect "$volume" >/dev/null || { echo "source volume is missing: $volume" >&2; exit 66; }
done
running=$("${compose[@]}" ps --status running --services || true)
grep -qx postgres <<< "$running" || { echo "source PostgreSQL must be running" >&2; exit 66; }

# Inspect all containers so clean stopped states are visible and unstable states fail closed.
"${compose[@]}" ps --all --format json > "$state_file"
"${recovery_metadata[@]}" backup-state "$state_file" "$mcp_enabled"

# Refuse drift between Compose's resolved named volumes and the actual source
# containers before stopping services or creating recovery output.
for entry in "${layout[@]}"; do
  IFS=$'\t' read -r service target volume <<< "$entry"
  container=$("${compose[@]}" ps --all -q "$service")
  test -n "$container" || { echo "source container is missing: $service" >&2; exit 67; }
  if ! mounts=$(docker inspect --format '{{json .Mounts}}' "$container"); then
    echo "could not inspect source mounts for $service" >&2
    exit 67
  fi
  if ! "${recovery_metadata[@]}" source-mount "$service" "$target" "$volume" "$mounts"
  then
    exit 67
  fi
done

# Compare every source container with the effective configured image before stopping anything.
# Compose names an unnamed build output as ${project}-${service}.
verify_image() {
  service=$1
  configured_image=$2
  container=$("${compose[@]}" ps --all -q "$service")
  test -n "$container" || { echo "source container is missing: $service" >&2; return 67; }
  if ! running_id=$(docker inspect --format '{{.Image}}' "$container") || test -z "$running_id"; then
    echo "could not inspect source image for $service" >&2
    return 67
  fi
  expected_image=${configured_image:-"${project}-${service}"}
  if ! configured_id=$(docker image inspect --format '{{.Id}}' "$expected_image") || test -z "$configured_id"; then
    echo "configured image is unavailable for $service: $expected_image" >&2
    return 67
  fi
  if test "$running_id" != "$configured_id"; then
    echo "$service container image mismatch (configured: $expected_image, running: $running_id)" >&2
    return 67
  fi
  printf '%s\n' "$configured_id"
}
if ! postgres_id=$(verify_image postgres "$postgres_image"); then exit 67; fi
verify_image seaweedfs "$seaweed_image" >/dev/null
api_container=$("${compose[@]}" ps --all -q api)
if test -n "$api_container"; then
  api_image=$("${recovery_metadata[@]}" service-image "$config" api)
  verify_image api "$api_image" >/dev/null || exit 67
fi
if test "$mcp_enabled" = 1; then
  verify_image mcp "$mcp_image" >/dev/null || exit 67
  init_container=$("${compose[@]}" ps --all -q mcp-state-init)
  test -n "$init_container" || { echo "MCP state initializer is missing" >&2; exit 67; }
  init_exit=$(docker inspect --format '{{.State.ExitCode}}' "$init_container") || { echo "could not inspect MCP state initializer" >&2; exit 67; }
  test "$init_exit" = 0 || { echo "MCP state initializer did not exit cleanly (exit code $init_exit)" >&2; exit 67; }
fi

stamp=$(date -u +%Y%m%dT%H%M%SZ)
backup_dir="$destination/peppy-${project}-${stamp}"
mkdir "$backup_dir"
api_was_running=0; seaweed_was_running=0; mcp_was_running=0
grep -qx api <<< "$running" && api_was_running=1
grep -qx seaweedfs <<< "$running" && seaweed_was_running=1
if test "$mcp_enabled" = 1 && grep -qx mcp <<< "$running"; then mcp_was_running=1; fi
cleanup() {
  status=$?
  rm -f "$config" "$layout_file" "$state_file"
  if test "$seaweed_was_running" = 1 && ! "${compose[@]}" start seaweedfs >/dev/null 2>&1; then
    echo "warning: failed to restart seaweedfs after backup" >&2
  fi
  if test "$api_was_running" = 1 && ! "${compose[@]}" start api >/dev/null 2>&1; then
    echo "warning: failed to restart api after backup" >&2
  fi
  if test "$mcp_was_running" = 1 && ! "${compose[@]}" start mcp >/dev/null 2>&1; then
    echo "warning: failed to restart mcp after backup" >&2
  fi
  exit "$status"
}
trap cleanup EXIT HUP INT TERM

if test "$api_was_running" = 1; then
  echo "Stopping API; wait for in-flight requests to drain before running this command." >&2
  "${compose[@]}" stop api
fi
"${compose[@]}" exec -T postgres sh -ec 'exec pg_dump -U "$POSTGRES_USER" -d "$POSTGRES_DB" --format=custom' > "$backup_dir/postgres.dump"
if test "$seaweed_was_running" = 1; then "${compose[@]}" stop seaweedfs; fi
if test "$mcp_was_running" = 1; then "${compose[@]}" stop mcp; fi

artifacts=(postgres.dump seaweed-data.tar.gz seaweed-home.tar.gz)
manifest_layout=()
for entry in "${layout[@]}"; do
  IFS=$'\t' read -r service target volume <<< "$entry"
  test "$service" = mcp || manifest_layout[${#manifest_layout[@]}]="$entry"
  test "$service" = seaweedfs || continue
  archive=$([[ "$target" = /data ]] && echo seaweed-data.tar.gz || echo seaweed-home.tar.gz)
  docker run --rm -v "$volume:/source:ro" "$postgres_id" \
    tar --sparse -C /source -czf - . > "$backup_dir/$archive"
done
if test "$mcp_enabled" = 1; then
  for entry in "${layout[@]}"; do
    IFS=$'\t' read -r service target volume <<< "$entry"
    test "$service" = mcp && test "$target" = /var/lib/peppy-mcp || continue
    docker run --rm -v "$volume:/source:ro" "$postgres_id" \
      tar --sparse -C /source -czf - . > "$backup_dir/mcp-state.tar.gz"
    artifacts[${#artifacts[@]}]=mcp-state.tar.gz
    manifest_layout[${#manifest_layout[@]}]="$entry"
  done
fi
postgres_container=$("${compose[@]}" ps --all -q postgres)
seaweed_container=$("${compose[@]}" ps --all -q seaweedfs)
if test "$mcp_enabled" = 1; then mcp_container=$("${compose[@]}" ps --all -q mcp); else mcp_container=; fi
"${recovery_metadata[@]}" backup-manifest "$backup_dir/manifest.json" "$project" "$stamp" \
  "$postgres_image" "$seaweed_image" "$mcp_image" "$postgres_container" "$seaweed_container" "$mcp_container" \
  --layout "${manifest_layout[@]}" --artifacts "${artifacts[@]}"
( cd "$backup_dir" && shasum -a 256 manifest.json "${artifacts[@]}" > manifest.sha256 )
chmod 600 "$backup_dir"/*
manifest_digest=$(shasum -a 256 "$backup_dir/manifest.sha256" | awk '{print $1}')
printf 'PEPPY_BACKUP_MANIFEST_SHA256=%s\n' "$manifest_digest" | tee "$backup_dir.manifest.sha256"
chmod 600 "$backup_dir.manifest.sha256"
echo "Store the manifest digest separately from the backup." >&2
echo "Backup written to $backup_dir" >&2
