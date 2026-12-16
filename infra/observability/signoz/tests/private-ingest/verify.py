#!/usr/bin/env python3
"""Checks the private ingest suite's output.

Usage:
  verify.py sink SINK_LOG EXPECT_JSON          log records that reached the stand-in SigNoz collector
  verify.py sink-metrics SINK_LOG EXPECT_JSON  metric datapoints that reached it, exactly
                                               (each must arrive on the metrics port 4327)
  verify.py metrics EDGE_METRICS_TXT           edge filter drop counters, and no canary
  verify.py canaries FILE...                   no canary text in any storage surface
"""
import collections
import json
import sys

CANARY = "CANARY"
RESOURCE_KEYS = {"service.name", "service.version", "deployment.environment", "peppy.slot",
                 "peppy.replica", "diagnostics.ingest_kind"}
ZERO_TRACE = {"", "0" * 32}
ZERO_SPAN = {"", "0" * 16}
# The stand-in tags every record with the receiver port it arrived on (see write_sink_config).
PORT_KEY = "stand_in.receiver_port"
LOG_PORT = "4317"
METRIC_PORT = "4327"
METRIC_TYPES = ("sum", "gauge", "histogram", "summary", "exponentialHistogram")


def fail(message):
    print("FAIL: " + message)
    raise SystemExit(1)


def value_of(any_value):
    return next(iter(any_value.values())) if any_value else None


def read(path):
    with open(path, encoding="utf-8", errors="replace") as handle:
        return handle.read()


def json_lines(text):
    for line in text.splitlines():
        if line.startswith("{"):
            yield json.loads(line)


def load_records(text):
    records = []
    for payload in json_lines(text):
        for resource_log in payload.get("resourceLogs", []):
            resource = {a["key"]: value_of(a["value"])
                        for a in resource_log.get("resource", {}).get("attributes", [])}
            port = resource.pop(PORT_KEY, None)
            for scope_log in resource_log.get("scopeLogs", []):
                scope = scope_log.get("scope", {})
                for rec in scope_log.get("logRecords", []):
                    records.append({
                        "resource": resource,
                        "port": port,
                        "resource_schema": resource_log.get("schemaUrl", ""),
                        "scope_name": scope.get("name"),
                        "scope_schema": scope_log.get("schemaUrl", ""),
                        "scope_attrs": scope.get("attributes", []),
                        "rec": rec,
                        "attrs": {a["key"]: value_of(a["value"]) for a in rec.get("attributes", [])},
                    })
    return records


def metric_datapoints(text):
    """Every datapoint of every metric type, so a histogram or summary that slips through is seen."""
    points = []
    for payload in json_lines(text):
        for resource_metrics in payload.get("resourceMetrics", []):
            resource = {a["key"]: value_of(a["value"])
                        for a in resource_metrics.get("resource", {}).get("attributes", [])}
            port = resource.pop(PORT_KEY, None)
            for scope_metrics in resource_metrics.get("scopeMetrics", []):
                for metric in scope_metrics.get("metrics", []):
                    kind = next((k for k in METRIC_TYPES if k in metric), "unknown")
                    body = metric.get(kind) or {}
                    for dp in body.get("dataPoints", []):
                        value = dp.get("asDouble", dp.get("asInt")) if kind in ("sum", "gauge") else None
                        points.append({
                            "metric": metric.get("name"),
                            "type": kind,
                            "description": metric.get("description", ""),
                            "port": port,
                            "value": float(value) if value is not None else None,
                            "attributes": {a["key"]: value_of(a["value"])
                                           for a in dp.get("attributes", [])},
                            "resource": resource,
                        })
    return points


def check_record(record):
    resource, rec, attrs = record["resource"], record["rec"], record["attrs"]
    if record["port"] != LOG_PORT:
        fail(f"log record arrived on port {record['port']!r}, expected the logs port {LOG_PORT}")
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
    raw = read(sink_path)
    expect = json.loads(read(expect_path))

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


def freeze(datapoint):
    return (datapoint["metric"], datapoint["type"], datapoint["value"],
            tuple(sorted(datapoint["attributes"].items())),
            tuple(sorted(datapoint["resource"].items())))


def check_sink_metrics(sink_path, expect_path):
    raw = read(sink_path)
    if CANARY in raw:
        fail("canary text reached the stand-in collector through metrics")
    stored = metric_datapoints(raw)
    for datapoint in stored:
        if datapoint["port"] != METRIC_PORT:
            fail(f"metric {datapoint['metric']} arrived on port {datapoint['port']!r}, "
                 f"expected the metrics port {METRIC_PORT}")
        if datapoint["description"]:
            fail(f"metric {datapoint['metric']} kept a description; the sanitizer must blank it")
    want = collections.Counter(freeze(d) for d in json.loads(read(expect_path))["datapoints"])
    got = collections.Counter(freeze(d) for d in stored)
    if got != want:
        fail("delivered datapoints differ from the approved set: "
             f"missing {list((want - got).elements())}, extra {list((got - want).elements())}")
    print(f"approved metric datapoints verified: {sum(got.values())} (exact resource and attributes), "
          "dropped metric cases absent, canaries: 0")


def drop_totals(text):
    """Sums the filter processor's drop counters for log records and metric records."""
    logs = metrics = 0.0
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        name = line.split("{", 1)[0].split(" ", 1)[0]
        if "processor_filter" not in name or not name.endswith("_filtered"):
            continue
        value = float(line.rsplit(" ", 1)[1])
        if "log" in name:
            logs += value
        elif "metric" in name or "datapoint" in name:
            metrics += value
    return logs, metrics


def check_metrics(path):
    text = read(path)
    if CANARY in text:
        fail("canary text appears in edge metrics")
    logs, metric_drops = drop_totals(text)
    if logs <= 0:
        fail("no log filter drop counter is non-zero; rejected log records were not counted")
    if metric_drops <= 0:
        fail("no metric filter drop counter is non-zero; rejected metric records were not counted")
    print(f"edge drop counters: {logs:g} log records and {metric_drops:g} metric records counted as "
          "filtered, no canary in metrics")


def check_canaries(paths):
    for path in paths:
        if CANARY in read(path):
            fail(f"canary text found in {path}")
    print(f"canary check: none in {len(paths)} storage surfaces")


def main(argv):
    if len(argv) == 4 and argv[1] == "sink":
        check_sink(argv[2], argv[3])
    elif len(argv) == 4 and argv[1] == "sink-metrics":
        check_sink_metrics(argv[2], argv[3])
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
