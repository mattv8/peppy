CREATE TABLE connector_devices (
  vault_id uuid NOT NULL REFERENCES vaults(vault_id) ON DELETE CASCADE,
  device_id uuid NOT NULL,
  networks text[] NOT NULL,
  cleanup_pending boolean NOT NULL DEFAULT false,
  cleanup_attempts integer NOT NULL DEFAULT 0,
  cleanup_last_attempt_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (vault_id, device_id),
  FOREIGN KEY (vault_id, device_id) REFERENCES devices(vault_id, device_id) ON DELETE CASCADE
);

CREATE TABLE connector_operations (
  id uuid PRIMARY KEY,
  vault_id uuid NOT NULL REFERENCES vaults(vault_id) ON DELETE CASCADE,
  owner_device_id uuid NOT NULL,
  worker_device_id uuid NOT NULL,
  state text NOT NULL CHECK (state IN ('prepared', 'activated', 'completed', 'revoked')),
  cleanup_pending boolean NOT NULL DEFAULT false,
  activation_fingerprint bytea CHECK (activation_fingerprint IS NULL OR octet_length(activation_fingerprint) = 32),
  completion_fingerprint bytea CHECK (completion_fingerprint IS NULL OR octet_length(completion_fingerprint) = 32),
  created_at timestamptz NOT NULL DEFAULT now(),
  expires_at timestamptz NOT NULL DEFAULT (now() + interval '300 seconds'),
  FOREIGN KEY (vault_id, owner_device_id) REFERENCES devices(vault_id, device_id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX connector_operations_live_owner_idx ON connector_operations(vault_id, owner_device_id) WHERE state IN ('prepared', 'activated');

ALTER TABLE connector_devices ENABLE ROW LEVEL SECURITY;
ALTER TABLE connector_operations ENABLE ROW LEVEL SECURITY;
CREATE POLICY community_connector_devices_scope ON connector_devices
  USING (vault_id::text = nullif(current_setting('peppy.vault_id', true), ''))
  WITH CHECK (vault_id::text = nullif(current_setting('peppy.vault_id', true), ''));
CREATE POLICY community_connector_operations_scope ON connector_operations
  USING (vault_id::text = nullif(current_setting('peppy.vault_id', true), ''))
  WITH CHECK (vault_id::text = nullif(current_setting('peppy.vault_id', true), ''));
REVOKE ALL ON TABLE connector_devices, connector_operations FROM PUBLIC;

-- Durable cleanup obligations. Rows are maintenance-only and deliberately carry no foreign key to
-- vaults, devices or operations: a vault deletion cascades into the before-delete triggers below,
-- and the obligation must outlive the rows that created it until the worker acknowledges.
CREATE TABLE connector_cleanup_jobs (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  vault_id uuid NOT NULL,
  worker_device_id uuid NOT NULL,
  operation_id uuid,
  owner_device_id uuid,
  revoke_device boolean NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  attempts integer NOT NULL DEFAULT 0,
  last_attempt_at timestamptz,
  CHECK ((operation_id IS NULL) = (owner_device_id IS NULL)),
  CHECK (operation_id IS NOT NULL OR revoke_device)
);

DO $$
DECLARE schema_name text := current_schema();
BEGIN
  EXECUTE format($function$
    CREATE FUNCTION %I.connector_devices_enqueue_cleanup_before_delete() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER
    SET search_path TO pg_catalog, pg_temp
    AS $body$
    BEGIN
      INSERT INTO %I.connector_cleanup_jobs(vault_id, worker_device_id, revoke_device)
      VALUES (OLD.vault_id, OLD.device_id, true);
      RETURN OLD;
    END;
    $body$
  $function$, schema_name, schema_name);
  EXECUTE format(
    'CREATE TRIGGER connector_devices_enqueue_cleanup_before_delete BEFORE DELETE ON %I.connector_devices FOR EACH ROW EXECUTE FUNCTION %I.connector_devices_enqueue_cleanup_before_delete()',
    schema_name, schema_name
  );
  -- A prepared claimant has no installed device yet, so only its cancel is owed. Activated and
  -- revoked-with-pending operations may have installed one, so their device revoke is owed too.
  EXECUTE format($function$
    CREATE FUNCTION %I.connector_operations_enqueue_cleanup_before_delete() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER
    SET search_path TO pg_catalog, pg_temp
    AS $body$
    BEGIN
      IF OLD.state <> 'completed' OR OLD.cleanup_pending THEN
        INSERT INTO %I.connector_cleanup_jobs(vault_id, worker_device_id, operation_id, owner_device_id, revoke_device)
        VALUES (OLD.vault_id, OLD.worker_device_id, OLD.id, OLD.owner_device_id, OLD.state <> 'prepared' OR OLD.cleanup_pending);
      END IF;
      RETURN OLD;
    END;
    $body$
  $function$, schema_name, schema_name);
  EXECUTE format(
    'CREATE TRIGGER connector_operations_enqueue_cleanup_before_delete BEFORE DELETE ON %I.connector_operations FOR EACH ROW EXECUTE FUNCTION %I.connector_operations_enqueue_cleanup_before_delete()',
    schema_name, schema_name
  );
  EXECUTE format('REVOKE ALL ON TABLE %I.connector_cleanup_jobs FROM PUBLIC', schema_name);
  EXECUTE format('REVOKE ALL ON FUNCTION %I.connector_devices_enqueue_cleanup_before_delete() FROM PUBLIC', schema_name);
  EXECUTE format('REVOKE ALL ON FUNCTION %I.connector_operations_enqueue_cleanup_before_delete() FROM PUBLIC', schema_name);
END;
$$;
