#!/usr/bin/env bash
# Restore only into a fresh, distinct Compose project. Existing volumes are never changed.
set -euo pipefail
umask 077

usage() { echo "usage: $0 BACKUP_DIRECTORY NEW_COMPOSE_PROJECT" >&2; exit 64; }
test "$#" = 2 || usage
command -v python3 >/dev/null || { echo "python3 is required" >&2; exit 64; }
recovery_metadata=(python3 "$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")/recovery_metadata.py")
root=$(pwd -P)
archive_arg=$1
archive=$(cd "$archive_arg" && pwd -P) || { echo "backup directory must exist" >&2; exit 64; }
target_project_arg=$2
target_project=$target_project_arg
case "$target_project" in *[!a-z0-9_-]*|''|[-_]* ) echo "project name must start with lowercase letter/digit and use lowercase letters, digits, _ or -" >&2; exit 64;; esac
test -f "$root/.env" || { echo ".env is required" >&2; exit 64; }
[[ ${PEPPY_RESTORE_MANIFEST_SHA256:-} =~ ^[0-9a-f]{64}$ ]] || { echo "PEPPY_RESTORE_MANIFEST_SHA256 must be a trusted lowercase SHA-256 digest" >&2; exit 64; }
test -f "$archive/manifest.sha256" || { echo "backup checksum manifest is missing" >&2; exit 64; }
manifest_digest=$(shasum -a 256 "$archive/manifest.sha256" | awk '{print $1}')
test "$manifest_digest" = "$PEPPY_RESTORE_MANIFEST_SHA256" || { echo "backup checksum manifest SHA-256 mismatch" >&2; exit 65; }
test -f "$archive/manifest.json" || { echo "invalid backup directory" >&2; exit 64; }

"${recovery_metadata[@]}" validate-backup-manifest "$archive"
( cd "$archive" && shasum -a 256 -c manifest.sha256 )
"${recovery_metadata[@]}" check-archives "$archive"
postgres_image=$("${recovery_metadata[@]}" manifest-postgres-image "$archive/manifest.json")
source_project=$("${recovery_metadata[@]}" manifest-source-project "$archive/manifest.json")
test "$target_project" != "$source_project" || { echo "restore target must differ from source project" >&2; exit 64; }
compose=(docker compose --project-name "$target_project" --project-directory "$root" --env-file "$root/.env")
config=$(mktemp); volumes_file=$(mktemp); trap 'rm -f "$config" "$volumes_file"' EXIT
"${compose[@]}" config --format json > "$config"
target_postgres_image=$("${recovery_metadata[@]}" service-image "$config" postgres)
if ! local_postgres_id=$(docker image inspect --format '{{.Id}}' "$postgres_image") || test "$local_postgres_id" != "$postgres_image"; then
  echo "backup PostgreSQL image is not available locally: $postgres_image" >&2
  exit 65
fi
if test -n "$target_postgres_image"; then
  if ! target_postgres_id=$(docker image inspect --format '{{.Id}}' "$target_postgres_image") || test "$target_postgres_id" != "$postgres_image"; then
    echo "target PostgreSQL image does not match backup: $target_postgres_image" >&2
    exit 65
  fi
fi
"${recovery_metadata[@]}" restore-layout "$config" "$archive/manifest.json" > "$volumes_file"
volumes=()
while IFS= read -r volume; do volumes[${#volumes[@]}]="$volume"; done < "$volumes_file"
case "${#volumes[@]}" in 3) mcp_enabled=0 ;; 5) mcp_enabled=1 ;; *) echo "unexpected target storage layout" >&2; exit 65 ;; esac
for volume in "${volumes[@]}"; do
  docker volume inspect "$volume" >/dev/null 2>&1 && { echo "restore target volume already exists: $volume" >&2; exit 73; }
done

"${compose[@]}" create postgres seaweedfs >/dev/null
data_volume=${volumes[1]}; home_volume=${volumes[2]}
# The pinned SeaweedFS image runs weed as seaweed (1000:1000), but its
# entrypoint only recursively chowns when /data itself has a different owner.
# Apply trusted service ownership and private data modes, never archive metadata.
docker run --pull never --rm -v "$data_volume:/destination" -v "$archive:/backup:ro" "$postgres_image" sh -ec 'tar --no-same-owner --no-same-permissions -C /destination -xzf /backup/seaweed-data.tar.gz && chown -R 1000:1000 /destination && find /destination -type d -exec chmod 0700 {} + && find /destination -type f -exec chmod 0600 {} +'
docker run --pull never --rm -v "$home_volume:/destination" -v "$archive:/backup:ro" "$postgres_image" sh -ec 'tar --no-same-owner --no-same-permissions -C /destination -xzf /backup/seaweed-home.tar.gz && chown -R 0:0 /destination && find /destination -type d -exec chmod 0700 {} + && find /destination -type f -exec chmod 0600 {} +'
if test "$mcp_enabled" = 1; then
  # Match compose.mcp.yml storage ownership and custody.rs private-file policy.
  mcp_state_volume=${volumes[3]}
  "${compose[@]}" create mcp-state-init >/dev/null
  docker run --pull never --rm -v "$mcp_state_volume:/destination" -v "$archive:/backup:ro" "$postgres_image" sh -ec 'tar --no-same-owner --no-same-permissions -C /destination -xzf /backup/mcp-state.tar.gz && chown -R 10001:10001 /destination && find /destination -type d -exec chmod 0700 {} + && find /destination -type f -exec chmod 0600 {} +'
fi
if ! "${compose[@]}" up --wait postgres; then
  echo "PostgreSQL startup failed; restore aborted before pg_restore" >&2
  exit 74
fi
# pg_isready can mark the entrypoint's temporary socket-only server healthy
# before it creates POSTGRES_DB. Require the initialized TCP server and target
# database before restoring.
if ! "${compose[@]}" exec -T postgres sh -ec '
  attempt=0
  while test "$attempt" -lt 60; do
    if PGCONNECT_TIMEOUT=2 PGPASSWORD="$POSTGRES_PASSWORD" psql --no-password -h 127.0.0.1 -U "$POSTGRES_USER" -d "$POSTGRES_DB" -Atqc "SELECT 1" 2>/dev/null | grep -qx 1; then
      exit 0
    fi
    attempt=$((attempt + 1))
    sleep 1
  done
  exit 1
'; then
  echo "PostgreSQL target database did not become ready; restore aborted before pg_restore" >&2
  exit 74
fi
"${compose[@]}" exec -T postgres sh -ec 'pg_restore --single-transaction --exit-on-error -U "$POSTGRES_USER" -d "$POSTGRES_DB" --no-owner --no-privileges' < "$archive/postgres.dump"
echo "Restore complete for $target_project. API and migrations remain stopped for operator reconciliation." >&2
