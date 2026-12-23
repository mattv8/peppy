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
| `ensure-log-retention.sh` | Sets the 30-day shared TTL on the two SigNoz log tables. Idempotent. Run after the stack is up. |
| `tests/retention/run-tests.sh` | Focused tests for the retention hook, against a fake ClickHouse client and fake compose. No Docker needed. |
| `validate-config.sh` | Offline and Docker-backed validation. Run it before every change. |

## Deploy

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

## Privacy

Hosted's private observability ingest (server logs, host metrics, traces, application metrics, ...) is operated from separate, private infrastructure; any change to what it collects still needs the Hosted privacy policy update through a platform companion PR.

## Container and proxy logs

The public HAProxy access log holds client IP addresses. Bound container logs with Docker's `json-file`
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
- `otelcol-contrib validate` on the edge configuration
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
The suite creates and removes its own containers and networks.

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
