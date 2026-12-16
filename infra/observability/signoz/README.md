# Diagnostics ingestion on SigNoz (single LXC)

A self-hostable stack that receives Peppy diagnostics, keeps only allowlisted fields,
and stores them in SigNoz on ClickHouse. It fits a 6 GiB LXC.

```
client ──HTTPS──> reverse proxy (TLS, sets X-Real-IP)
                    │
                    ▼
              HAProxy :8080        Host check, body caps, quotas, path rewrite
                    │
          ┌─────────┴──────────┐
          ▼                    ▼
 otelcol-edge :4318     otelcol-edge :4319
 (OIDC bearer required) (anonymous reports, OTTL firewall)
          │                    │
          └─────────┬──────────┘
                    ▼
         signoz-otel-collector :4317/4318 (internal only)
                    ▼
         ClickHouse + ZooKeeper ◄── SigNoz query/UI (SIGNOZ_UI_BIND_IP, default 127.0.0.1)
```

## Routes

| Public request | Goes to | Notes |
| --- | --- | --- |
| `POST /report/v1/logs` | `otelcol-edge:4319` as `/v1/logs` | No credentials. Global daily (24 h) byte budget. Only allowlisted `peppy.*` keys survive. |
| `POST /v1/logs`, `/v1/traces`, `/v1/metrics` | `otelcol-edge:4318` | Requires `Authorization: Bearer <grant>`. Quota per token digest. |
| `OPTIONS` on the four POST paths | answered by HAProxy | `204` with CORS headers for `CORS_ALLOWED_ORIGIN`. Any other origin, or none, gets `403`. |
| anything else | 404 | |

HAProxy also enforces:

- Host must equal `DIAGNOSTICS_HOST`, otherwise `421`.
- Any `Transfer-Encoding` is refused with `411`. A POST without `Content-Length` also gets `411`.
- `Content-Length` over 1,572,864 bytes (1.5 MiB) gets `413`.
- Malformed or negative `Content-Length` gets `400`, and so do conflicting repeated `Content-Length` headers. HAProxy's HTTP/1 parser rejects them before routing. Identical duplicate `Content-Length` headers are collapsed by that parser into one value: they are accepted and counted once, as RFC 9112 allows, and are quota-charged normally.
- Authenticated routes need exactly one `Authorization: Bearer` header with a well-formed grant, otherwise `401`.
- Byte budgets are prospective 24-hour reservations. HAProxy's `gpc_rate(1,86400s)` estimates the bytes reserved in the last 24 hours from two buckets, with the previous bucket's weight decaying linearly over 86,400 seconds. It is a bounded estimate with O(1) memory per key, not an exact per-request log. A request's `Content-Length` is reserved when the request is admitted, before it is forwarded. Admission runs on one thread (`nbthread 1`), so the check and reservation are atomic. A `429` reserves nothing. The projected total must stay within the cap:
  - authenticated routes: 128 MiB per grant digest per day, plus 120 requests per minute;
  - anonymous reports: 64 MiB globally per day, plus 300 requests per minute.
- `Forwarded`, `X-Forwarded-For`, `X-Real-IP`, `CF-Connecting-IP`, `True-Client-IP`, `X-Client-IP`, `X-Forwarded-Host`, `X-Forwarded-Proto`, and `Cookie` are stripped from every request. The report backend also strips `Authorization`.
- `X-Real-IP` is trusted only from `EDGE_PROXY_CIDR`, only when present exactly once, and only when it is a complete IPv4 address, IPv6 address, or IPv4-mapped IPv6 address (`1.2.3.4junk`, ports, CIDR suffixes, and brackets are ignored). It is removed before any backend sees it.
- CORS: only `CORS_ALLOWED_ORIGIN` (exact match) may call the endpoints from a browser. Preflights get `204`. POST answers for that origin carry `Access-Control-Allow-Origin` and `Vary: Origin`, including HAProxy's own `401`, `411`, `413`, and `429` answers. A `421` does not.

The collectors cap decompressed bodies at 4 MiB (`max_request_body_size: 4194304`), which bounds gzip bombs.

The report firewall in `otelcol-edge.yaml` never truncates. A value outside the contract is either replaced by a fixed marker and redacted, or the whole record is dropped:

- Only the `peppy.*` keys in the allowlist survive. Map and array contents are never exported. A record with any bool, double, or bytes attribute is dropped. Dynamic `peppy.field.*` integers pass through as numbers.
- `peppy.report_id` must match the namespace's format. For `service.namespace=peppy` that is `PEPPY-` plus 8 characters from the unambiguous set.
- `peppy.category` must be one of the known categories for the `peppy` namespace.
- Values are identifier tokens (`[A-Za-z0-9_.:/-]`, at most 64 characters). Fixed-name integers are kept.
- The body, instrumentation scope, severity, and trace IDs are cleared. Resource attributes are reduced to four low-cardinality keys.

## Files

| File | Purpose |
| --- | --- |
| `docker-compose.yml` | The six long-running services and two one-shot schema migrators. Long-running memory limits total 5.4 GiB. |
| `.env.example` | Every variable with a documentation-only placeholder. Copy to `.env`. |
| `haproxy.cfg.template` | Front door. Rendered outside the checkout to `HAPROXY_CFG_PATH` before deploy. |
| `otelcol-edge.yaml` | Edge collector: OIDC receiver, anonymous report receiver, OTTL firewall. |
| `otelcol-signoz.yaml` | Internal collector that writes to ClickHouse. |
| `clickhouse-lxc-limits.xml` | Server memory cap (3 GiB), caches, 3-day TTL on system logs. |
| `clickhouse-users-limits.xml` | Per-query memory cap (1 GiB) and external group-by spill (512 MiB). |
| `clickhouse-cluster.xml` | ZooKeeper and single-node cluster definition. |
| `docker-compose.private-ingest.yml`, `haproxy-private-ingest.cfg`, `otelcol-private-ingest.yaml` | Generic private mTLS listener and edge overlay. |
| `profiles/peppy/` | Peppy tenant compose and edge profile, native journal shipper and systemd unit. |
| `host-agent/` | Host metrics collector, systemd unit, Docker socket proxy and journal drop-ins. |
| `ensure-log-retention.sh` | Sets the 30-day shared TTL on the two SigNoz log tables. Idempotent. Run after the stack is up. |
| `tests/retention/run-tests.sh` | Focused tests for the retention hook, against a fake ClickHouse client and fake compose. No Docker needed. |
| `validate-config.sh` | Offline and Docker-backed validation. Run it before every change. |

## Deploy

On the operator LXC, run every compose command through `/usr/local/sbin/peppy-signoz-compose` and no other
entry point. The commands below show the portable `docker compose` form used on other hosts.

Keep the operator's `.env` and the rendered `haproxy.cfg` outside the git checkout, for example
in `/etc/peppy-signoz/`. The checkout holds only the template and the examples.

1. Copy `.env.example` to `/etc/peppy-signoz/.env` and fill in every value. Use a real
   `DIAGNOSTICS_HOST` and a real `EDGE_PROXY_CIDR`. Generate `SIGNOZ_JWT_SECRET` with
   `openssl rand -hex 32`. Set `HAPROXY_CFG_PATH=/etc/peppy-signoz/haproxy.cfg`. Restrict the file
   with `chmod 600 /etc/peppy-signoz/.env`.
   `CORS_ALLOWED_ORIGIN` is the one browser origin that may call the endpoints. Set it to the exact origin, scheme included.
2. Validate the template in the clean checkout, with no `.env` or rendered file inside it:
   `bash validate-config.sh`. It must exit 0. The validator scans the whole directory with no
   exclusions, so keep operator files out of it.
3. Render HAProxy to the path in `HAPROXY_CFG_PATH`. The template uses uppercase `${NAME}`
   placeholders:

   ```sh
   set -a; . /etc/peppy-signoz/.env; set +a
   python3 - <<'PY'
   import os, re
   text = open("haproxy.cfg.template").read()
   out = re.sub(r"\$\{([A-Z][A-Z0-9_]*)\}", lambda m: os.environ[m.group(1)], text)
   open(os.environ["HAPROXY_CFG_PATH"], "w").write(out)
   PY
   ```

4. Check the rendered file with the pinned HAProxy image. `--add-host` lets HAProxy resolve
   `otelcol-edge` at check time, because that name exists only on the compose network:

   ```sh
   docker run --rm --add-host otelcol-edge:127.0.0.1 -v /etc/peppy-signoz/haproxy.cfg:/tmp/haproxy.cfg:ro haproxy:3.2.9-alpine haproxy -c -f /tmp/haproxy.cfg
   ```

5. Start from this directory: `docker compose --env-file /etc/peppy-signoz/.env up -d`.
6. Apply the log retention. Run it after `up -d` returns and the migrators have finished (see Retention):

   ```sh
   SIGNOZ_ENV_FILE=/etc/peppy-signoz/.env ./ensure-log-retention.sh
   ```

7. Open the SigNoz UI through an SSH tunnel to `127.0.0.1:${SIGNOZ_UI_PORT}`, or set
   `SIGNOZ_UI_BIND_IP` as described below.

Do not commit `.env` or the rendered `haproxy.cfg`.

## UI behind an authenticating proxy

`SIGNOZ_UI_BIND_IP` sets the address the UI publishes on (default `127.0.0.1`). Set it to the
LXC's address only when an authenticating reverse proxy fronts the UI and a firewall admits
only that proxy (see Firewall). Then run `docker compose --env-file /etc/peppy-signoz/.env up -d` again.

If the UI shares the ingest hostname, the proxy must exempt only the four POST paths from
sign-in: `/report/v1/logs`, `/v1/logs`, `/v1/traces`, and `/v1/metrics`. Route everything under
`/v1/` and `/report/` to HAProxy, so a path that skips sign-in can never reach the UI. Everything
else goes to the UI behind sign-in.

## Firewall

Docker writes published-port DNAT ahead of the host `INPUT` chain, so `ufw` and `INPUT` rules do
not restrict `DIAGNOSTICS_HTTP_PORT` or `SIGNOZ_UI_PORT`. Restrict them in `DOCKER-USER`. Match the
published host port as the original destination, so the rule sees it before DNAT:

```sh
iptables -I DOCKER-USER -p tcp -m conntrack --ctdir ORIGINAL --ctorigdstport 8080 -j DROP
iptables -I DOCKER-USER -p tcp -s 203.0.113.10/32 -m conntrack --ctdir ORIGINAL --ctorigdstport 8080 -j ACCEPT
```

Repeat for the UI port (`--ctorigdstport 3301`) when `SIGNOZ_UI_BIND_IP` is not loopback. `203.0.113.10`
stands for the edge proxy's address. Run the `DROP` first: each `-I` inserts at the top, so the
`ACCEPT` must end up above it. Persist the rules across reboots.

## Retention

The central SigNoz copy keeps logs for 30 days (2592000 seconds). SigNoz ships with 15 days (1296000). The
hook sets both ClickHouse tables together:

| Table | TTL expression |
| --- | --- |
| `signoz_logs.logs_v2` | `toDateTime(timestamp / 1000000000) + toIntervalSecond(N)` |
| `signoz_logs.logs_v2_resource` | `toDateTime(seen_at_ts_bucket_start) + toIntervalSecond(N) + toIntervalSecond(1800)` |

Apply it with [`ensure-log-retention.sh`](ensure-log-retention.sh) from this directory, after
`docker compose up -d` has finished the async migrator:

```sh
SIGNOZ_ENV_FILE=/etc/peppy-signoz/.env ./ensure-log-retention.sh
```

- It runs `clickhouse-client` inside the running `clickhouse` service. It starts no container and needs no
  published port, so the `--dns-search .` that the validator passes to its own containers does not apply here.
- Where the operator wrapper `/usr/local/sbin/peppy-signoz-compose` is installed (the operator LXC), the hook
  calls only that wrapper, and a wrapper failure stops the run. It never falls back to a direct `docker compose`
  call there. The wrapper's interface is kept outside this repository; the hook assumes it accepts compose
  subcommands, as `exec -T clickhouse clickhouse-client --query` shows. Elsewhere the hook calls
  `docker compose` directly with `SIGNOZ_ENV_FILE` (default `/etc/peppy-signoz/.env`).
- Select private ingest and tenant files using `COMPOSE_FILE` in the operator environment; see
  [Private mTLS ingest](#private-mtls-ingest). On the direct path the hook explicitly selects the base
  compose file; its optional `SIGNOZ_COMPOSE_OVERLAY` adds one file. Overlays must not rename `clickhouse`.
- The script takes no arguments and always sets 30 days. Shortening the shared log retention is not supported here.
- Table TTLs are matched as text, after whitespace is removed. Both the parenthesized form ClickHouse 24.1 prints
  for `logs_v2_resource` and the unparenthesized equivalent are accepted. Any other text stops the run before
  any ALTER.
- Before any change it reads `system.tables`. It stops, changing nothing, if a table is missing or its TTL is
  neither 1296000 nor 2592000. Read the unexpected value first; do not force it.
- It runs `ALTER ... ON CLUSTER cluster MODIFY TTL` only on tables that are not yet at the target. It then reads
  both tables again and fails unless both show the target.
- A second run changes nothing. Run it again after any rebuild of the ClickHouse volume, because a rebuilt stack
  returns to 15 days.
- To check by hand: `SELECT name, engine_full FROM system.tables WHERE database = 'signoz_logs' AND name IN ('logs_v2', 'logs_v2_resource')`.

**Rollback.** Not applicable to this script: it only moves a table from 15 days to 30 days. Shortening the shared TTL would delete rows as merges run, and that change is out of scope.

**What the 30 days means.** Rows become eligible for deletion at 30 days after their timestamp. ClickHouse removes
them asynchronously during merges, so there is no physical deletion deadline. The setting does not reach:

- the device-side and host-side records (the journal on each shipping host, and container logs);
- backups, volume snapshots, and copies exported from the SigNoz UI.

Those follow their own retention.

## Private mTLS ingest

The optional private listener accepts logs and metrics separately from the public diagnostics front door. It
requires client certificates and a firewall restricted to shipping hosts. The generic overlay provides the
listener and shared edge processors; tenant profiles provide the pipelines. It does not accept private traces.

Set `COMPOSE_FILE=docker-compose.yml:docker-compose.private-ingest.yml:profiles/peppy/docker-compose.yml` in
`/etc/peppy-signoz/.env` to select the base stack, private overlay and Peppy profile. Use the operator wrapper
for compose commands on the LXC. Keep all operator files and secrets outside the checkout.

| Variable | Meaning |
| --- | --- |
| `PRIVATE_INGEST_BIND_IP` | Published address, default `127.0.0.1`. Restrict access before binding. |
| `PRIVATE_INGEST_PORT` | Published port, default `4320`. |
| `PRIVATE_INGEST_TLS_DIR` | Directory with `server.pem` (listener certificate and key) and `clients.pem` (client CA). |
| `PRIVATE_INGEST_IDENTITIES_FILE` | Operator-owned identity map, mounted read-only. |
| `PRIVATE_INGEST_HOP_TOKEN` | Required internal secret shared only by HAProxy and the edge. |

Generate a random 32-byte hex hop token directly into the secret environment file without printing it; never
send it to agents or commit it. Rotate it by changing the file and recreating HAProxy and edge together. Grant
the HAProxy image user (UID/GID 99, accounting for user namespaces) traversal and read access to the TLS files
and map. Never mount a CA signing key or client private key in HAProxy.

The map has one `<cn> <tenant>` per line; both values must match `^[a-z0-9-]{1,63}$`. Example:

```text
replica-a peppy
replica-b peppy
```

HAProxy requires a trusted client certificate with exactly one valid CN and a valid mapped tenant. Missing,
unmapped or invalid identities fail closed. It removes all client `X-Ingest-*` headers and `Cookie`, stamps
`X-Ingest-Identity` and `X-Ingest-Tenant`, and replaces authorization with the hop token. The edge verifies that
token and replaces client identity resource attributes before batching. It drops invalid or missing identity;
a mapped tenant without a profile is dropped, not sent to a default tenant.

Only `POST /v1/logs` and `POST /v1/metrics` are routed. Requests need one numeric `Content-Length`, no
`Transfer-Encoding`, gzip or identity encoding, and OTLP protobuf or JSON content. Identical duplicate
`Content-Length` headers are collapsed by HAProxy into one value; conflicting ones get `400`. Wire limits are 256 KiB
for logs and 512 KiB for metrics; edge decompressed limits are 512 KiB and 2 MiB respectively. Each CN is
limited per signal to 60 log and 120 metric requests per minute. The listener allows 32 concurrent connections;
each backend allows 8 active and 8 queued. Private request logging is disabled.

Each tenant profile must gate both pipelines on its tenant, apply appropriate fail-closed filters and
sanitizers, and use separate bounded exporters and queues. Peppy's logs and metrics queues are 2 MiB and
4 MiB, with two consumers and a 60-second retry window. They are separate from the public diagnostics queue,
but share collector CPU, memory and storage. To add a tenant, create and validate a profile with its own
pipelines, tenant filter and bounded exporters, add its compose overlay to `COMPOSE_FILE`, and add its CNs to
the operator map. Review the data and privacy contract before enabling it.

Private metrics take their own path inside the SigNoz collector. The collector's `otlp/private_metrics` receiver
listens on `:4327` on the internal compose network only; nothing publishes that port. Its `metrics/private`
pipeline writes through `clickhousemetricswrite/private_metrics`, the only exporter with
`resource_to_telemetry_conversion` enabled, so resource attributes such as `host.name` and `os.type` become the
labels `host_name` and `os_type`. The default `clickhousemetricswrite` exporter does not convert resource
attributes. The edge sends private metrics to `signoz-otel-collector:4327`; private logs keep `:4317`. If a
profile is removed from `COMPOSE_FILE`, the `:4327` receiver stays in the SigNoz collector config and is harmless
while unused.

The private metrics processors are strict:

- Only the metric names in the allowlist pass: the `system.*` set the Hosts view needs and the `container.*`
  set from `docker_stats`.
- Only `Sum` and `Gauge` metrics pass. Histograms, summaries and exponential histograms are dropped.
- The description is cleared to an empty string.
- The unit must match `^[A-Za-z0-9{}/%._-]{0,24}$`; any other unit drops the metric.
- A datapoint carrying an attribute key outside the allowlist is dropped. Datapoint keys are never stripped.
- Resource keys outside the allowed set drop the record, and `os.type` must be `linux`, `windows` or `darwin`.

The public authenticated metrics path (`/v1/metrics`, through `otelcol-edge` on `:4318`) does not get
resource-to-label conversion. Its `otelcol-edge.yaml` filter drops any metric whose name starts with `system.`
or `container.`, and any datapoint carrying `host.name`, `host_name`, `os.type`, `os_type`, `ingest.tenant`,
or any `container.*` key. Those names belong to the private path only.

### Peppy profile

The profile accepts `replica-a` and `replica-b` for server logs and stamps `peppy.replica` from the verified
identity and `diagnostics.ingest_kind=hosted-server`. The stored log contract is unchanged:

- Resource: `service.name` (`hosted`, `relay`, or `hosted-mcp`), `service.version` (40 lowercase hex),
  `deployment.environment=production`, `peppy.slot` (`blue`, `green`, or `singleton`), `peppy.replica`,
  and `diagnostics.ingest_kind`. MCP uses `singleton`; API and relay use blue or green.
- Log: empty body, matching severity text and number (`INFO` for startup, `WARN` for failures), journal time
  no more than 15 minutes old or 1 minute ahead, and only `event.name`: `service.started`,
  `wake.delivery_failed`, `database.failed`, `mcp.sync_failed`, `mcp.webhook_failed`, `server.wake_failed`,
  or `hosted.scheduler_failed`. Each event is restricted to its emitting service.

The host agent's metrics go to the same profile's `otlp/private_peppy_metrics` exporter, which targets
`signoz-otel-collector:4327` (private metrics), not the logs port `4317`. Its logs exporter is unchanged.

The platform release uses `peppy:<hosted|relay>:<40-hex Hosted release SHA>:<blue|green>` or
`peppy:hosted-mcp:<40-hex public source revision>:singleton`. The shipper drops other tags and partial lines,
reads trusted `docker.service` journal entries, and classifies exact events before export. It never reads the
Docker socket or json-file logs. Its cursor starts at the journal end and persists in its state directory.

## Host agent and journal shipper

Install native `otelcol-contrib` 0.167.0 on each shipping host; the journal receiver needs native `journalctl`.
Use the examples in [`host-agent/`](host-agent/) and [`profiles/peppy/`](profiles/peppy/). The metrics agent
collects host and container metrics every 30 seconds, aggregates CPU by state, and uses only the root filesystem.
Its metrics endpoint is `127.0.0.1:8889`; the log shipper's is `127.0.0.1:8888`.

Docker access is limited by the socket proxy because direct Docker socket access grants broad control. The
proxy accepts only GET requests for version, ping, events, container listing, inspect and stats paths; all other
methods and paths are denied. HEAD is denied too; the Docker client falls back from `HEAD /_ping` to GET. The proxy
also denies any path containing `..` or `%` (encoded traversal), and any request with an `Upgrade` header or
`Connection: upgrade`. Stats requests must use the exact query `docker_stats` 0.167.0 sends,
`one-shot=true&stream=false` (or plain `stream=false`); any other query is denied. The events stream stays allowed. Create `/run/otelcol-docker` and a dedicated `otelcol-docker`
group, set the numeric `OTELCOL_DOCKER_GID` and `DOCKER_SOCKET_GID` for the proxy compose file, and grant the metrics
user only the dedicated group.

Any member of the `otelcol-docker` group can read every container's inspect output, including environment
variables and mounts. Treat each member as a reader of production secrets. The group must contain only the metrics
service account (`otelcol-metrics`). Before starting the metrics unit, confirm both kinds of membership against the
socket's actual group: `stat -c %g /run/otelcol-docker/docker.sock` must equal `getent group otelcol-docker | cut -d: -f3`;
`getent group otelcol-docker` must list only `otelcol-metrics`; and `getent passwd | awk -F: -v g=<gid> '$4 == g'`
(primary group) must print nothing else. Record the operator's acceptance of this secret-read access with the host's
change notes before the first start. Docker inspect reads container environment into collector memory; empty mappings
ensure environment variables and container labels are never exported.

Install `journald-host-agent.conf` as `/etc/systemd/journald.conf.d/host-agent.conf` and
`docker-service-log-rate.conf` as `/etc/systemd/system/docker.service.d/log-rate.conf`. The journal is capped
at `SystemMaxUse=2G` and `MaxRetentionSec=14day`, with 10,000 messages per 30 seconds; the Docker unit has
the same rate limit. Apply the drop-ins using the host's systemd procedures before switching logging drivers.

Both supplied systemd units use `/etc/otelcol-ingest/agent.env` and hardened service settings. The metrics
unit runs as `otelcol-metrics` with `MemoryMax=128M` and `GOMEMLIMIT=100MiB`; the Peppy shipper runs as
`peppy-otelcol` in `systemd-journal` with `MemoryMax=96M` and `GOMEMLIMIT=80MiB`. Install the configs at the
paths in the units and ensure both users can read the credentials. Never commit the environment file.

| `agent.env` variable | Meaning |
| --- | --- |
| `OTLP_INGEST_ENDPOINT` | HTTPS origin of the private listener. |
| `OTLP_INGEST_CA_FILE` | CA that signed the listener certificate. |
| `OTLP_INGEST_CERT_FILE` | Client certificate, with this host's mapped CN. |
| `OTLP_INGEST_KEY_FILE` | Client private key. |
| `OTLP_INGEST_STATE_DIR` | Journal shipper cursor directory, `/var/lib/peppy-otelcol`. |

The SigNoz Hosts view reads host labels from the private metrics exporter. `clickhousemetricswrite/private_metrics`
in `otelcol-signoz.yaml` has `resource_to_telemetry_conversion` enabled, so resource attributes such as `host.name`
and `os.type` become the labels `host_name` and `os_type`. The default `clickhousemetricswrite` exporter has no
conversion, so authenticated diagnostics metrics keep their resource attributes out of labels. Do not enable
conversion on the default exporter without reviewing the public diagnostics label set first.

## Safe deploy and cutover

Stop at any failed check. On the LXC:

1. Confirm the base stack is healthy; run `validate-config.sh` and require the Docker runtime suites, not a skip.
2. Move the checkout to the reviewed commit. Keep `COMPOSE_FILE` base-only for now; write down the final value
   (base, private ingest and Peppy profile files) for step 6. Generate the hop token directly into
   `/etc/peppy-signoz/.env`. Provision the TLS files and `identities.map` outside the checkout.
3. Before `up -d`, install and verify persistent `DOCKER-USER` rules matching the original
   `PRIVATE_INGEST_PORT` with conntrack. Admit only shipping hosts, then drop all other sources; insert the
   drop before the accepts so accepts are above it. See [Firewall](#firewall).
4. Preflight the private listener with the real operator environment:
   - `PRIVATE_INGEST_BIND_IP` is a local address on this host (`ip -br addr`), the port is free
     (`ss -ltnH "sport = :<PRIVATE_INGEST_PORT>"` prints nothing), and no container already publishes it
     (`docker ps --format '{{.Ports}}' | grep ':<PRIVATE_INGEST_PORT>->'` prints nothing).
   - Every bind source exists: `test -d "$PRIVATE_INGEST_TLS_DIR"`, `test -f` on its `server.pem` and
     `clients.pem`, and `test -f "$PRIVATE_INGEST_IDENTITIES_FILE"`. Then `docker compose config` with the real
     `/etc/peppy-signoz/.env` must render those same paths.
   - `haproxy -c` on the final combined public and private configuration, with the final map and certificates
     mounted. A missing map or certificate prevents HAProxy starting and takes down the public front door too.
   - `otelcol-contrib validate` on the edge with the real private-ingest and Peppy profile files.
   - Stage the base-only rollback below before the first `up -d`, so it can run without a lookup.
5. Load the new SigNoz collector configuration before enabling the overlay. Compose does not recreate a
   service when only its bind-mounted file changed, so with `COMPOSE_FILE` still base-only run
   `up -d --force-recreate --no-deps signoz-otel-collector` through the wrapper, then confirm its log reports a
   gRPC server on `0.0.0.0:4327` before continuing. The public front door does not depend on this service.
6. Set the final `COMPOSE_FILE`, reconcile with `up -d` through the LXC wrapper, run the
   [retention hook](#retention) after migrations, and check that the public front door still answers.

On each host, one at a time, install and apply the journald drop-ins, start the socket proxy, then start the
metrics unit. Check the host appears in the SigNoz Hosts view before starting the log shipper. Only then switch
containers to journald through the platform release. Check metrics, expected events and service health before
moving to the next host; do not restart the singleton worker merely for telemetry.

**Rollback.** Stop the agents one host at a time and use the platform release to restore container logging as
needed. On the LXC, set `COMPOSE_FILE=docker-compose.yml` in `/etc/peppy-signoz/.env` and reconcile with `up -d`
through the wrapper. This recreates HAProxy and edge, briefly interrupting the public listener; check the front
door afterwards, then remove the private-port firewall rules. The base-only selection does not revert
`otelcol-signoz.yaml`, which is a base file too, so the `:4327` private metrics receiver stays configured. It is
harmless while no edge sends to it. Do not run `down` or remove volumes. Central data and host journals retain
their separate retention.

## Privacy and verification

Peppy server events contain only the contract fields above, not message text, URLs, IP addresses, account,
vault, device, user or trace identifiers. The host agent also exports allowlisted host and container metrics.
Inspect and label behavior is described in [Host agent and journal shipper](#host-agent-and-journal-shipper).

The central log copy expires logically after 30 days via the [retention hook](#retention). The `signoz_metrics`
tables were observed at 2592000 seconds (30 days) on the operator LXC, the SigNoz default. Unlike the logs, that
TTL is not enforced by the hook: `ensure-log-retention.sh` neither sets nor checks it, so a change to the metrics
TTL is a separate, manual step. ClickHouse removes eligible data asynchronously.
Host journals, container logs, backups and UI exports have separate retention. Changes to Hosted data fields,
tenants or retention require the Hosted privacy policy update in a platform companion pull request.

After each change, check edge drops and queue counters, agent export failures and queues, and the Hosts view.
Use synthetic canaries without real user data. Verify absent or untrusted certificates fail TLS, invalid or
unmapped CNs fail authorization, spoofed identity headers cannot override the certificate, and valid identities
reach only their tenant profile. Confirm rejected records and canary secrets do not reach SigNoz.

## Container and proxy logs

The public HAProxy access log holds client IP addresses. The private listener disables request logging.
Bound container logs with Docker's `json-file`
`max-size` and `max-file` options, in `daemon.json` or per service under `logging.options`.

## Validation

`validate-config.sh` always runs these offline checks:

- renders the HAProxy template and fails on any unresolved placeholder
- parses the ClickHouse XML
- checks both retention states and partial updates using a fake ClickHouse client
- fails if a private host, domain, or address appears in this directory
- asserts the security invariants (memory cap, body cap, Host and header rules, CORS, budgets, OTTL firewall)

When the Docker daemon is reachable, it also runs:

- `docker compose config`
- `haproxy -c` on the rendered config
- `otelcol-contrib validate` on the edge, private ingest and profile configurations and the host agent examples
- a start check of `otelcol-signoz.yaml`. The collector has no `validate` command, so the script starts it and treats a ClickHouse DNS failure as expected.
- a check that `signoz/signoz:v0.76.2` reads `SIGNOZ_TELEMETRYSTORE_CLICKHOUSE_DSN`
- a runtime regression suite on a throwaway Docker network. It uses the real `otelcol-edge` and HAProxy, a stand-in collector that prints what it receives, and an echo backend behind a second HAProxy. It checks:
  - a valid `PEPPY-` report arrives with an empty body, `diagnostics.ingest_kind=report`, normalized resource attributes, and cleared scope and severity;
  - a report with a wrong prefix is dropped, and a long session token is redacted, never truncated;
  - CORS preflights return `204` for the allowed origin and `403` otherwise;
  - duplicate or non-Bearer `Authorization` gets `401`, and chunked or oversized bodies are refused;
  - raw-socket framing: a missing `Content-Length` or `Transfer-Encoding: chunked` gets `411`; malformed, negative, or conflicting `Content-Length` gets `400`; identical duplicates are accepted with `2xx`;
  - every HAProxy-generated `401`, `411`, `413`, and `429` answer to the allowed origin carries the status, `Access-Control-Allow-Origin`, and `Vary: Origin` together;
  - a valid `X-Real-IP` from the edge is used, a malformed one is ignored, and no backend receives `X-Real-IP`, `Cookie`, `X-Forwarded-For`, or the report's `Authorization`;
  - the authenticated quota fires at its 86th 1.5 MiB request, and the report quota at its 43rd.
- a private-ingest runtime suite with temporary certificates, including identity and header spoofing, tenant
  isolation, log and metrics cases, rate limits and recovery. Its stand-in collector listens on gRPC `4317` for logs
  and `4327` for private metrics, and the suite checks which port received each signal. It also covers dropped
  histograms and summaries, a blanked description, a bad unit, and the socket proxy's traversal, encoding, upgrade
  and HEAD denials.
- a `docker_stats` check through the restricted Docker socket proxy.

The suites create and remove their own containers and networks. They do not read the host journal.
To exercise the native shipper separately, use a disposable Linux VM with Docker and systemd. Point the
shipper at a local mTLS test collector with a JSON file exporter, start it with a fresh cursor directory,
then run `sh tests/shipper/emit-cases.sh`. After the queue drains, run
`python3 tests/shipper/check-export.py <capture.jsonl>`. Expect exactly ten records and zero canary hits.
Never send these fixtures to a production listener.

## Upgrades

Keep the collector and both migrators on the versions the pinned SigNoz release ships with. Run
the async migrator on every start, as the compose file does: a database that skipped async
migrations can fail a later sync migration with a missing table. If that happens before the stack
holds data worth keeping, remove the ClickHouse and ZooKeeper volumes, start again, and reapply
the retention.

## Pinned images

| Service | Image |
| --- | --- |
| HAProxy | `haproxy:3.2.9-alpine` |
| Edge collector | `otel/opentelemetry-collector-contrib:0.167.0` |
| SigNoz collector | `signoz/signoz-otel-collector:0.111.34` |
| Schema migrators (sync and async) | `signoz/signoz-schema-migrator:0.111.34` |
| Query/UI | `signoz/signoz:v0.76.2` |
| ClickHouse | `clickhouse/clickhouse-server:24.1.2-alpine` |
| ZooKeeper | `signoz/zookeeper:3.7.1` |

## Known limits

- The SigNoz query/UI configuration (environment variables and ClickHouse settings) is
  not validated here. Start it once and confirm it connects to ClickHouse.
- ZooKeeper's and the SigNoz collector's ClickHouse exporters are only checked to
  load their configuration, not to write data. Confirm the first end-to-end ingest
  after deploy.
- The OIDC provider is not reachable from the test machine, so the authenticated collector path is checked only for rejecting missing and invalid tokens. Its enrichment and normalization are not exercised by the suite.
- The report path is checked against a stand-in collector, not against the SigNoz collector or ClickHouse. The firewall's output is the contract; the SigNoz query side is not.
- The report redaction list no longer carries the earlier email and phone patterns. The identifier-token rule rejects spaces, `@`, `+`, and parentheses, so those are still blocked. Digit-only values pass the rule and are kept, because they must be identifier tokens within the allowlisted keys.
- The report firewall drops any record carrying a bool, double, or bytes attribute. Dynamic `peppy.field.*` integers are kept as numbers, and fixed-name integers are kept.
- Chunked uploads are refused at HAProxy, so the 1.5 MiB wire cap cannot be bypassed by
  chunking.
