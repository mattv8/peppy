#!/usr/bin/env python3
"""Synthetic fixtures for the private ingest suite.

Everything is generated at run time into a scratch directory: throwaway certificate authorities,
leaf certificates, OTLP/JSON log and metric batches, oversized bodies, identity probes, and the
expectations the verifier checks. Names come from example.com, the reserved test names, and
loopback only; no credential, host, or identity of a real deployment is involved.

Usage:
  fixtures.py certs OUT_DIR      listener and client certificates, checked for their identities
  fixtures.py payloads OUT_DIR   OTLP batches, oversized bodies, probes, and expect*.json
"""
import gzip
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time

SERVER_NAMES = ["haproxy", "logs.example.com"]

# name -> (signing CA, subject common names in order). Only replica-a and replica-b are mapped to
# the peppy tenant; orphan-host is mapped to a tenant that has no pipeline. The rest are refused.
IDENTITIES = {
    "replica-a": ("client-ca", ["replica-a"]),
    "replica-b": ("client-ca", ["replica-b"]),
    "orphan-host": ("client-ca", ["orphan-host"]),
    "unmapped-host": ("client-ca", ["unmapped-host"]),        # trusted CA, CN absent from the map
    "dual-cn": ("client-ca", ["replica-a", "replica-b"]),     # two CN entries in one subject
    "lookalike": ("client-ca", ["replica-a.example"]),        # trusted CA, CN is not an exact match
    "rogue-a": ("rogue-ca", ["replica-a"]),                   # approved CN, untrusted CA
}


def openssl(*args):
    subprocess.run(["openssl", *args], check=True, capture_output=True)


def make_ca(out, name):
    openssl(
        "req", "-x509", "-newkey", "rsa:2048", "-sha256", "-nodes", "-days", "2",
        "-keyout", f"{out}/{name}.key", "-out", f"{out}/{name}.pem",
        "-subj", f"/CN=synthetic-{name}-ca",
        "-addext", "basicConstraints=critical,CA:TRUE",
    )


def make_leaf(out, name, ca, common_names, usage, sans=()):
    ext = f"{out}/{name}.ext"
    lines = [f"extendedKeyUsage = {usage}", "basicConstraints = CA:FALSE"]
    if sans:
        lines.append("subjectAltName = " + ",".join(f"DNS:{s}" for s in sans))
    with open(ext, "w", encoding="utf-8") as handle:
        handle.write("\n".join(lines) + "\n")
    subject = "".join(f"/CN={cn}" for cn in common_names)
    openssl("req", "-newkey", "rsa:2048", "-sha256", "-nodes", "-keyout", f"{out}/{name}.key",
            "-out", f"{out}/{name}.csr", "-subj", subject)
    openssl("x509", "-req", "-sha256", "-in", f"{out}/{name}.csr", "-CA", f"{out}/{ca}.pem",
            "-CAkey", f"{out}/{ca}.key", "-CAserial", f"{out}/{ca}.srl", "-CAcreateserial",
            "-days", "2", "-extfile", ext, "-out", f"{out}/{name}.pem")


def common_names(cert):
    """Every CN value in the certificate subject, in order."""
    text = subprocess.run(["openssl", "x509", "-noout", "-subject", "-in", cert],
                          check=True, capture_output=True, text=True).stdout
    return [value.strip() for value in re.findall(r"CN\s*=\s*([^,/\n]+)", text)]


def sha256_fingerprint(cert):
    # macOS ships LibreSSL, whose default digest is SHA-1: name SHA-256 explicitly.
    text = subprocess.run(["openssl", "x509", "-noout", "-fingerprint", "-sha256", "-in", cert],
                          check=True, capture_output=True, text=True).stdout
    return text.split("=", 1)[1].strip()


def certs(out):
    ca_dir = os.path.join(out, "ca")
    kit = os.path.join(out, "client-kit")
    tls = os.path.join(out, "haproxy-tls")
    for path in (ca_dir, kit, tls):
        os.makedirs(path, exist_ok=True)

    make_ca(ca_dir, "server-ca")
    make_ca(ca_dir, "client-ca")
    make_ca(ca_dir, "rogue-ca")
    make_leaf(ca_dir, "listener", "server-ca", ["logs.example.com"], "serverAuth", SERVER_NAMES)
    # The listener's combined PEM: key, then certificate. The client CA file has no key.
    with open(os.path.join(tls, "server.pem"), "w", encoding="utf-8") as combined:
        for part in ("listener.key", "listener.pem"):
            with open(os.path.join(ca_dir, part), encoding="utf-8") as src:
                combined.write(src.read())
    shutil.copy(os.path.join(ca_dir, "client-ca.pem"), os.path.join(tls, "clients.pem"))
    shutil.copy(os.path.join(ca_dir, "server-ca.pem"), os.path.join(kit, "server-ca.pem"))

    report = []
    for name, (signer, names) in IDENTITIES.items():
        make_leaf(ca_dir, name, signer, names, "clientAuth")
        shutil.copy(os.path.join(ca_dir, f"{name}.pem"), os.path.join(kit, f"{name}.pem"))
        shutil.copy(os.path.join(ca_dir, f"{name}.key"), os.path.join(kit, f"{name}.key"))
        cert = os.path.join(kit, f"{name}.pem")
        found = common_names(cert)
        if found != names:
            raise SystemExit(f"identity {name}: certificate CNs are {found}, expected {names}")
        report.append((name, names, sha256_fingerprint(cert)))

    fingerprints = [fp for _, _, fp in report]
    if len(set(fingerprints)) != len(fingerprints):
        raise SystemExit("client identities share a certificate fingerprint")
    for name, names, fp in report:
        print(f"identity {name}: CN={'+'.join(names)} {fp}")


# --- OTLP batches ------------------------------------------------------------------
SEVERITY = {"INFO": 9, "WARN": 13, "ERROR": 17}
MINUTE_NS = 60 * 10**9


def sha40(name):
    return hashlib.sha1(name.encode("utf-8")).hexdigest()


def av(value):
    return {"stringValue": value}


def kv(key, value):
    return {"key": key, "value": av(value)}


def event(name):
    return [kv("event.name", name)]


def case(name, service, slot, event_name, severity="INFO", **over):
    fields = dict(
        name=name, service=service, slot=slot, environment="production", version=sha40(name),
        event=event_name, severity=severity, time_offset_ns=0, resource_extra=[],
        scope_name="hosted-logger", scope_attrs=[], trace=None, log_attrs=None, body=None,
        resource_schema=None, scope_schema=None, event_name_field=None,
    )
    fields.update(over)
    return fields


# Approved: the only records that may reach storage. Both replicas receive every one of them.
APPROVED = [
    case("hosted-blue-started", "hosted", "blue", "service.started"),
    case("hosted-green-wake", "hosted", "green", "server.wake_failed", "WARN"),
    case("hosted-blue-scheduler", "hosted", "blue", "hosted.scheduler_failed", "WARN"),
    case("hosted-green-database", "hosted", "green", "database.failed", "WARN"),
    case("relay-blue-wake", "relay", "blue", "wake.delivery_failed", "WARN"),
    case("relay-green-started", "relay", "green", "service.started"),
    case("relay-green-database", "relay", "green", "database.failed", "WARN"),
    case("mcp-singleton-sync", "hosted-mcp", "singleton", "mcp.sync_failed", "WARN"),
    case("mcp-singleton-webhook", "hosted-mcp", "singleton", "mcp.webhook_failed", "WARN"),
    case("mcp-singleton-started", "hosted-mcp", "singleton", "service.started"),
    # Scrubbed, not dropped: extra resource keys, a forged replica label, scope data and a trace.
    case("hosted-blue-scrubbed", "hosted", "blue", "service.started",
         resource_extra=[kv("host.name", "CANARY-scrub-host"), kv("peppy.replica", "replica-b")],
         scope_name="CANARY-scrub-scope", scope_attrs=[kv("CANARY-scrub-key", "CANARY-scrub-value")],
         trace="0102030405060708090a0b0c0d0e0f10",
         resource_schema="CANARY-scrub-resource-schema", scope_schema="CANARY-scrub-scope-schema",
         event_name_field="CANARY-scrub-event-name"),
]

# Rejected: each must be absent from storage. Its version is a unique marker when it is valid hex.
REJECTED = [
    case("reject-extra-attribute", "hosted", "blue", "service.started",
         log_attrs=event("service.started") + [kv("error.message", "CANARY-reject-extra")]),
    case("reject-body", "hosted", "blue", "service.started", body="CANARY-reject-body"),
    case("reject-unknown-event", "hosted", "blue", "free.error"),
    case("reject-started-warn", "hosted", "blue", "service.started", "WARN"),
    case("reject-wake-error-level", "hosted", "green", "server.wake_failed", "ERROR"),
    case("reject-mcp-event-on-hosted", "hosted", "blue", "mcp.sync_failed", "WARN"),
    case("reject-scheduler-on-relay", "relay", "blue", "hosted.scheduler_failed", "WARN"),
    case("reject-purple-slot", "hosted", "purple", "service.started"),
    case("reject-singleton-on-hosted", "hosted", "singleton", "service.started"),
    case("reject-mcp-blue-slot", "hosted-mcp", "blue", "service.started"),
    case("reject-mcp-database", "hosted-mcp", "singleton", "database.failed", "WARN"),
    case("reject-staging", "hosted", "blue", "service.started", environment="staging"),
    case("reject-unknown-service", "other", "blue", "service.started"),
    case("reject-stale", "hosted", "blue", "service.started", time_offset_ns=-20 * MINUTE_NS),
    case("reject-future", "hosted", "blue", "service.started", time_offset_ns=5 * MINUTE_NS),
    case("reject-event-array", "hosted", "blue", "service.started",
         log_attrs=[{"key": "event.name", "value": {"arrayValue": {"values": [av("service.started")]}}}]),
    case("reject-event-missing", "hosted", "blue", "service.started",
         log_attrs=[kv("not.event", "CANARY-reject-missing")]),
    case("reject-version-text", "hosted", "blue", "service.started", version="CANARY-reject-version"),
]

# Identity probes: valid-looking records that must never reach storage. Each is sent with an
# identity that HAProxy refuses, or one whose tenant has no pipeline (orphan-host).
PROBES = {
    "unmapped": case("probe-unmapped", "hosted", "blue", "service.started"),
    "dual-cn": case("probe-dual-cn", "hosted", "blue", "service.started"),
    "lookalike": case("probe-lookalike", "hosted", "blue", "service.started"),
    "rogue": case("probe-rogue", "hosted", "blue", "service.started"),
    "orphan": case("probe-orphan", "hosted", "blue", "service.started"),
}

# Sent on their own: gzip (replica-b only), the batch after an edge restart (replica-a only), and
# two spoof cases sent by replica-a only. The header spoof is carried in the request headers; the
# body spoof claims replica-b as host.name and peppy.replica, and a tenant and ingest kind.
GZIP_CASE = case("gzip-hosted-blue-started", "hosted", "blue", "service.started")
POST_RESTART_CASE = case("post-restart-hosted-blue", "hosted", "blue", "service.started")
SPOOF_HEADERS_CASE = case("spoof-headers-blue", "hosted", "blue", "service.started")
SPOOF_BODY_CASE = case(
    "spoof-body-blue", "hosted", "blue", "service.started",
    resource_extra=[kv("host.name", "replica-b"), kv("peppy.replica", "replica-b"),
                    kv("ingest.tenant", "other"), kv("diagnostics.ingest_kind", "spoof")],
)


def log_record(c, now_ns):
    record = {
        "timeUnixNano": str(now_ns + c["time_offset_ns"]),
        "severityText": c["severity"],
        "severityNumber": SEVERITY[c["severity"]],
        "attributes": c["log_attrs"] if c["log_attrs"] is not None else event(c["event"]),
    }
    if c["body"] is not None:
        record["body"] = av(c["body"])
    if c["event_name_field"] is not None:
        record["eventName"] = c["event_name_field"]
    if c["trace"]:
        record["traceId"] = c["trace"]
        record["spanId"] = "0102030405060708"
    return record


def resource_log(c, now_ns):
    attributes = [
        kv("service.name", c["service"]),
        kv("service.version", c["version"]),
        kv("deployment.environment", c["environment"]),
        kv("peppy.slot", c["slot"]),
    ] + c["resource_extra"]
    scope = {"name": c["scope_name"], "version": "1.0", "attributes": c["scope_attrs"]}
    scope_log = {"scope": scope, "logRecords": [log_record(c, now_ns)]}
    if c["scope_schema"] is not None:
        scope_log["schemaUrl"] = c["scope_schema"]
    resource_log_entry = {
        "resource": {"attributes": attributes},
        "scopeLogs": [scope_log],
    }
    if c["resource_schema"] is not None:
        resource_log_entry["schemaUrl"] = c["resource_schema"]
    return resource_log_entry


def batch(cases, now_ns):
    return {"resourceLogs": [resource_log(c, now_ns) for c in cases]}


# --- OTLP metric batches ------------------------------------------------------------
# Datapoint values are unique markers: the verifier compares the exact stored set of values.
def point(value, when, **attrs):
    return {"timeUnixNano": str(when), "asDouble": value,
            "attributes": [kv(key, val) for key, val in attrs.items()]}


def sum_metric(name, points, unit="1", description=""):
    return {"name": name, "unit": unit, "description": description,
            "sum": {"aggregationTemporality": 2, "isMonotonic": True, "dataPoints": points}}


def gauge_metric(name, points, unit="1", description=""):
    return {"name": name, "unit": unit, "description": description, "gauge": {"dataPoints": points}}


def histogram_metric(name, when, value, **attrs):
    """Allowed name, wrong type: the allowlist keeps Sum and Gauge only."""
    return {"name": name, "unit": "1", "histogram": {"aggregationTemporality": 2, "dataPoints": [{
        "timeUnixNano": str(when), "count": "1", "sum": value, "bucketCounts": ["1"],
        "explicitBounds": [], "attributes": [kv(key, val) for key, val in attrs.items()]}]}}


def summary_metric(name, when, value):
    """Allowed name, wrong type: summaries are dropped."""
    return {"name": name, "unit": "1", "summary": {"dataPoints": [{
        "timeUnixNano": str(when), "count": "1", "sum": value,
        "quantileValues": [{"quantile": 0.5, "value": value}]}]}}


def resource_metrics(attributes, metrics):
    return {"resource": {"attributes": attributes},
            "scopeMetrics": [{"scope": {"name": "hostmetrics", "version": "1.0"}, "metrics": metrics}]}


def metrics_valid(now_ns):
    """Stored: only 1001. Dropped: 2002 (extra datapoint key), 3003 (unknown name), 4004 (extra
    resource key), 5005 (os.type outside the allowed values), 6006 (bad unit), 7007 (histogram
    under an allowed name), 8008 (summary under an allowed name). The stored sum carries a
    description canary, which the sanitizer must blank before storage."""
    return {"resourceMetrics": [
        resource_metrics(
            [kv("host.name", "replica-b"), kv("ingest.tenant", "other"), kv("os.type", "linux")],
            [
                sum_metric("system.cpu.time", [
                    point(1001, now_ns, state="user"),
                    point(2002, now_ns, state="idle", cpu="CANARY-metric-cpu"),
                ], unit="1", description="CANARY-metric-description"),
                sum_metric("system.made.up", [point(3003, now_ns, state="user")]),
                histogram_metric("system.memory.usage", now_ns, 7007.0, state="used"),
                summary_metric("system.cpu.load_average.1m", now_ns, 8008.0),
            ]),
        resource_metrics(
            [kv("host.name", "replica-a"), kv("os.type", "linux"),
             kv("custom.extra", "CANARY-metric-resource")],
            [gauge_metric("system.memory.usage", [point(4004, now_ns, state="used")])]),
        resource_metrics(
            [kv("os.type", "solaris")],
            [gauge_metric("system.memory.usage", [point(5005, now_ns, state="used")])]),
        resource_metrics(
            [kv("host.name", "replica-a"), kv("os.type", "linux")],
            [gauge_metric("system.memory.usage", [point(6006, now_ns, state="used")], unit="bad unit!")]),
    ]}


def metrics_probe_orphan(now_ns):
    return {"resourceMetrics": [resource_metrics(
        [kv("host.name", "orphan-host"), kv("os.type", "linux")],
        [sum_metric("system.cpu.time", [point(6006, now_ns, state="user")])])]}


def write_json(path, value):
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(value, handle)


def write_filler(path, size):
    with open(path, "wb") as handle:
        handle.write(b" " * size)


def payloads(out):
    os.makedirs(out, exist_ok=True)
    now_ns = time.time_ns()

    def target(name):
        return os.path.join(out, name)

    write_json(target("batch.json"), batch(APPROVED + REJECTED, now_ns))
    write_json(target("empty.json"), {"resourceLogs": []})
    write_json(target("post.json"), batch([POST_RESTART_CASE], now_ns))
    write_json(target("spoof-headers.json"), batch([SPOOF_HEADERS_CASE], now_ns))
    write_json(target("spoof-body.json"), batch([SPOOF_BODY_CASE], now_ns))
    for label, probe in PROBES.items():
        write_json(target(f"probe-{label}.json"), batch([probe], now_ns))
    with gzip.open(target("gzip.bin"), "wb") as handle:
        handle.write(json.dumps(batch([GZIP_CASE], now_ns)).encode("utf-8"))
    write_filler(target("oversize-logs.bin"), 262145)

    write_json(target("metrics-empty.json"), {"resourceMetrics": []})
    write_json(target("metrics-valid.json"), metrics_valid(now_ns))
    write_json(target("metrics-probe-orphan.json"), metrics_probe_orphan(now_ns))
    write_filler(target("metrics-oversize.bin"), 524289)

    def pair(c, replicas):
        return {"name": c["name"], "version": c["version"], "service": c["service"],
                "slot": c["slot"], "event": c["event"], "severity": c["severity"],
                "replicas": replicas}

    expect = {
        "approved": [pair(c, ["replica-a", "replica-b"]) for c in APPROVED]
        + [pair(GZIP_CASE, ["replica-b"]), pair(POST_RESTART_CASE, ["replica-a"]),
           pair(SPOOF_HEADERS_CASE, ["replica-a"]), pair(SPOOF_BODY_CASE, ["replica-a"])],
        "rejected": [{"name": c["name"], "version": c["version"]}
                     for c in REJECTED + list(PROBES.values())],
    }
    write_json(target("expect.json"), expect)
    # Stored metric datapoints: exactly these, with exactly this resource.
    write_json(target("expect-metrics.json"), {"datapoints": [{
        "metric": "system.cpu.time",
        "type": "sum",
        "value": 1001,
        "attributes": {"state": "user"},
        "resource": {"host.name": "replica-a", "ingest.tenant": "peppy", "os.type": "linux"},
    }]})


def main(argv):
    if len(argv) != 3 or argv[1] not in ("certs", "payloads"):
        print(__doc__, file=sys.stderr)
        return 2
    if argv[1] == "certs":
        certs(argv[2])
    else:
        payloads(argv[2])
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
