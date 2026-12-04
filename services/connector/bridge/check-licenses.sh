#!/bin/sh
# Checks the licences of every module the bridge host links (go list -deps) against
# license-inventory.json. Fails on any GPL, LGPL or AGPL term, on any module missing from the
# inventory, and on any licence file whose hash differs from the recorded one. Peppy's bridge stays
# Apache-2.0 and links no copyleft code (decisions S6).
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
inventory=${LICENSE_INVENTORY:-"$root/license-inventory.json"}
modules=$(mktemp)
trap 'rm -f "$modules"' EXIT

cd "$root"
go list -deps -f '{{with .Module}}{{if not .Main}}{{.Path}}	{{.Version}}	{{.Dir}}{{end}}{{end}}' ./... | sort -u > "$modules"

python3 - "$inventory" "$modules" <<'PY'
import hashlib
import json
import pathlib
import sys

inventory_path, modules_path = map(pathlib.Path, sys.argv[1:])
inventory = json.loads(inventory_path.read_text())
allowed_terms = {"Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "MIT", "Unlicense"}

linked = {}
for line in modules_path.read_text().splitlines():
    if not line.strip():
        continue
    path, version, directory = line.split("\t")
    linked[path] = (version, pathlib.Path(directory))

entries = {entry["path"]: entry for entry in inventory["modules"]}
if set(entries) != set(linked):
    missing = sorted(set(linked) - set(entries))
    stale = sorted(set(entries) - set(linked))
    raise SystemExit(f"license inventory does not match the linked graph: missing {missing}, stale {stale}")

for path, (version, directory) in sorted(linked.items()):
    entry = entries[path]
    if entry["version"] != version:
        raise SystemExit(f"{path}: inventory version {entry['version']} differs from linked {version}")
    family = entry["licenseFamily"]
    for term in family.split(" AND "):
        if "GPL" in term:
            raise SystemExit(f"{path}: copyleft licence {term!r} is not allowed in the bridge host")
        if term not in allowed_terms:
            raise SystemExit(f"{path}: licence {term!r} is not on the allowlist")
    license_file = directory / entry["licenseFile"]
    if not license_file.is_file():
        raise SystemExit(f"{path}: licence file {entry['licenseFile']} is missing from the module")
    if hashlib.sha256(license_file.read_bytes()).hexdigest() != entry["licenseSha256"]:
        raise SystemExit(f"{path}: licence text differs from the recorded hash")

print(f"licence check passed for {len(linked)} linked modules")
PY
