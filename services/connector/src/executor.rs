//! Outbound send executor (ADR §6). Each pass first records any bridge outcome that could not be
//! recorded earlier, then lists the requests this connector may attempt, takes the one permit per
//! request, sends it through the bridge, and holds and records the result. A request is never sent
//! twice: the permit is durable before the bridge sees the frame, and any failure after that point
//! records `unknown` or keeps the held outcome for a later attempt to record.

use std::time::Duration;

use peppy_client_core::{
    Client, Error,
    networks::{payload::NetworkSendOutcome, send::NetworkSendBegin},
};
use tokio::time::timeout;

use crate::bridge::BridgeSupervisor;
use crate::bridge_protocol::{Send, SendOutcome};

/// Requests listed per pass. A pass that finds more leaves the rest for the next pass.
pub const SEND_BATCH: usize = 16;
/// How long a sent frame may wait for its result before the outcome is recorded as `unknown`.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// A bridge outcome waiting to be recorded on the desktop-visible ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldResult {
    pub request_id: String,
    pub outcome: NetworkSendOutcome,
    pub remote_id: Option<String>,
}

/// The executor's storage: the client that owns the requests, and a durable hold for bridge
/// outcomes whose recording failed. A held outcome survives a restart.
pub trait ResultStore {
    fn client(&self) -> &Client;

    /// Records the terminal result of an attempt this connector owns.
    fn record(
        &self,
        request_id: &str,
        outcome: NetworkSendOutcome,
        remote_id: Option<&str>,
    ) -> Result<(), Error> {
        self.client()
            .record_network_send_result(request_id, outcome, None, remote_id)
    }

    /// Persists a bridge outcome before it is recorded. `false` when it could not be persisted.
    fn hold(&self, held: &HeldResult) -> bool;

    /// The outcomes held and not yet recorded.
    fn held(&self) -> Vec<HeldResult>;

    /// Drops a held outcome once it is recorded.
    fn release(&self, request_id: &str);
}

/// Records every held outcome, releasing each one that is recorded.
pub fn flush_held_results(store: &impl ResultStore) {
    for held in store.held() {
        record_held(store, &held);
    }
}

/// Takes one attempt for each sendable request while `gate_open` holds and the bridge is
/// connected. Returns how many requests reached the bridge. The caller holds the vault work lock
/// and checks the capability gate before the call.
pub async fn send_pass(
    store: &impl ResultStore,
    bridge: &BridgeSupervisor,
    gate_open: impl Fn() -> bool,
) -> usize {
    send_pass_within(store, bridge, gate_open, SEND_TIMEOUT).await
}

/// `send_pass` with the result wait bounded by `wait`. A test seam; production uses `send_pass`.
#[doc(hidden)]
pub async fn send_pass_within(
    store: &impl ResultStore,
    bridge: &BridgeSupervisor,
    gate_open: impl Fn() -> bool,
    wait: Duration,
) -> usize {
    flush_held_results(store);
    let requests = match store.client().sendable_network_send_requests(SEND_BATCH) {
        Ok(requests) => requests,
        Err(error) => {
            tracing::warn!(error = %error, "listing sendable network requests failed");
            return 0;
        }
    };
    let mut sent = 0;
    for request_id in requests {
        // The gate is read before every permit, so a request is never begun while closed.
        if !gate_open() || !bridge.connected() {
            break;
        }
        if attempt(store, bridge, &request_id, wait).await {
            sent += 1;
        }
    }
    sent
}

/// Begins one attempt, sends it, and holds and records the result. Returns true when the frame was
/// handed to the bridge. A refused or already-attempted request is never sent.
async fn attempt(
    store: &impl ResultStore,
    bridge: &BridgeSupervisor,
    request_id: &str,
    wait: Duration,
) -> bool {
    let client = store.client();
    let job = match client.begin_network_send_attempt(request_id) {
        Ok(NetworkSendBegin::Begin(job)) => job,
        Ok(NetworkSendBegin::Refused(_) | NetworkSendBegin::AlreadyAttempted) => return false,
        Err(error) => {
            tracing::warn!(error = %error, "beginning a network send attempt failed");
            return false;
        }
    };
    // The permit is already taken, so an unresolvable quote is recorded as a failure and never sent.
    let reply_to_ref = match job.reply_to_message_id {
        None => None,
        Some(message_id) => {
            match client.network_message_remote_ref(job.conversation_id, message_id) {
                Ok(Some((_, remote_id))) => Some(remote_id),
                _ => {
                    tracing::warn!("network reply target is not stored; send recorded as failed");
                    finish(store, request_id, NetworkSendOutcome::Failed, None);
                    return false;
                }
            }
        }
    };
    let frame = Send {
        request_id: job.request_id,
        network: job.network,
        account_id: job.account_id,
        conversation_ref: job.conversation_ref,
        text: job.body,
        reply_to_ref,
    };
    let (outcome, remote_id) = match timeout(wait, bridge.send(frame)).await {
        Ok(Ok(result)) => match result.outcome {
            SendOutcome::Sent => (NetworkSendOutcome::Sent, result.remote_id),
            SendOutcome::Failed => {
                tracing::warn!(code = ?result.error_code, "network send failed");
                (NetworkSendOutcome::Failed, None)
            }
            SendOutcome::Unknown => (NetworkSendOutcome::Unknown, None),
        },
        // The frame may have left the connector: the outcome is unknown, never a resend.
        Ok(Err(error)) => {
            tracing::warn!(error = %error, "network send interrupted; recording unknown");
            (NetworkSendOutcome::Unknown, None)
        }
        Err(_) => {
            tracing::warn!("network send timed out; recording unknown");
            (NetworkSendOutcome::Unknown, None)
        }
    };
    finish(store, request_id, outcome, remote_id);
    true
}

/// Holds the bridge outcome, then records it. A failed record leaves the hold for a later pass.
fn finish(
    store: &impl ResultStore,
    request_id: &str,
    outcome: NetworkSendOutcome,
    remote_id: Option<String>,
) {
    let held = HeldResult {
        request_id: request_id.to_owned(),
        outcome,
        remote_id,
    };
    if !store.hold(&held) {
        tracing::error!("holding a network send outcome failed; recording it directly");
    }
    record_held(store, &held);
}

/// Records one held outcome and releases it. Returns false when recording failed, and the hold
/// stays for the next pass.
fn record_held(store: &impl ResultStore, held: &HeldResult) -> bool {
    match store.record(&held.request_id, held.outcome, held.remote_id.as_deref()) {
        Ok(()) => {
            store.release(&held.request_id);
            true
        }
        Err(error) => {
            tracing::warn!(error = %error, "recording a network send result failed; will retry");
            false
        }
    }
}
