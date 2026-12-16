#!/usr/bin/env python3
"""Generate synthetic OTLP/JSON batches for the private APM runtime tests."""

import copy
import json
import sys
import time
from pathlib import Path

CANARY = "CANARY-apm-private"
REVISION = "a" * 40
INVALID_TIME_BASE = 1730000000000000000


def attribute(key, value):
    return {"key": key, "value": {"stringValue": value}}


def resource(service):
    return {"attributes": [
        attribute("service.name", service),
        attribute("peppy.slot", "singleton" if service == "hosted-mcp" else "blue"),
        attribute("service.version", REVISION),
        attribute("deployment.environment", "production"),
        attribute("forbidden.resource", CANARY),
    ]}


def traces(service):
    now = time.time_ns()
    span = {
        "traceId": "0123456789abcdef0123456789abcdef",
        "spanId": "0123456789abcdef",
        "name": "http_api",
        "kind": 2,
        "startTimeUnixNano": str(now),
        "endTimeUnixNano": str(now + 1000000),
        "attributes": [attribute("outcome", "ok"), attribute("forbidden.span", CANARY)],
        "traceState": CANARY,
        "events": [{"timeUnixNano": str(now), "name": CANARY,
                    "attributes": [attribute("forbidden.event", CANARY)]}],
        "links": [{"traceId": "fedcba9876543210fedcba9876543210",
                   "spanId": "fedcba9876543210", "traceState": CANARY,
                   "attributes": [attribute("forbidden.link", CANARY)]}],
        "status": {"message": CANARY, "code": 1},
    }
    return {"resourceSpans": [{"resource": resource(service), "scopeSpans": [{
        "scope": {"name": "peppy-apm", "attributes": [attribute("forbidden.scope", CANARY)]},
        "spans": [span],
    }]}]}


def metrics(service):
    point = {
        "attributes": [attribute("operation", "http_api"), attribute("outcome", "ok"),
                       attribute("forbidden.point", CANARY)],
        "timeUnixNano": str(time.time_ns()),
        "asInt": "1",
        "exemplars": [{"timeUnixNano": str(time.time_ns()), "asInt": "1",
                       "filteredAttributes": [attribute("forbidden.exemplar", CANARY)],
                       "traceId": "0123456789abcdef0123456789abcdef",
                       "spanId": "0123456789abcdef"}],
    }
    return {"resourceMetrics": [{"resource": resource(service), "scopeMetrics": [{
        "scope": {"name": "peppy-apm", "attributes": [attribute("forbidden.scope", CANARY)]},
        "metrics": [{"name": "peppy_operations_total", "description": CANARY, "unit": "1",
                     "sum": {"dataPoints": [point], "aggregationTemporality": 2,
                             "isMonotonic": True}}],
    }]}]}


def numeric_cases(payload, output):
    metrics_list = payload["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
    counter, histogram, release = metrics_list
    gauge = {"name": "peppy_connections", "unit": "1", "gauge": {
        "dataPoints": [{"timeUnixNano": "1", "asInt": "1"}]}}
    cases = []

    def number_case(name, metric, kind, value):
        candidate = copy.deepcopy(metric)
        point = candidate[kind]["dataPoints"][0]
        point.pop("asInt", None)
        point["asDouble" if isinstance(value, float) or value in ("NaN", "Infinity") else "asInt"] = value
        cases.append((name, candidate))

    for name, value in (("negative", "-1"), ("fraction", 1.5),
                        ("nan", "NaN"), ("infinity", "Infinity")):
        number_case(f"counter-{name}", counter, "sum", value)
        number_case(f"gauge-{name}", gauge, "gauge", value)
    number_case("release-zero", release, "gauge", "0")
    number_case("release-two", release, "gauge", "2")
    for name, field, value in (
        ("hist-negative-sum", "sum", -1.0),
        ("hist-nan-sum", "sum", "NaN"),
        ("hist-infinite-sum", "sum", "Infinity"),
        ("hist-short-buckets", "bucketCounts", ["0"] * 8),
        ("hist-long-buckets", "bucketCounts", ["0"] * 10),
    ):
        candidate = copy.deepcopy(histogram)
        candidate["histogram"]["dataPoints"][0][field] = value
        cases.append((name, candidate))

    markers = {}
    for index, (name, metric) in enumerate(cases, 1):
        candidate = copy.deepcopy(payload)
        scope = candidate["resourceMetrics"][0]["scopeMetrics"][0]
        scope["metrics"] = [metric]
        kind = next(key for key in ("sum", "gauge", "histogram") if key in metric)
        marker = str(INVALID_TIME_BASE + index)
        metric[kind]["dataPoints"][0]["timeUnixNano"] = marker
        markers[name] = marker
        (output / f"invalid-{name}.json").write_text(json.dumps(candidate), encoding="utf-8")
    (output / "invalid-markers.json").write_text(json.dumps(markers), encoding="utf-8")
    barrier = copy.deepcopy(payload)
    scope = barrier["resourceMetrics"][0]["scopeMetrics"][0]
    scope["metrics"] = [scope["metrics"][0]]
    scope["metrics"][0]["sum"]["dataPoints"] = [scope["metrics"][0]["sum"]["dataPoints"][0]]
    scope["metrics"][0]["sum"]["dataPoints"][0]["timeUnixNano"] = str(INVALID_TIME_BASE + 999)
    (output / "numeric-barrier.json").write_text(json.dumps(barrier), encoding="utf-8")


def main():
    output = Path(sys.argv[1])
    output.mkdir(parents=True, exist_ok=True)
    for service in ("hosted", "relay", "hosted-mcp"):
        for signal, create in (("traces", traces), ("metrics", metrics)):
            payload = create(service)
            hostile = json.loads(json.dumps(payload))
            (output / f"{service}-{signal}.json").write_text(
                json.dumps(payload), encoding="utf-8"
            )
            group = payload["resourceSpans" if signal == "traces" else "resourceMetrics"][0]
            group["resource"]["attributes"].pop()
            scope = group["scopeSpans" if signal == "traces" else "scopeMetrics"][0]
            scope["scope"].pop("attributes")
            if signal == "traces":
                span = scope["spans"][0]
                span["attributes"].pop()
                for key in ("traceState", "events", "links", "status"):
                    span.pop(key)
                begin = copy.deepcopy(span)
                begin["name"], begin["kind"], begin["spanId"] = "db_begin", 1, "123456789abcdef0"
                scope["spans"].append(begin)
            else:
                metric = scope["metrics"][0]
                metric.pop("description")
                point = metric["sum"]["dataPoints"][0]
                point["attributes"].pop()
                point.pop("exemplars")
                begin = copy.deepcopy(point)
                begin["attributes"][0] = attribute("operation", "db_begin")
                metric["sum"]["dataPoints"].append(begin)
                scope["metrics"].extend([
                    {"name": "peppy_duration_seconds", "unit": "s",
                     "histogram": {"aggregationTemporality": 2, "dataPoints": [{
                         "attributes": [attribute("operation", "http_api")],
                         "timeUnixNano": point["timeUnixNano"], "count": "1", "sum": 0.02,
                         "bucketCounts": ["0", "0", "1", "0", "0", "0", "0", "0", "0"],
                         "explicitBounds": [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 1, 5],
                     }]}},
                    {"name": "peppy_release_info", "unit": "1",
                     "gauge": {"dataPoints": [{**point, "attributes": [attribute("revision", REVISION)]}]}},
                ])
            (output / f"{service}-{signal}-clean.json").write_text(
                json.dumps(payload), encoding="utf-8"
            )
            if service == "hosted" and signal == "metrics":
                numeric_cases(payload, output)
            group_key = "resourceSpans" if signal == "traces" else "resourceMetrics"
            scope_key = "scopeSpans" if signal == "traces" else "scopeMetrics"
            variants = [("resource", ("resource", "attributes")),
                        ("scope", (scope_key, 0, "scope", "attributes"))]
            if signal == "traces":
                for field in ("attributes", "traceState", "events", "links", "status"):
                    variants.append((field, (scope_key, 0, "spans", 0, field)))
            else:
                for field in ("description",):
                    variants.append((field, (scope_key, 0, "metrics", 0, field)))
                for field in ("attributes", "exemplars"):
                    variants.append((field, (scope_key, 0, "metrics", 0, "sum", "dataPoints", 0, field)))
            for name, path in variants:
                variant = json.loads(json.dumps(payload))
                target = variant[group_key][0]
                source = hostile[group_key][0]
                for key in path[:-1]:
                    target, source = target[key], source[key]
                target[path[-1]] = source[path[-1]]
                (output / f"{service}-{signal}-forbidden-{name}.json").write_text(
                    json.dumps(variant), encoding="utf-8"
                )


if __name__ == "__main__":
    main()
