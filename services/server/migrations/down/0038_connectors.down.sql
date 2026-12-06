DO $$
DECLARE
  schema_name text := current_schema();
  has_outstanding_state boolean;
  previous_row_security text := current_setting('row_security');
BEGIN
  -- Block vault cascades and connector/device writes until inspection and drops commit.
  EXECUTE format('LOCK TABLE %I.vaults, %I.devices, %I.connector_operations, %I.connector_devices, %I.connector_cleanup_jobs IN ACCESS EXCLUSIVE MODE',
    schema_name, schema_name, schema_name, schema_name, schema_name);
  -- Error rather than silently inspect only the rows visible under an RLS policy.
  PERFORM set_config('row_security', 'off', true);
  EXECUTE format(
    'SELECT EXISTS (SELECT 1 FROM %1$I.connector_cleanup_jobs)
       OR EXISTS (SELECT 1 FROM %1$I.connector_operations WHERE state IN (''prepared'', ''activated'') OR cleanup_pending)
       OR EXISTS (SELECT 1 FROM %1$I.connector_devices c
                  JOIN %1$I.devices d USING (vault_id, device_id)
                  WHERE c.cleanup_pending OR d.revoked_at IS NULL)',
    schema_name) INTO has_outstanding_state;
  PERFORM set_config('row_security', previous_row_security, true);
  IF has_outstanding_state THEN
    RAISE EXCEPTION 'cannot roll back connectors while active state or cleanup work exists';
  END IF;

  EXECUTE format('DROP TABLE %I.connector_operations', schema_name);
  EXECUTE format('DROP TABLE %I.connector_devices', schema_name);
  EXECUTE format('DROP FUNCTION %I.connector_operations_enqueue_cleanup_before_delete()', schema_name);
  EXECUTE format('DROP FUNCTION %I.connector_devices_enqueue_cleanup_before_delete()', schema_name);
  EXECUTE format('DROP TABLE %I.connector_cleanup_jobs', schema_name);
END $$;
