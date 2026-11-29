#!/usr/bin/env bash
set -euo pipefail

[ "$#" -eq 2 ] || { echo "usage: $0 <aab> <output-apk>" >&2; exit 2; }
aab=$1
output=$2
[ -f "$aab" ] || { echo "AAB not found: $aab" >&2; exit 1; }
if [ -z "${BUNDLETOOL_JAR:-}" ] || [ ! -f "$BUNDLETOOL_JAR" ]; then
  echo 'BUNDLETOOL_JAR must name the verified bundletool JAR' >&2
  exit 1
fi
[ ! -e "$output" ] || { echo "output already exists: $output" >&2; exit 1; }
tmp=$(mktemp -d "$(dirname "$output")/.peppy-smoke.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
password=peppy-smoke
alias=peppy-smoke
keytool -J-Duser.language=en -J-Duser.country=US -genkeypair -keystore "$tmp/smoke.keystore" -storetype PKCS12 -storepass "$password" -keypass "$password" -alias "$alias" -dname 'CN=peppy-smoke' -keyalg RSA -keysize 2048 -validity 2 >&2
java -jar "$BUNDLETOOL_JAR" build-apks --mode=universal --bundle="$aab" --output="$tmp/universal.apks" --ks="$tmp/smoke.keystore" --ks-pass="pass:$password" --ks-key-alias="$alias" --key-pass="pass:$password" >&2
if ! unzip -p "$tmp/universal.apks" universal.apk > "$tmp/universal.apk"; then
  echo 'bundletool archive is missing universal.apk' >&2
  exit 1
fi
mv "$tmp/universal.apk" "$output"
