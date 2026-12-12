#!/usr/bin/env bash
#
# Installs apt packages on a Linux runner with bounded, retried index refresh and download
# phases. The final install is deliberately unbounded so dpkg is never killed mid-unpack.
# An attempt that grows its phase's apt directory made progress and is retried without a cap;
# the workflow step timeout is the only overall limit on progressing attempts.
#
# Usage: install-apt-packages.sh [--strict-index] <package>...
# PEPPY_APT_ETC_DIR overrides /etc/apt for test fixtures.

set -euo pipefail

apt_options=(-o Acquire::Retries=3 -o Acquire::http::Timeout=30 -o Acquire::https::Timeout=30 -o DPkg::Lock::Timeout=120)
strict_index=false

usage() {
  echo "usage: $0 [--strict-index] <package>..." >&2
}

# Prints an integer tunable from the environment; exits 2 when it is not an integer of at least MINIMUM.
read_count() {
  local name=$1 default=$2 minimum=$3 value
  value="${!name:-$default}"
  if [[ ! "$value" =~ ^[0-9]+$ ]] || ((10#$value < minimum)); then
    echo "$name must be an integer of at least $minimum: $value" >&2
    exit 2
  fi
  printf '%s' "$((10#$value))"
}

# Prints the total bytes under an apt directory, partial downloads included; 0 when unmeasurable.
measure_progress() {
  local bytes
  bytes=$(sudo du -sb "$1" 2>/dev/null | cut -f1 || true)
  if [[ "$bytes" =~ ^[0-9]+$ ]]; then
    printf '%s' "$bytes"
  else
    printf '0'
  fi
}

# Runs one apt-get phase under a time bound. Attempts that grow PROGRESS_DIR are retried; $attempts
# consecutive attempts without growth fail the phase with the last attempt's exit status.
run_bounded_phase() {
  local phase=$1 seconds=$2 progress_dir=$3 attempt=0 stagnant=0 before after status
  shift 3
  while true; do
    attempt=$((attempt + 1))
    before=$(measure_progress "$progress_dir")
    status=0
    sudo timeout --kill-after=15s "${seconds}s" "$@" || status=$?
    if ((status == 0)); then
      return 0
    fi
    after=$(measure_progress "$progress_dir")
    if ((after > before)); then
      stagnant=0
      echo "::warning::apt-get $phase attempt $attempt ended with exit status $status after making progress ($((after - before)) bytes); continuing" >&2
    else
      stagnant=$((stagnant + 1))
      if ((stagnant >= attempts)); then
        echo "::error::apt-get $phase failed after $stagnant consecutive attempts without progress; last exit status $status" >&2
        exit "$status"
      fi
      echo "::warning::apt-get $phase attempt $attempt ended with exit status $status without progress; retrying ($stagnant of $attempts)" >&2
    fi
    sleep "$retry_pause_seconds"
  done
}

while [[ $# -gt 0 && "$1" == --* ]]; do
  case "$1" in
    --strict-index)
      strict_index=true
      ;;
    *)
      usage
      exit 2
      ;;
  esac
  shift
done

if [[ $# -eq 0 ]]; then
  usage
  exit 2
fi
packages=("$@")

update_seconds=$(read_count PEPPY_APT_UPDATE_SECONDS 120 1)
download_seconds=$(read_count PEPPY_APT_DOWNLOAD_SECONDS 600 1)
attempts=$(read_count PEPPY_APT_ATTEMPTS 3 1)
retry_pause_seconds=$(read_count PEPPY_APT_RETRY_PAUSE_SECONDS 5 0)

all_installed=true
for package in "${packages[@]}"; do
  if [[ "$(dpkg-query -W -f='${db:Status-Status}' "$package" 2>/dev/null || true)" != installed ]]; then
    all_installed=false
    break
  fi
done
if [[ "$all_installed" == true ]]; then
  echo "All requested packages are already installed; nothing to install."
  exit 0
fi

apt_etc_dir="${PEPPY_APT_ETC_DIR:-/etc/apt}"
scoped_sources_dir=$(mktemp -d /tmp/peppy-apt-sources.XXXXXX)
trap 'rm -rf "$scoped_sources_dir"' EXIT
chmod 0755 "$scoped_sources_dir"
mkdir -m 0755 "$scoped_sources_dir/sources.list.d"

# Filter every source file by URI host, including folded DEB822 URI fields.
python3 - "$apt_etc_dir" "$scoped_sources_dir" <<'PY'
import os
import re
import sys
from pathlib import Path
from urllib.parse import urlparse

source_root, destination = map(Path, sys.argv[1:])
PART_NAME = re.compile(r"[A-Za-z0-9_-][A-Za-z0-9_.-]*\.(?:list|sources)\Z")


def official_http_uri(uri):
    try:
        parsed = urlparse(uri)
        host = parsed.hostname
    except ValueError:
        return False
    return parsed.scheme.lower() in ("http", "https") and host is not None and any(
        host == domain or host.endswith("." + domain)
        for domain in ("ubuntu.com", "debian.org")
    )


staged_mirrors = {}


def stage_official_uri(uri):
    if official_http_uri(uri):
        return uri
    try:
        parsed = urlparse(uri)
    except ValueError:
        return None
    if (
        parsed.scheme.lower() != "mirror+file"
        or parsed.netloc
        or not parsed.path
        or parsed.params
        or parsed.query
        or parsed.fragment
    ):
        return None
    mirror_path = Path(parsed.path)
    if not mirror_path.is_absolute() or not mirror_path.is_file() or not os.access(mirror_path, os.R_OK):
        return None
    if mirror_path in staged_mirrors:
        return staged_mirrors[mirror_path]
    official_lines = []
    for raw in mirror_path.read_text().splitlines():
        stripped = raw.strip()
        if not stripped or stripped.startswith("#"):
            continue
        parts = stripped.split()
        if official_http_uri(parts[0]):
            official_lines.append(stripped)
    if not official_lines:
        staged_mirrors[mirror_path] = None
        return None
    mirror_index = sum(1 for value in staged_mirrors.values() if value is not None)
    mirror_file = destination / f"mirrors-{mirror_index}.txt"
    mirror_file.write_text("\n".join(official_lines) + "\n")
    os.chmod(mirror_file, 0o644)
    staged_uri = f"mirror+file:{mirror_file}"
    staged_mirrors[mirror_path] = staged_uri
    return staged_uri


def readable_files(paths):
    return [path for path in paths if path.is_file() and os.access(path, os.R_OK)]


def legacy_lines(path):
    for raw in path.read_text().splitlines():
        line = raw.split("#", 1)[0].strip()
        tokens = line.split()
        if len(tokens) < 2 or tokens[0] not in ("deb", "deb-src"):
            continue
        index = 1
        if tokens[index].startswith("["):
            while index < len(tokens) and not tokens[index].endswith("]"):
                index += 1
            index += 1
        if index < len(tokens):
            staged = stage_official_uri(tokens[index])
            if staged is not None:
                tokens[index] = staged
                yield " ".join(tokens)


def source_stanzas(path):
    fields = []
    for line in path.read_text().splitlines() + [""]:
        if line.lstrip().startswith("#"):
            continue
        if not line.strip():
            if fields:
                yield fields
                fields = []
        elif line[0].isspace() and fields:
            fields[-1][1].append(line)
        elif ":" in line:
            key, value = line.split(":", 1)
            fields.append([key, [value.strip()]])
        else:
            fields = []


def filtered_stanza(fields):
    values = {key.lower(): " ".join(part.strip() for part in parts) for key, parts in fields}
    if values.get("enabled", "").lower() in ("no", "false", "0"):
        return None
    types = values.get("types", "").split()
    uris = [staged for uri in values.get("uris", "").split() if (staged := stage_official_uri(uri)) is not None]
    if not any(kind in ("deb", "deb-src") for kind in types) or not uris:
        return None
    result = []
    for key, parts in fields:
        if key.lower() == "uris":
            result.append(f"{key}: {' '.join(uris)}")
        else:
            result.append(f"{key}: {parts[0]}")
            result.extend(parts[1:])
    return "\n".join(result)


parts_dir = source_root / "sources.list.d"
part_files = (
    [path for path in sorted(parts_dir.iterdir()) if PART_NAME.fullmatch(path.name)]
    if parts_dir.is_dir() and os.access(parts_dir, os.R_OK | os.X_OK)
    else []
)
legacy_paths = readable_files(
    [source_root / "sources.list", *(path for path in part_files if path.suffix == ".list")]
)
source_paths = readable_files([path for path in part_files if path.suffix == ".sources"])
lines = [line for path in legacy_paths for line in legacy_lines(path)]
stanzas = [
    filtered
    for path in source_paths
    for fields in source_stanzas(path)
    if (filtered := filtered_stanza(fields)) is not None
]
if not lines and not stanzas:
    print(f"::error::no official Ubuntu or Debian apt archive sources found under {source_root}", file=sys.stderr)
    sys.exit(2)
(destination / "sources.list").write_text("\n".join(lines) + ("\n" if lines else ""))
if stanzas:
    (destination / "sources.list.d" / "official.sources").write_text("\n\n".join(stanzas) + "\n")
PY
chmod 0644 "$scoped_sources_dir/sources.list"
if [[ -f "$scoped_sources_dir/sources.list.d/official.sources" ]]; then
  chmod 0644 "$scoped_sources_dir/sources.list.d/official.sources"
fi
apt_options+=(-o "Dir::Etc::sourcelist=$scoped_sources_dir/sources.list" -o "Dir::Etc::sourceparts=$scoped_sources_dir/sources.list.d")

update_command=(apt-get "${apt_options[@]}" update)
if [[ "$strict_index" == true ]]; then
  update_command+=(--error-on=any)
fi
run_bounded_phase "index refresh" "$update_seconds" /var/lib/apt/lists "${update_command[@]}"

run_bounded_phase "package download" "$download_seconds" /var/cache/apt/archives \
  apt-get "${apt_options[@]}" install --yes --download-only "${packages[@]}"

sudo apt-get "${apt_options[@]}" install --yes "${packages[@]}"
