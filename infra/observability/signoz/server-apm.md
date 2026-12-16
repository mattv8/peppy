# Rust performance telemetry

Use this after [private server-log setup](README.md#server-log-ingest-private-overlay).
Applications work without an endpoint, token, collector or SigNoz. APM uses
neither public diagnostic grants nor the log event envelope.

## What is measured

`peppy-apm` groups matched routes, times selected database, delivery, provider,
sync and webhook operations, and counts live WebSocket connections. HTTP
timings end at response creation, not body completion. Health probes are
ignored. Unknown and sensitive routes are metrics-only. Stream upgrades are
counted without a duration. Worker jobs start independent traces. The
instrumentation never extracts or propagates request trace context.

Every completed instrumented operation contributes to cumulative counters
and, where applicable, an eight-boundary duration histogram. The app exports
zero baselines at startup and then every 30 seconds. Rates can miss a
short-lived process or a final interval. `db_begin` measures SQL transaction
startup; `db_transaction` includes acquisition through commit or rollback
on the selected paths. Nested operation durations are not additive.
Detailed traces use a 1% baseline; server failures and operations taking at
least one second bypass that sampling decision. A rolling minute allows 30
traces per process, reserving the last ten admissions for that priority traffic.
Two 32-entry queues hold at most 16 spans per trace. The exporter drains up
to eight traces per five-second tick, priority first, with a two-second
request timeout and a 192 KiB payload cap. It drops failed sends and does
not delay shutdown. These are sampled examples, not complete error counts.

Only enum operation names, outcomes, timestamps, generated span relationships
and deployment metadata are used. No request IDs, account identifiers, SQL,
URLs, headers, bodies, exception text, baggage, links, events or exemplars.
The host validates service identity against the receiver credential. Release
and slot come from the service deployment, not the certificate. The edge
maps the host certificate to `peppy.replica`, sets `diagnostics.ingest_kind`
to `hosted-apm`, and copies trusted dimensions into metric labels. Only the
release info gauge includes a revision label. Public metric points cannot
set the reserved `apm_source` label.

## Before enabling

1. Publish the performance privacy notice first. After **both** pinned schema
   migrators and after every volume rebuild, check the shared ClickHouse
   tables from this directory. Expect `0`; stop on any other result.

   ```sh
   /usr/local/sbin/peppy-signoz-compose exec -T clickhouse clickhouse-client --query "$(cat check-apm-retention.sql)"
   ```

   This checks expiry eligibility of detailed traces at 15 days and metric
   samples at 30 days. Trace resource buckets add 1,800 seconds. Background
   deletion takes time. Operation catalogs, series metadata (including
   `time_series_v2`), backups and exports can persist longer. This read-only
   check is independent of the log retention hook.
2. Validate with `bash validate-config.sh` on a disposable Docker host.
   Its APM suite (`bash tests/apm/run-tests.sh`) uses a synthetic idle journal,
   real collectors, mTLS and a capture sink. It requires Docker, Python 3,
   OpenSSL and Bash. Also check the [dashboard](dashboards/README.md)
   against the pinned storage stack. Measure sustained load, peak query
   memory, disk growth, queue drops and public report availability including
   simultaneous blue/green releases. The 5504 MiB service budget is unchanged.
   Collectors share a process-wide memory limiter and the proxy shares 16
   concurrent connections. Separate queues are not a memory or availability guarantee.
3. Load Compose files in order: `docker-compose.yml`,
   `docker-compose.server-logs.yml`, `docker-compose.server-apm.yml`. On
   managed hosts confirm the wrapper supports this order before proceeding.
   Recreate SigNoz to point its embedded PromQL reader at ClickHouse, then
   the edge before HAProxy; validate the full combined configuration
   and recheck the existing private log and public report paths. No new
   central port is published. Per certificate, POST quotas per minute are
   60 for logs, 90 for traces and 30 for metrics. The same client certificate
   and private hop token protect all three routes. Never expose the internal
   receivers. Each replica and APM signal has a 512 KiB edge exporter queue.
4. On each shipping host load `otelcol-shipper.example.yaml` then
   `otelcol-shipper-apm.yaml` using repeated `--config` arguments on the
   existing native collector. Reuse the private exporter TLS settings.
   Bind `PEPPY_APM_BIND_IP` to a host-only bridge address (default loopback).
   Permit only the intended local containers in the host INPUT rules, never
   a public interface. The local HTTP hop must stay on the trusted host.
   Set three **different** random `PEPPY_APM_HOSTED_TOKEN`,
   `PEPPY_APM_RELAY_TOKEN`, `PEPPY_APM_MCP_TOKEN` values in protected
   operator configuration, even on a host without the worker. Use 32 random
   bytes encoded in hex for each. Check each credential on its own receiver
   and verify cross-service rejection. Never copy host TLS keys to the apps.
5. Supply each service its own `PEPPY_APM_TOKEN` and `PEPPY_APM_ENDPOINT`
   (HTTP base URL with a private IPv4 literal and explicit port: 4341 for
   Hosted, 4342 for relay, 4343 for MCP). Hosted and relay use the lowercase
   40-hex release SHA as `PEPPY_RELEASE_ID` and `blue` or `green` as
   `PEPPY_APM_SLOT`; MCP uses the public source SHA and `singleton`. Use the
   normal release procedure. Check both replicas and one worker in SigNoz;
   filter traces by the private resource marker and dashboard metrics by
   `apm_source="hosted-apm"`. Compare rates and latency with a known workload.
   Check exporter failures and queue size on the host and edge separately:
   the application dashboard covers only the first hop.

To roll back, remove app endpoint/token settings and recreate affected
services normally. Return the host collector to its journal configuration,
then recreate HAProxy, the edge and SigNoz with only the base and logs overlay.
Verify the two APM paths return 404 for an authenticated private client,
logs still arrive and public diagnostics still work. Do not delete shared data.
