#!/usr/bin/env bash

# Stage the libsodium archives that libsodium-sys-stable's Windows build.rs
# needs under SODIUM_DIST_DIR. The LATEST tarball pair comes from the checked-in
# vendor copy; only the MSVC zip pair is downloaded (over HTTPS, with bounded
# retries). build.rs still verifies every archive with minisign.

set -Eeuo pipefail

usage() {
  echo "usage: $0" >&2
  exit 2
}

(($# == 0)) || usage

readonly vendor_dir='vendor/libsodium-sys-stable'
readonly build_rs="$vendor_dir/build.rs"
readonly expected_build_rs_sha256='48e253478e46d16c39cf4d9caa4c72d0391062746429ebfcf4535846591e1bf4'
readonly msvc_basename='libsodium-1.0.23-stable-msvc'
readonly base_url='https://download.libsodium.org/libsodium/releases'

dist_dir="${RUNNER_TEMP:?RUNNER_TEMP must be set}/libsodium-dist"
github_env="${GITHUB_ENV:?GITHUB_ENV must be set}"
max_attempts=${LIBSODIUM_FETCH_MAX_ATTEMPTS:-5}
retry_delay=${LIBSODIUM_FETCH_RETRY_DELAY_SECONDS:-2}
part=''

cleanup_part() {
  if [[ -n $part ]]; then
    rm -f "$part"
    part=''
  fi
}
trap cleanup_part EXIT
trap 'exit 130' INT TERM

if ! [[ $max_attempts =~ ^([1-9]|10)$ ]]; then
  echo 'LIBSODIUM_FETCH_MAX_ATTEMPTS must be a canonical integer from 1 to 10' >&2
  exit 2
fi
if ! [[ $retry_delay =~ ^(0|[1-9]|[12][0-9]|30)$ ]]; then
  echo 'LIBSODIUM_FETCH_RETRY_DELAY_SECONDS must be a canonical integer from 0 to 30' >&2
  exit 2
fi

# Hash with trailing CRs removed per line, so core.autocrlf checkouts match LF checkouts.
sha256_lf_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sed $'s/\r$//' "$1" | sha256sum
  elif command -v shasum >/dev/null 2>&1; then
    sed $'s/\r$//' "$1" | shasum -a 256
  else
    echo 'sha256sum or shasum is required to verify the libsodium build script' >&2
    exit 1
  fi
}

is_windows=false
if [[ ${OSTYPE:-} == msys* || ${OSTYPE:-} == cygwin* || ${RUNNER_OS:-} == Windows ]]; then
  is_windows=true
  if ! command -v cygpath >/dev/null 2>&1; then
    echo 'cygpath is required to export a Windows SODIUM_DIST_DIR' >&2
    exit 1
  fi
fi

if [[ ! -r $build_rs ]]; then
  echo "cannot read libsodium build script: $build_rs" >&2
  exit 1
fi
actual_build_rs_sha256=$(sha256_lf_file "$build_rs")
if [[ ${actual_build_rs_sha256%% *} != "$expected_build_rs_sha256" ]]; then
  echo "libsodium build script changed: $build_rs (sha256 ${actual_build_rs_sha256%% *}); review it and update expected_build_rs_sha256 and msvc_basename in prepare-windows-libsodium.sh" >&2
  exit 1
fi

for vendored in LATEST.tar.gz LATEST.tar.gz.minisig2; do
  if [[ ! -s "$vendor_dir/$vendored" ]]; then
    echo "checked-in libsodium archive is missing or empty: $vendor_dir/$vendored" >&2
    exit 1
  fi
done

mkdir -p "$dist_dir"

# Always refresh from the checked-in copy so a stale file cannot override the pinned tarball.
copy_vendored() {
  local file=$1

  part="$dist_dir/.${file}.part.$$"
  cp -f "$vendor_dir/$file" "$part"
  mv "$part" "$dist_dir/$file"
  part=''
}

fetch_file() {
  local file=$1
  local attempt

  if [[ -s "$dist_dir/$file" ]]; then
    return 0
  fi

  for ((attempt = 1; attempt <= max_attempts; attempt++)); do
    part="$dist_dir/.${file}.part.$$"
    if curl --proto '=https' --proto-redir '=https' --fail --silent --show-error --location --connect-timeout 20 --max-time 180 --output "$part" "${base_url}/${file}" && [[ -s $part ]]; then
      mv "$part" "$dist_dir/$file"
      part=''
      return 0
    fi

    cleanup_part
    if ((attempt == max_attempts)); then
      echo "failed to fetch $file after $max_attempts attempts from $base_url" >&2
      exit 1
    fi
    if ((retry_delay > 0)); then
      sleep "$(( 10#$retry_delay * (1 << (attempt - 1)) ))"
    fi
  done
}

copy_vendored LATEST.tar.gz
copy_vendored LATEST.tar.gz.minisig2
for file in "${msvc_basename}.zip" "${msvc_basename}.zip.minisig2"; do
  fetch_file "$file"
done

if [[ $is_windows == true ]]; then
  export_dir="$(cygpath -w "$dist_dir")"
  export_dir=${export_dir%$'\r'}
else
  export_dir=$dist_dir
fi

if [[ -z $export_dir || $export_dir == *$'\n'* || $export_dir == *$'\r'* ]]; then
  echo 'refusing to write invalid SODIUM_DIST_DIR value to GITHUB_ENV' >&2
  exit 1
fi

printf 'SODIUM_DIST_DIR=%s\n' "$export_dir" >> "$github_env"
echo "libsodium archives ready in $dist_dir"
