LOCK TABLE encrypted_records IN ACCESS EXCLUSIVE MODE;
LOCK TABLE compacted_records IN ACCESS EXCLUSIVE MODE NOWAIT;

DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM encrypted_records WHERE publisher_pin_marked(origin_tag, envelope))
     OR EXISTS (SELECT 1 FROM compacted_records WHERE publisher_pin_marked(origin_tag, NULL)) THEN
    RAISE EXCEPTION 'cannot downgrade publisher pin retention while protected records exist';
  END IF;
END $$;

DROP INDEX encrypted_records_vault_envelope_idx;
DROP TRIGGER publisher_pin_admit_v1 ON encrypted_records;
DROP TRIGGER publisher_pin_retain_v1 ON encrypted_records;
DROP FUNCTION publisher_pin_admit_v1();
DROP FUNCTION publisher_pin_retain_v1();
DROP FUNCTION publisher_pin_marked(bytea, jsonb);
