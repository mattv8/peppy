-- Retain IDs already queued before the acceptance ledger became authoritative.
INSERT INTO relay_wake_deliveries(route_id, idempotency_id)
SELECT route_id, idempotency_id FROM relay_wake_jobs
ON CONFLICT DO NOTHING;
