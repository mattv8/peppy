#!/usr/bin/env python3
"""Synthetic fixtures for the private server-log listener suite.

Everything is generated at run time into a scratch directory: throwaway certificate authorities,
leaf certificates, and OTLP/JSON batches. Names come from example.com and the RFC 5737 ranges
only; no credential, host, or identity of a real deployment is involved.

Usage:
  fixtures.py certs OUT_DIR      listener and client certificates, checked for their identities
  fixtures.py payloads OUT_DIR   OTLP batches, oversized and gzip bodies, and expect.json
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

# name -> (signing CA, certificate common name). Only replica-a and replica-b are approved.
IDENTITIES = {
    "replica-a": ("client-ca", "replica-a"),
    "replica-b": ("client-ca", "replica-b"),
    "replica-c": ("client-ca", "replica-c"),          # trusted CA, CN not approved
    "lookalike": ("client-ca", "replica-a.example"),  # trusted CA, CN is not an exact match
    "rogue-a": ("rogue-ca", "replica-a"),             # approved CN, but an untrusted CA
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


def make_leaf(out, name, ca, cn, usage, sans=()):
    ext = f"{out}/{name}.ext"
    lines = [f"extendedKeyUsage = {usage}", "basicConstraints = CA:FALSE"]
    if sans:
        lines.append("subjectAltName = " + ",".join(f"DNS:{s}" for s in sans))
    with open(ext, "w", encoding="utf-8") as handle:
        handle.write("\n".join(lines) + "\n")
    openssl("req", "-newkey", "rsa:2048", "-sha256", "-nodes", "-keyout", f"{out}/{name}.key",
            "-out", f"{out}/{name}.csr", "-subj", f"/CN={cn}")
    openssl("x509", "-req", "-sha256", "-in", f"{out}/{name}.csr", "-CA", f"{out}/{ca}.pem",
            "-CAkey", f"{out}/{ca}.key", "-CAserial", f"{out}/{ca}.srl", "-CAcreateserial",
            "-days", "2", "-extfile", ext, "-out", f"{out}/{name}.pem")


def common_name(cert):
    text = subprocess.run(["openssl", "x509", "-noout", "-subject", "-in", cert],
                          check=True, capture_output=True, text=True).stdout
    match = re.search(r"CN\s*=\s*([^,/\n]+)", text)
    return match.group(1).strip() if match else ""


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
    make_leaf(ca_dir, "listener", "server-ca", "logs.example.com", "serverAuth", SERVER_NAMES)
    # The listener's combined PEM: key, then certificate. The client CA file has no key.
    with open(os.path.join(tls, "server.pem"), "w", encoding="utf-8") as combined:
        for part in ("listener.key", "listener.pem"):
            with open(os.path.join(ca_dir, part), encoding="utf-8") as src:
                combined.write(src.read())
    shutil.copy(os.path.join(ca_dir, "client-ca.pem"), os.path.join(tls, "clients.pem"))
    shutil.copy(os.path.join(ca_dir, "server-ca.pem"), os.path.join(kit, "server-ca.pem"))

    report = []
    for name, (signer, cn) in IDENTITIES.items():
        make_leaf(ca_dir, name, signer, cn, "clientAuth")
        shutil.copy(os.path.join(ca_dir, f"{name}.pem"), os.path.join(kit, f"{name}.pem"))
        shutil.copy(os.path.join(ca_dir, f"{name}.key"), os.path.join(kit, f"{name}.key"))
        cert = os.path.join(kit, f"{name}.pem")
        if common_name(cert) != cn:
            raise SystemExit(f"identity {name}: certificate CN is not {cn!r}")
        report.append((name, cn, sha256_fingerprint(cert)))

    fingerprints = [fp for _, _, fp in report]
    if len(set(fingerprints)) != len(fingerprints):
        raise SystemExit("client identities share a certificate fingerprint")
    for name, cn, fp in report:
        print(f"identity {name}: CN={cn} {fp}")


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

# Sent on their own: gzip (replica-b only) and the batch after an edge restart (replica-a only).
GZIP_CASE = case("gzip-hosted-blue-started", "hosted", "blue", "service.started")
POST_RESTART_CASE = case("post-restart-hosted-blue", "hosted", "blue", "service.started")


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


def write_json(path, value):
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(value, handle)


def payloads(out):
    os.makedirs(out, exist_ok=True)
    now_ns = time.time_ns()
    write_json(os.path.join(out, "batch.json"), batch(APPROVED + REJECTED, now_ns))
    write_json(os.path.join(out, "empty.json"), {"resourceLogs": []})
    write_json(os.path.join(out, "post.json"), batch([POST_RESTART_CASE], now_ns))
    with gzip.open(os.path.join(out, "gzip.bin"), "wb") as handle:
        handle.write(json.dumps(batch([GZIP_CASE], now_ns)).encode("utf-8"))
    with open(os.path.join(out, "oversize.bin"), "wb") as handle:
        handle.write(b" " * 262145)

    def pair(c, replicas):
        return {"name": c["name"], "version": c["version"], "service": c["service"],
                "slot": c["slot"], "event": c["event"], "severity": c["severity"],
                "replicas": replicas}

    expect = {
        "approved": [pair(c, ["replica-a", "replica-b"]) for c in APPROVED]
        + [pair(GZIP_CASE, ["replica-b"]), pair(POST_RESTART_CASE, ["replica-a"])],
        "rejected": [{"name": c["name"], "version": c["version"]} for c in REJECTED],
    }
    write_json(os.path.join(out, "expect.json"), expect)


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
