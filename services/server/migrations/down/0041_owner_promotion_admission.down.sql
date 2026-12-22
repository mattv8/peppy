DELETE FROM instance_admission_sources WHERE operation = 'promote-owner';
ALTER TABLE instance_admission_sources DROP CONSTRAINT instance_admission_sources_operation_check;
ALTER TABLE instance_admission_sources ADD CONSTRAINT instance_admission_sources_operation_check
  CHECK (operation IN ('claim', 'claim-replay', 'login', 'create-vault', 'vault-request', 'phone-claim', 'computer-status', 'computer-confirm', 'manual-challenge', 'manual-proof'));
