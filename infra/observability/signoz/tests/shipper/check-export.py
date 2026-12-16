#!/usr/bin/env python3
"""Check a file-exporter OTLP/JSON capture from the shipper fixture.

Usage: check-export.py <received.jsonl> [skip_lines]
Fails (exit 1) on any record whose shape differs from the contract: four resource
attributes, exactly one log attribute event.name, empty body, production environment.
Also fails if any CANARY token from the fixtures reaches the capture.
"""
import json
import sys
from collections import Counter

RESOURCE_KEYS = {"service.name", "service.version", "deployment.environment", "peppy.slot"}
EXPECTED = {
    ("hosted", "blue"): ["hosted.scheduler_failed", "server.wake_failed", "database.failed"],
    ("relay", "blue"): ["wake.delivery_failed", "database.failed"],
    ("hosted", "green"): ["service.started"],
    ("relay", "green"): ["service.started"],
    ("hosted-mcp", "singleton"): ["service.started", "mcp.sync_failed", "mcp.webhook_failed"],
}


def value(any_value):
    return next(iter(any_value.values()))


def main():
    path = sys.argv[1]
    skip = int(sys.argv[2]) if len(sys.argv) > 2 else 0
    with open(path, encoding="utf-8") as handle:
        lines = handle.read().splitlines()[skip:]
    failures = []
    expected = Counter((service, slot, event) for (service, slot), events in EXPECTED.items() for event in events)
    received = Counter()
    for line in lines:
        for resource_logs in json.loads(line).get("resourceLogs", []):
            resource = {a["key"]: value(a["value"]) for a in resource_logs["resource"]["attributes"]}
            if set(resource) != RESOURCE_KEYS or resource["deployment.environment"] != "production":
                failures.append(("resource", sorted(resource)))
            for scope in resource_logs["scopeLogs"]:
                for record in scope["logRecords"]:
                    attrs = {a["key"]: value(a["value"]) for a in record.get("attributes", [])}
                    event = attrs.get("event.name")
                    received[resource.get("service.name"), resource.get("peppy.slot"), event] += 1
                    if set(attrs) != {"event.name"}:
                        failures.append("attributes")
                    severity = ("INFO", 9) if event == "service.started" else ("WARN", 13)
                    if (record.get("severityText"), record.get("severityNumber")) != severity:
                        failures.append("severity")
                    if record.get("body") != {"stringValue": ""}:
                        failures.append("body")
    if received != expected:
        failures.append("expected exactly the ten positive fixture events with their service and slot")
    canaries = sum(line.count("CANARY") for line in lines)
    print(f"exported records: {sum(received.values())}; canary hits: {canaries}; violations: {len(failures)}")
    if canaries or failures:
        for failure in failures:
            print("violation:", failure)
        sys.exit(1)


if __name__ == "__main__":
    main()
