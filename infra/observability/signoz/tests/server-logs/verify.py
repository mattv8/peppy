#!/usr/bin/env python3
"""Checks the server-log listener suite's output.

Usage:
  verify.py sink SINK_LOG EXPECT_JSON   records that reached the stand-in SigNoz collector
  verify.py metrics METRICS_TXT         edge metrics: drop counters, and no canary
  verify.py canaries FILE...            no canary text in any storage surface
"""
import collections
import json
import sys

CANARY = "CANARY"
RESOURCE_KEYS = {"service.name", "service.version", "deployment.environment", "peppy.slot",
                 "peppy.replica", "diagnostics.ingest_kind"}
ZERO_TRACE = {"", "0" * 32}
ZERO_SPAN = {"", "0" * 16}


def fail(message):
    print("FAIL: " + message)
    raise SystemExit(1)


def value_of(any_value):
    return next(iter(any_value.values())) if any_value else None


def load_records(text):
    records = []
    for line in text.splitlines():
        if not line.startswith("{"):
            continue
        for resource_log in json.loads(line).get("resourceLogs", []):
            resource = {a["key"]: value_of(a["value"])
                        for a in resource_log.get("resource", {}).get("attributes", [])}
            for scope_log in resource_log.get("scopeLogs", []):
                scope = scope_log.get("scope", {})
                for rec in scope_log.get("logRecords", []):
                    records.append({
                        "resource": resource,
                        "resource_schema": resource_log.get("schemaUrl", ""),
                        "scope_name": scope.get("name"),
                        "scope_schema": scope_log.get("schemaUrl", ""),
                        "scope_attrs": scope.get("attributes", []),
                        "rec": rec,
                        "attrs": {a["key"]: value_of(a["value"]) for a in rec.get("attributes", [])},
                    })
    return records


def check_record(record):
    resource, rec, attrs = record["resource"], record["rec"], record["attrs"]
    if set(resource) != RESOURCE_KEYS:
        fail(f"resource attributes are not exactly the contract: {sorted(resource)}")
    if resource["diagnostics.ingest_kind"] != "hosted-server":
        fail(f"record {resource['service.version']} carries ingest kind "
             f"{resource['diagnostics.ingest_kind']!r}, not hosted-server")
    if resource["deployment.environment"] != "production":
        fail("record environment is not production")
    if resource["peppy.replica"] not in ("replica-a", "replica-b"):
        fail(f"record replica is not an approved identity: {resource['peppy.replica']!r}")
    if set(attrs) != {"event.name"}:
        fail(f"record attributes are not exactly event.name: {sorted(attrs)}")
    if rec.get("body", {}).get("stringValue", "") != "":
        fail("record body is not empty")
    if record["scope_name"] != "peppy.server_logs" or record["scope_attrs"]:
        fail("instrumentation scope was not normalized")
    if record["resource_schema"] or record["scope_schema"]:
        fail("schema URL of the resource or scope was not cleared")
    if rec.get("eventName", ""):
        fail("the log record's eventName field was not cleared")
    if rec.get("traceId", "") not in ZERO_TRACE or rec.get("spanId", "") not in ZERO_SPAN:
        fail("record carries a non-zero trace or span identifier")
    want_text, want_number = ("INFO", 9) if attrs["event.name"] == "service.started" else ("WARN", 13)
    if rec.get("severityText") != want_text or int(rec.get("severityNumber", 0)) != want_number:
        fail(f"{attrs['event.name']} has severity {rec.get('severityText')}/{rec.get('severityNumber')}, "
             f"expected {want_text}/{want_number}")


def check_sink(sink_path, expect_path):
    with open(sink_path, encoding="utf-8") as handle:
        raw = handle.read()
    with open(expect_path, encoding="utf-8") as handle:
        expect = json.load(handle)

    if CANARY in raw:
        fail("canary text reached the stand-in collector")

    records = load_records(raw)
    for record in records:
        check_record(record)

    want = collections.Counter()
    by_version = {}
    for item in expect["approved"]:
        by_version[item["version"]] = item
        for replica in item["replicas"]:
            want[(item["version"], replica)] += 1

    got = collections.Counter()
    for record in records:
        version = record["resource"]["service.version"]
        if version not in by_version:
            fail(f"unexpected record reached the collector (version {version[:40]})")
        item = by_version[version]
        got[(version, record["resource"]["peppy.replica"])] += 1
        if (record["resource"]["service.name"], record["resource"]["peppy.slot"]) != (item["service"], item["slot"]):
            fail(f"{item['name']}: service or slot does not match its approved record")
        if record["attrs"]["event.name"] != item["event"]:
            fail(f"{item['name']}: event.name is {record['attrs']['event.name']!r}")

    for item in expect["rejected"]:
        if item["version"] in raw:
            fail(f"rejected record {item['name']} reached the collector")

    if got != want:
        missing = want - got
        extra = got - want
        fail("delivered records differ from the approved set: "
             f"missing {[(by_version[v]['name'], r) for v, r in missing]}, "
             f"duplicated or extra {[(by_version[v]['name'], r) for v, r in extra]}")

    print(f"approved records verified: {sum(got.values())} (replica-attributed), "
          f"rejected cases absent: {len(expect['rejected'])}, canaries: 0")


def check_metrics(path):
    with open(path, encoding="utf-8") as handle:
        text = handle.read()
    if CANARY in text:
        fail("canary text appears in edge metrics")
    drops = [line for line in text.splitlines()
             if line and not line.startswith("#") and "filter" in line and "log" in line]
    dropped = 0.0
    for line in drops:
        if "refused" in line or "filtered" in line or "dropped" in line:
            dropped += float(line.rsplit(" ", 1)[1])
    if dropped <= 0:
        fail("no filter drop counter is non-zero; rejected records were not counted")
    print(f"edge drop counters: {dropped:g} log records counted as filtered, no canary in metrics")


def check_canaries(paths):
    for path in paths:
        with open(path, encoding="utf-8", errors="replace") as handle:
            if CANARY in handle.read():
                fail(f"canary text found in {path}")
    print(f"canary check: none in {len(paths)} storage surfaces")


def main(argv):
    if len(argv) >= 4 and argv[1] == "sink":
        check_sink(argv[2], argv[3])
    elif len(argv) == 3 and argv[1] == "metrics":
        check_metrics(argv[2])
    elif len(argv) >= 3 and argv[1] == "canaries":
        check_canaries(argv[2:])
    else:
        print(__doc__, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
