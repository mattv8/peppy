# Peppy services performance dashboard

Import `peppy-apm.json` from **Dashboards → Import JSON** in SigNoz
v0.76.2. It is a dashboard data object, not a Grafana export. Import it into
the private SigNoz UI; do not expose that UI to the public ingest endpoint.
The service, slot and replica controls default to all available values. The
MCP panels deliberately select `hosted-mcp` regardless of the service
control, while retaining the slot and replica controls.

The six rows cover HTTP, database, delivery, MCP, releases and telemetry
health. The counters and histograms cover all recorded operations; traces are
sampled and must not be used as a substitute for counts. Every metric selector
and every variable lookup is restricted to the trusted
`apm_source="hosted-apm"` datapoint label. These labels are added by the private
ingest pipeline; without that pipeline the dashboard intentionally shows no
data. Selectors use `service`, `slot`, and `replica` datapoint labels rather
than assuming resource attribute normalization.

Rates use a fixed two-minute window to accommodate the 30-second export
interval. Errors exclude rejected operations. Zero errors are shown as zero
when the corresponding total series exists; an absent total stays no-data.
Missing telemetry is not evidence that a service is down: check its APM
configuration and collector path. `sampled_out` is expected and is separated
from actual telemetry drops. A missing reporting row is not a complete health
check: compare it against the expected inventory of services and replicas.

Latency quantiles use `peppy_duration_seconds_bucket` and `le`, with p50,
p95 and p99 represented. The largest finite bound is 5 seconds: values at
that limit can represent slower operations, not an exact duration. A quantile
is an estimate, and a low number of observations makes it less reliable.
The delivery panels can be empty when push is not configured.

Run the local contract checks with:

```sh
python3 -m json.tool infra/observability/signoz/dashboards/peppy-apm.json >/dev/null
python3 -m unittest discover -s infra/observability/signoz/dashboards -p 'test_*.py'
```

These checks do not import the dashboard or execute PromQL. After changing the
dashboard or upgrading SigNoz, import it into a disposable pinned stack and
execute every panel with representative synthetic metrics, including multiple
services, replicas, slots and the highest histogram bucket. Check filtering,
panel layout and empty states in the UI. Never use production data for this
verification.
