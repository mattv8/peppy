-- Transactional index creation blocks writes; qualify its duration before deployment.
CREATE INDEX encrypted_records_vault_envelope_idx
  ON encrypted_records(vault_id, envelope_id);

-- Recognize both the index and the original wire representation. Never decode
-- untrusted JSON: only the bounded prefix is needed for classification.
-- PostgreSQL may still detoast the JSONB envelope while reading that field.
CREATE FUNCTION publisher_pin_marked(origin_tag bytea, envelope jsonb) RETURNS boolean
LANGUAGE sql IMMUTABLE PARALLEL SAFE AS $$
  SELECT COALESCE(substring(origin_tag FROM 1 FOR 16) = convert_to('peppy-pubpin-v1!', 'UTF8'), false)
    OR CASE WHEN jsonb_typeof(envelope->'origin_tag') = 'string' THEN
      substring(envelope->>'origin_tag' FROM 1 FOR 22) ~ '^cGVwcHktcHVicGluLXYxI[Q-Za-f]$'
      ELSE false END
$$;

CREATE FUNCTION publisher_pin_admit_v1() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  expected_tag bytea;
BEGIN
  IF TG_OP = 'UPDATE' THEN
    IF publisher_pin_marked(OLD.origin_tag, OLD.envelope)
       OR publisher_pin_marked(NEW.origin_tag, NEW.envelope) THEN
      RAISE EXCEPTION 'publisher pin records cannot be updated';
    END IF;
    RETURN NEW;
  END IF;
  IF publisher_pin_marked(NEW.origin_tag, NEW.envelope) THEN
    expected_tag := convert_to('peppy-pubpin-v1!', 'UTF8') || uuid_send(NEW.envelope_id);
    IF current_setting('peppy.publisher_pin_admit', true) IS DISTINCT FROM 'on'
       OR NEW.origin_tag IS DISTINCT FROM expected_tag
       OR jsonb_typeof(NEW.envelope->'origin_tag') IS DISTINCT FROM 'string'
       OR NEW.envelope->>'origin_tag' IS DISTINCT FROM encode(expected_tag, 'base64') THEN
      RAISE EXCEPTION 'invalid publisher pin admission';
    END IF;
  END IF;
  RETURN NEW;
END $$;

CREATE TRIGGER publisher_pin_admit_v1
BEFORE INSERT OR UPDATE ON encrypted_records
FOR EACH ROW EXECUTE FUNCTION publisher_pin_admit_v1();

CREATE FUNCTION publisher_pin_retain_v1() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF publisher_pin_marked(OLD.origin_tag, OLD.envelope)
     AND current_setting('peppy.vault_delete', true) IS DISTINCT FROM 'on' THEN
    RAISE EXCEPTION 'publisher pin records cannot be compacted';
  END IF;
  RETURN OLD;
END $$;

CREATE TRIGGER publisher_pin_retain_v1
BEFORE DELETE ON encrypted_records
FOR EACH ROW EXECUTE FUNCTION publisher_pin_retain_v1();
