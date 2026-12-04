use crate::{Client, Error, RcsProviderRow, RcsProviderRowRoute, Store};
#[cfg(test)]
use crate::{Ctx, Envelope, Opened, PrivatePayload, open_payload};
use std::sync::MutexGuard;

#[doc(hidden)]
pub struct StoreLockForTest<'a>(MutexGuard<'a, Store>);

impl Drop for StoreLockForTest<'_> {
    fn drop(&mut self) {
        let _ = &self.0;
    }
}

impl Client {
    #[doc(hidden)]
    pub fn route_rcs_provider_row_at(
        &self,
        row: RcsProviderRow,
        now_ms: i64,
    ) -> Result<RcsProviderRowRoute, Error> {
        self.route_rcs_provider_row_result_at(row, move || now_ms)
            .map(|result| result.route)
    }

    #[doc(hidden)]
    pub fn hold_store_lock_for_test(&self) -> Result<StoreLockForTest<'_>, Error> {
        self.lock().map(StoreLockForTest)
    }

    /// Queued outbox envelopes that are not this device's `network_records_capability` record
    /// (published once per device and epoch at unlock, ADR A4). Tests that count the user's own
    /// records use this so the capability record does not change their expectations.
    #[cfg(test)]
    pub(crate) fn pending_outbox_without_capability(&self) -> Result<Vec<Envelope>, Error> {
        let envelopes = self.pending_outbox()?;
        let mut guard = self.lock()?;
        let (_, ctx) = guard.parts();
        Ok(envelopes
            .into_iter()
            .filter(|envelope| !is_capability_envelope(&ctx, envelope))
            .collect())
    }
}

#[cfg(test)]
fn is_capability_payload(payload: &PrivatePayload) -> bool {
    matches!(payload, PrivatePayload::NetworkRecordsCapability(_))
}

#[cfg(test)]
pub(crate) fn is_capability_envelope(ctx: &Ctx, envelope: &Envelope) -> bool {
    matches!(
        open_payload(ctx, envelope),
        Ok(Opened::Payload(payload)) if is_capability_payload(&payload)
    )
}
