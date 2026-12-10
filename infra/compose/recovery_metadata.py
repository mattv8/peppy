"""Compose recovery metadata checks shared by backup.sh and restore.sh.

Standard library only. Each subcommand keeps the stderr text and exit status
that the shell scripts relied on before these checks were consolidated here.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import tarfile
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path
from typing import Any

Layout = tuple[str, str, str]

POSTGRES_TARGET = "/var/lib/postgresql"
SEAWEED_TARGETS = ("/data", "/root/.seaweedfs")
MCP_TARGETS = ("/var/lib/peppy-mcp", "/run/peppy-mcp")
RESTORE_STORAGE = (("postgres", POSTGRES_TARGET), ("seaweedfs", "/data"), ("seaweedfs", "/root/.seaweedfs"))

MANIFEST_NAME = "manifest.json"
CHECKSUM_NAME = "manifest.sha256"
MCP_ARTIFACT = "mcp-state.tar.gz"
BASELINE_ARTIFACTS = frozenset({"postgres.dump", "seaweed-data.tar.gz", "seaweed-home.tar.gz"})
CHECKSUM_ENTRY = re.compile(
    r"[0-9a-fA-F]{64}  (manifest\.json|postgres\.dump|seaweed-data\.tar\.gz|seaweed-home\.tar\.gz|mcp-state\.tar\.gz)"
)
PINNED_IMAGE_ID = re.compile(r"sha256:[0-9a-f]{64}")

BACKUP_STATES: dict[str, set[str]] = {
    "postgres": {"running"},
    "api": {"running", "created", "exited"},
    "seaweedfs": {"running", "created", "exited"},
}
MCP_BACKUP_STATES: dict[str, set[str]] = {
    "mcp": {"running", "created", "exited"},
    "mcp-state-init": {"exited"},
}


def load_json(path: str | Path) -> Any:
    with Path(path).open(encoding="utf-8") as handle:
        return json.load(handle)


def read_text(path: str | Path) -> str:
    with Path(path).open(encoding="utf-8") as handle:
        return handle.read()


def volume_mounts(service: Mapping[str, Any]) -> dict[str, Mapping[str, Any]]:
    return {mount.get("target"): mount for mount in service.get("volumes", []) if mount.get("type") == "volume"}


def volume_name(config: Mapping[str, Any], mount: Mapping[str, Any]) -> str:
    return config["volumes"][mount["source"]]["name"]


def require_distinct(names: Sequence[str], message: str) -> None:
    if len(set(names)) != len(names):
        raise SystemExit(message)


def named_volume_rows(config: Mapping[str, Any], service: str, targets: Sequence[str]) -> list[Layout]:
    mounts = volume_mounts(config["services"][service])
    if set(mounts) & set(targets) != set(targets):
        raise SystemExit(f"missing expected named-volume mount for {service}")
    return [(service, target, volume_name(config, mounts[target])) for target in sorted(targets)]


def backup_layout(config: Mapping[str, Any]) -> list[Layout]:
    rows = named_volume_rows(config, "postgres", (POSTGRES_TARGET,))
    rows += named_volume_rows(config, "seaweedfs", SEAWEED_TARGETS)
    if "mcp" in config["services"]:
        rows += named_volume_rows(config, "mcp", MCP_TARGETS)
    require_distinct([name for _, _, name in rows], "Compose storage mounts must resolve to distinct volume names")
    return rows


def print_backup_config(config_path: str) -> None:
    config = load_json(config_path)
    layout = backup_layout(config)
    mcp = config["services"].get("mcp")
    print(config["name"])
    print(config["services"]["postgres"].get("image", ""))
    print(config["services"]["seaweedfs"].get("image", ""))
    print(mcp.get("image", "") if mcp is not None else "")
    for row in layout:
        print("\t".join(row))


def print_service_image(config_path: str, service: str) -> None:
    print(load_json(config_path)["services"][service].get("image", ""))


def parse_compose_state(text: str) -> list[dict[str, Any]]:
    try:
        parsed = json.loads(text)
        services = parsed if isinstance(parsed, list) else [parsed]
    except json.JSONDecodeError:
        services = [json.loads(line) for line in text.splitlines() if line.strip()]
    if not services or not all(isinstance(service, dict) for service in services):
        raise SystemExit("could not parse compose state")
    return services


def check_backup_state(state_path: str, mcp_enabled: bool) -> None:
    services = parse_compose_state(read_text(state_path))
    state_map = {service["Service"]: service["State"] for service in services if "Service" in service}
    allowed = BACKUP_STATES | (MCP_BACKUP_STATES if mcp_enabled else {})
    for service, valid_states in allowed.items():
        state = state_map.get(service, "")
        if state and state not in valid_states:
            raise SystemExit(f"{service} is in invalid state for backup: {state}")


def check_source_mount(service: str, target: str, expected_volume: str, mounts_json: str) -> None:
    try:
        actual = json.loads(mounts_json)
    except json.JSONDecodeError:
        raise SystemExit(f"could not parse source mounts for {service}")
    for mount in actual:
        if mount.get("Destination") == target:
            if mount.get("Type") == "volume" and mount.get("Name") == expected_volume:
                return
            break
    raise SystemExit(f"{service} configured named-volume mount does not match source container at {target}")


def image_id(container: str) -> str:
    return subprocess.check_output(["docker", "inspect", "--format", "{{.Image}}", container], text=True).strip()


def write_backup_manifest(args: argparse.Namespace) -> None:
    configured = {"postgres": args.postgres_image, "seaweedfs": args.seaweed_image}
    running_ids = {"postgres": image_id(args.postgres_container), "seaweedfs": image_id(args.seaweed_container)}
    if args.mcp_image:
        configured["mcp"] = args.mcp_image
        running_ids["mcp"] = image_id(args.mcp_container)
    mounts = [dict(zip(("service", "target", "volume"), item.split("\t"))) for item in args.layout]
    manifest = {
        "format_version": 2,
        "created_at_utc": args.stamp,
        "source_project": args.project,
        "images": {"configured": configured, "running_ids": running_ids},
        "mounts": mounts,
        "artifacts": args.artifacts,
    }
    with Path(args.output).open("w", encoding="utf-8") as handle:
        json.dump(manifest, handle, sort_keys=True)


def validate_backup_manifest(directory: str) -> None:
    root = Path(directory)
    manifest = load_json(root / MANIFEST_NAME)
    artifacts = set(manifest.get("artifacts", []))
    if manifest.get("format_version") != 2 or artifacts not in (BASELINE_ARTIFACTS, BASELINE_ARTIFACTS | {MCP_ARTIFACT}):
        raise SystemExit("unsupported backup manifest")
    if {entry.name for entry in root.iterdir()} != artifacts | {MANIFEST_NAME, CHECKSUM_NAME}:
        raise SystemExit("backup has an unexpected or missing artifact")
    checksum_entries = []
    with (root / CHECKSUM_NAME).open(encoding="ascii") as checksums:
        for line in checksums.read().splitlines():
            match = CHECKSUM_ENTRY.fullmatch(line)
            if not match:
                raise SystemExit("manifest.sha256 has an invalid entry")
            checksum_entries.append(match.group(1))
    required = artifacts | {MANIFEST_NAME}
    if len(checksum_entries) != len(required) or set(checksum_entries) != required:
        raise SystemExit("manifest.sha256 must list each required artifact exactly once")


def check_archive_members(directory: str) -> None:
    root = Path(directory)
    for name in load_json(root / MANIFEST_NAME)["artifacts"]:
        if not name.endswith(".tar.gz"):
            continue
        with tarfile.open(root / name, "r:gz") as archive:
            for member in archive:
                if member.name.startswith("/") or ".." in member.name.split("/"):
                    raise SystemExit(f"unsafe archive member: {member.name}")
                # Reject all links and special files: link chains can redirect later writes.
                if not (member.isfile() or member.isdir()):
                    raise SystemExit(f"unsafe archive member type: {member.name}")


def print_manifest_postgres_image(manifest_path: str) -> None:
    image = load_json(manifest_path)["images"]["running_ids"]["postgres"]
    if not isinstance(image, str) or not PINNED_IMAGE_ID.fullmatch(image):
        raise SystemExit("backup PostgreSQL image ID must be a pinned sha256 digest")
    print(image)


def print_manifest_source_project(manifest_path: str) -> None:
    print(load_json(manifest_path)["source_project"])


def check_restore_target(config: Mapping[str, Any], manifest: Mapping[str, Any]) -> None:
    configured = manifest["images"]["configured"]
    for service in ("postgres", "seaweedfs"):
        if config["services"][service].get("image", "") != configured[service]:
            raise SystemExit(f"target {service} image does not match backup")
    has_mcp_artifact = MCP_ARTIFACT in manifest["artifacts"]
    if has_mcp_artifact != ("mcp" in config["services"]):
        raise SystemExit("MCP overlay and backup artifact must be selected together")
    if not has_mcp_artifact:
        return
    if config["services"]["mcp"].get("image", "") != configured.get("mcp", ""):
        raise SystemExit("target mcp image does not match backup")
    if not set(MCP_TARGETS) <= set(volume_mounts(config["services"]["mcp"])):
        raise SystemExit("target MCP storage layout mismatch")


def restore_volume_names(config: Mapping[str, Any]) -> list[str]:
    names = []
    for service, target in RESTORE_STORAGE:
        mount = volume_mounts(config["services"][service]).get(target)
        if mount is None:
            raise SystemExit("target storage layout mismatch")
        names.append(volume_name(config, mount))
    if "mcp" in config["services"]:
        mounts = volume_mounts(config["services"]["mcp"])
        names.extend(volume_name(config, mounts[target]) for target in MCP_TARGETS)
    require_distinct(names, "target storage mounts must resolve to distinct volume names")
    return names


def print_restore_layout(config_path: str, manifest_path: str) -> None:
    config = load_json(config_path)
    check_restore_target(config, load_json(manifest_path))
    for name in restore_volume_names(config):
        print(name)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)

    def command(name: str, handler: Callable[..., None], *arguments: str) -> argparse.ArgumentParser:
        subparser = commands.add_parser(name)
        for argument in arguments:
            subparser.add_argument(argument)
        subparser.set_defaults(handler=handler)
        return subparser

    command("backup-config", lambda args: print_backup_config(args.config), "config")
    command("service-image", lambda args: print_service_image(args.config, args.service), "config", "service")
    command("backup-state", lambda args: check_backup_state(args.state, args.mcp_enabled == "1"), "state", "mcp_enabled")
    command("source-mount", lambda args: check_source_mount(args.service, args.target, args.volume, args.mounts),
            "service", "target", "volume", "mounts")
    manifest = command(
        "backup-manifest",
        write_backup_manifest,
        "output", "project", "stamp", "postgres_image", "seaweed_image", "mcp_image",
        "postgres_container", "seaweed_container", "mcp_container",
    )
    manifest.add_argument("--layout", nargs="*", default=[])
    manifest.add_argument("--artifacts", nargs="*", default=[])
    command("validate-backup-manifest", lambda args: validate_backup_manifest(args.directory), "directory")
    command("check-archives", lambda args: check_archive_members(args.directory), "directory")
    command("manifest-postgres-image", lambda args: print_manifest_postgres_image(args.manifest), "manifest")
    command("manifest-source-project", lambda args: print_manifest_source_project(args.manifest), "manifest")
    command("restore-layout", lambda args: print_restore_layout(args.config, args.manifest), "config", "manifest")
    return parser


def main() -> None:
    args = build_parser().parse_args()
    args.handler(args)


if __name__ == "__main__":
    main()
