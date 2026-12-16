#!/usr/bin/env python3
"""Validate the pinned collector's JSON file-exporter output."""

import json
import sys
from pathlib import Path


def attributes(items):
    return {item["key"]: next(iter(item["value"].values())) for item in items}


def check(path, markers_path):
    text = Path(path).read_text(encoding="utf-8")
    if "CANARY" in text:
        raise ValueError("privacy canary reached the sink")
    markers = json.loads(Path(markers_path).read_text(encoding="utf-8"))
    if "1730000000000000999" not in text:
        raise ValueError("numeric test barrier did not reach the sink")
    leaked = [name for name, marker in markers.items() if marker in text]
    if leaked:
        raise ValueError(f"invalid numeric datapoints reached sink: {leaked}")
    seen = set()
    metrics_seen = set()
    logs_seen = False
    begin_signals = set()
    for line in text.splitlines():
        if not line.startswith("{"):
            continue
        batch = json.loads(line)
        for group in batch.get("resourceLogs", []):
            resource = attributes(group.get("resource", {}).get("attributes", []))
            if resource.get("diagnostics.ingest_kind") == "hosted-server":
                logs_seen = logs_seen or any(
                    scope.get("logRecords") for scope in group.get("scopeLogs", [])
                )
        for signal, resource_key, scope_key, item_key in (
            ("traces", "resourceSpans", "scopeSpans", "spans"),
            ("metrics", "resourceMetrics", "scopeMetrics", "metrics"),
        ):
            for group in batch.get(resource_key, []):
                resource = attributes(group.get("resource", {}).get("attributes", []))
                if resource.get("diagnostics.ingest_kind") != "hosted-apm":
                    raise ValueError("missing APM ingest marker")
                replica = resource.get("peppy.replica")
                if replica not in ("replica-a", "replica-b"):
                    raise ValueError("missing replica marker")
                if signal == "metrics" and "service.version" in resource:
                    raise ValueError("revision leaked into metric resource")
                for scope in group.get(scope_key, []):
                    if scope.get("scope", {}).get("name") != "peppy-apm":
                        raise ValueError("unexpected scope")
                    if scope.get(item_key):
                        seen.add((signal, replica, resource.get("service.name")))
                    if any(span.get("name") == "db_begin" for span in scope.get("spans", [])):
                        begin_signals.add("traces")
                    for metric in scope.get("metrics", []):
                        kind = next(key for key in ("sum", "gauge", "histogram") if key in metric)
                        for point in metric[kind]["dataPoints"]:
                            labels = attributes(point.get("attributes", []))
                            if labels.get("operation") == "db_begin":
                                begin_signals.add("metrics")
                            expected_labels = {"apm_source": "hosted-apm", "replica": replica,
                                               "service": resource["service.name"], "slot": resource["peppy.slot"]}
                            if not expected_labels.items() <= labels.items():
                                raise ValueError("missing trusted dashboard labels")
                            metrics_seen.add(metric["name"])
    if not {"peppy_operations_total", "peppy_duration_seconds", "peppy_release_info"} <= metrics_seen:
        raise ValueError(f"missing counter, histogram or release info: {sorted(metrics_seen)}")
    expected = {(signal, replica, service) for signal in ("traces", "metrics")
                for replica, service in (("replica-a", "hosted"), ("replica-b", "hosted"),
                                         ("replica-a", "relay"), ("replica-a", "hosted-mcp"))}
    if not expected.issubset(seen):
        raise ValueError(f"missing positive deliveries: {sorted(expected - seen)}")
    if not logs_seen:
        raise ValueError("missing existing server-log delivery")
    if begin_signals != {"traces", "metrics"}:
        raise ValueError(f"db_begin missing from signals: {sorted(begin_signals)}")
    print("positive APM deliveries and privacy markers verified")


if __name__ == "__main__":
    try:
        check(sys.argv[1], sys.argv[2])
    except (ValueError, OSError, json.JSONDecodeError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        sys.exit(1)
