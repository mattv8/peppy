-- Read-only preflight for the pinned schema. The trace resource index has
-- one additional 30-minute bucket. This must never shorten shared retention.
WITH
    extract(engine_full, 'TTL (.*) SETTINGS') AS ttl,
    multiIf(
        name = 'traces_v3_resource', '(toDateTime(seen_at_ts_bucket_start) + toIntervalSecond(1296000)) + toIntervalSecond(1800)',
        name = 'trace_summary', 'toDateTime(end) + toIntervalSecond(1296000)',
        database = 'signoz_traces', 'toDateTime(timestamp) + toIntervalSecond(1296000)',
        name = 'samples_v2', 'toDateTime(timestamp_ms / 1000) + toIntervalSecond(2592000)',
        'toDateTime(unix_milli / 1000) + toIntervalSecond(2592000)'
    ) AS expected
SELECT throwIf(count() != 14 OR countIf(ttl != expected) != 0,
               'Unexpected trace or metric TTL. Stop and inspect system.tables before enabling APM.') AS retention_check
FROM system.tables
WHERE (database = 'signoz_traces' AND name IN
    ('signoz_index_v2', 'signoz_index_v3', 'signoz_spans', 'trace_summary', 'traces_v3_resource'))
   OR (database = 'signoz_metrics' AND name IN
    ('samples_v2', 'samples_v4', 'samples_v4_agg_5m', 'samples_v4_agg_30m', 'exp_hist',
     'time_series_v4', 'time_series_v4_6hrs', 'time_series_v4_1day', 'time_series_v4_1week'))
LIMIT 1
