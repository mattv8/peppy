-- Partial index for command-id duplicate lookups in compacted_records.
CREATE INDEX compacted_records_command_idx
  ON compacted_records(vault_id, producer_device_id, command_id)
  WHERE command_id IS NOT NULL;

-- Metadata-only nullable bitmask mirroring envelope flags to avoid detoasting
-- JSONB envelopes in manifest and compaction scans. NULL falls back to JSONB.
ALTER TABLE encrypted_records
  ADD COLUMN wire_flags SMALLINT;
