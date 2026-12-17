DROP INDEX compacted_records_command_idx;

ALTER TABLE encrypted_records
  DROP COLUMN wire_flags;
