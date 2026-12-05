//! Outbound network sends (ADR §6, A5, B2, C9): queueing, the one connector attempt, results,
//! reopen as `unknown`, refusals, replay, two devices and the outgoing message projection.
mod common;

use common::*;
use peppy_client_core::networks::payload::{
    NetworkAccountStatus, NetworkConversation, NetworkConversationKind, NetworkDirection,
    NetworkMessage, NetworkPlaceholder, NetworkSendOutcome, NetworkSendRefusal,
    network_conversation_id, network_message_id,
};
use peppy_client_core::networks::send::NetworkSendBegin;
use rusqlite::{Connection, params};
use tempfile::TempDir;
use uuid::Uuid;

fn raw(path: &std::path::Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
    connection
        .execute_batch(&format!(
            "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;"
        ))
        .unwrap();
    connection
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn conversation(
    account: &str,
    remote: &str,
    title: &str,
    updated_at_ms: i64,
) -> NetworkConversation {
    NetworkConversation {
        conversation_id: network_conversation_id("whatsapp", account, remote),
        network: "whatsapp".into(),
        account_id: account.into(),
        remote_ref: remote.into(),
        kind: NetworkConversationKind::Direct,
        title: title.into(),
        participants: Vec::new(),
        ephemeral_timer_s: None,
        updated_at_ms,
    }
}

fn outgoing(
    conversation: &NetworkConversation,
    remote_id: &str,
    body: &str,
    sent_at_ms: i64,
    request: Uuid,
) -> NetworkMessage {
    NetworkMessage {
        message_id: network_message_id(
            &conversation.network,
            &conversation.account_id,
            &conversation.remote_ref,
            remote_id,
        ),
        conversation_id: conversation.conversation_id,
        conversation_ref: conversation.remote_ref.clone(),
        network: conversation.network.clone(),
        account_id: conversation.account_id.clone(),
        remote_id: remote_id.into(),
        request_id: Some(request),
        direction: NetworkDirection::Outgoing,
        sender_ref: "me".into(),
        sender_name: None,
        body: body.into(),
        reply_to_remote_id: None,
        sent_at_ms,
        attachments: Vec::new(),
        placeholder: NetworkPlaceholder::None,
        imported: false,
    }
}

/// A desktop that registers the connector, a connector device, and a requesting peer. Both the
/// connector and the peer have the conversation.
struct Fixture {
    dir: TempDir,
    vault: Vault,
    connector_cfg: peppy_client_core::ClientConfig,
    peer_cfg: peppy_client_core::ClientConfig,
    server: Server,
    connector: Client,
    peer: Client,
    conversation: NetworkConversation,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let vault = Vault::new();
        let desktop_cfg = config(&dir, "desktop", &vault);
        let connector_cfg = config(&dir, "connector", &vault);
        let peer_cfg = config(&dir, "peer", &vault);
        let desktop = unlocked(&desktop_cfg, &vault);
        let connector = unlocked(&connector_cfg, &vault);
        let peer = unlocked(&peer_cfg, &vault);
        let mut server = Server::default();

        desktop
            .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
            .unwrap();
        server.upload(&desktop);
        server.sync(&connector);
        server.sync(&peer);
        assert!(
            connector
                .publish_network_account_state(
                    "whatsapp",
                    "acct",
                    "Me",
                    NetworkAccountStatus::Connected,
                    10
                )
                .unwrap()
        );
        let conversation = conversation("acct", "chat", "Alice", 20);
        assert!(
            connector
                .capture_network_conversation(conversation.clone())
                .unwrap()
        );
        server.upload(&connector);
        server.sync(&peer);
        Self {
            dir,
            vault,
            connector_cfg,
            peer_cfg,
            server,
            connector,
            peer,
            conversation,
        }
    }

    fn queue(&self, body: &str) -> String {
        self.peer
            .queue_network_send(&self.conversation.conversation_id.to_string(), body, None)
            .unwrap()
    }

    /// Uploads the peer's outbox and delivers it to the connector.
    fn deliver_requests(&mut self) {
        self.server.upload(&self.peer);
        self.server.sync(&self.connector);
    }

    fn connector_db(&self) -> Connection {
        raw(&self.connector_cfg.database_path)
    }

    fn peer_db(&self) -> Connection {
        raw(&self.peer_cfg.database_path)
    }
}

fn request_row(connection: &Connection, request: &str) -> (String, Option<String>, Option<String>) {
    connection
        .query_row(
            "SELECT state,refusal,remote_id FROM network_send_requests WHERE request_id=?",
            [request],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

fn attempt_count(connection: &Connection, request: &str) -> i64 {
    connection
        .query_row(
            "SELECT COUNT(*) FROM network_send_attempts WHERE request_id=?",
            [request],
            |row| row.get(0),
        )
        .unwrap()
}

fn result_outcomes(client: &Client, vault: &Vault, request: &str) -> Vec<String> {
    decrypted_outbox(client, vault)
        .iter()
        .filter(|value| value["kind"] == "network_send_result" && value["request_id"] == request)
        .map(|value| value["outcome"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn queue_validates_the_conversation_the_account_and_the_connector() {
    let f = Fixture::new();
    let conversation = f.conversation.conversation_id.to_string();
    let unknown = network_conversation_id("whatsapp", "acct", "missing").to_string();
    assert!(f.peer.queue_network_send(&unknown, "hi", None).is_err());
    assert!(f.peer.queue_network_send(&conversation, "", None).is_err());
    assert!(
        f.peer
            .queue_network_send(&conversation, &"x".repeat(4097), None)
            .is_err()
    );
    // The connector never queues a send to itself.
    assert!(
        f.connector
            .queue_network_send(&conversation, "hi", None)
            .is_err()
    );
    assert!(f.peer.queue_network_send(&conversation, "hi", None).is_ok());
}

#[test]
fn a_queued_send_is_sending_under_the_active_epoch_and_enqueued() {
    let f = Fixture::new();
    let request = f.queue("hello");
    let row: (String, i64) = f
        .peer_db()
        .query_row(
            "SELECT state,key_epoch FROM network_send_requests WHERE request_id=?",
            [&request],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(row, ("sending".to_owned(), 1));
    let queued = decrypted_outbox(&f.peer, &f.vault)
        .into_iter()
        .find(|value| value["kind"] == "network_send_request" && value["request_id"] == request)
        .expect("the request is enqueued");
    assert_eq!(queued["body"], "hello");
    assert_eq!(queued["conversation_ref"], "chat");
    assert_eq!(
        queued["connector_device_id"],
        f.connector_cfg.device_id.to_string()
    );
}

#[test]
fn a_request_applies_without_its_conversation_row_and_begin_refuses_it() {
    let mut f = Fixture::new();
    f.connector_db()
        .execute(
            "DELETE FROM network_conversations WHERE conversation_id=?",
            [f.conversation.conversation_id.to_string()],
        )
        .unwrap();
    let request = f.queue("hello");
    f.deliver_requests();
    assert_eq!(
        f.connector_db()
            .query_row(
                "SELECT COUNT(*) FROM network_send_requests WHERE request_id=?",
                [&request],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        1
    );
    assert_eq!(
        f.connector.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::Refused(NetworkSendRefusal::ConversationUnavailable)
    );
    assert_eq!(
        request_row(&f.connector_db(), &request),
        (
            "not_sent".to_owned(),
            Some("conversation_unavailable".to_owned()),
            None
        )
    );
}

#[test]
fn begin_takes_one_permit_and_a_replayed_request_gets_no_second_one() {
    let mut f = Fixture::new();
    let request = f.queue("hello");
    f.deliver_requests();
    let NetworkSendBegin::Begin(job) = f.connector.begin_network_send_attempt(&request).unwrap()
    else {
        panic!("the connector takes the first attempt");
    };
    assert_eq!(job.request_id, request.parse::<Uuid>().unwrap());
    assert_eq!(job.body, "hello");
    assert_eq!(job.conversation_ref, "chat");
    assert_eq!(job.connector_device_id, f.connector_cfg.device_id);
    assert_eq!(
        f.connector.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::AlreadyAttempted
    );
    // Redelivering the same envelopes (a replay) changes nothing.
    f.server.redeliver(&f.connector);
    assert_eq!(
        f.connector.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::AlreadyAttempted
    );
    let db = f.connector_db();
    assert_eq!(attempt_count(&db, &request), 1);
    let unfinished: Option<i64> = db
        .query_row(
            "SELECT finished_at_ms FROM network_send_attempts WHERE request_id=?",
            [&request],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(unfinished, None, "the attempt is open until its result");
}

#[test]
fn only_the_registered_connector_takes_the_permit_on_every_device() {
    let mut f = Fixture::new();
    let request = f.queue("hello");
    f.deliver_requests();
    let bystander_cfg = config(&f.dir, "bystander", &f.vault);
    let bystander = unlocked(&bystander_cfg, &f.vault);
    f.server.sync(&bystander);

    assert_eq!(
        bystander.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::Refused(NetworkSendRefusal::Rejected)
    );
    assert_eq!(
        f.peer.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::Refused(NetworkSendRefusal::Rejected)
    );
    assert_eq!(attempt_count(&f.peer_db(), &request), 0);
    assert_eq!(
        request_row(&raw(&bystander_cfg.database_path), &request).0,
        "sending",
        "a refusal by another device publishes no result"
    );
    assert!(matches!(
        f.connector.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::Begin(_)
    ));
}

#[test]
fn a_connector_restart_mid_attempt_settles_unknown_and_never_retries() {
    let mut f = Fixture::new();
    let request = f.queue("hello");
    f.deliver_requests();
    assert!(matches!(
        f.connector.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::Begin(_)
    ));
    // The process dies after the attempt is durable and before any result.
    drop(std::mem::replace(
        &mut f.connector,
        unlocked(&f.connector_cfg, &f.vault),
    ));
    // Startup settles the attempt left open by the earlier process, before any new begin.
    assert!(f.connector.pending_network_send_jobs().unwrap().is_empty());
    assert_eq!(
        f.connector.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::AlreadyAttempted
    );
    assert_eq!(
        request_row(&f.connector_db(), &request),
        ("unknown".to_owned(), None, None)
    );
    assert_eq!(
        result_outcomes(&f.connector, &f.vault, &request),
        vec!["unknown".to_owned()]
    );
}

#[test]
fn a_snapshot_or_restored_request_is_refused_and_never_attempted() {
    let mut f = Fixture::new();
    let request = f.queue("hello");
    f.deliver_requests();
    f.connector_db()
        .execute(
            "UPDATE network_send_requests SET from_snapshot=1 WHERE request_id=?",
            [&request],
        )
        .unwrap();
    assert_eq!(
        f.connector.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::Refused(NetworkSendRefusal::Expired)
    );
    assert_eq!(attempt_count(&f.connector_db(), &request), 0);
    assert_eq!(request_row(&f.connector_db(), &request).0, "sending");
}

#[test]
fn a_live_request_gets_no_permit_after_the_connector_is_restored() {
    let mut f = Fixture::new();
    let before = f.queue("before restore");
    let live = f.queue("live");
    f.deliver_requests();
    assert!(matches!(
        f.connector.begin_network_send_attempt(&before).unwrap(),
        NetworkSendBegin::Begin(_)
    ));
    // The real restore marker, set through the restore API.
    f.connector.mark_restored_gateway().unwrap();
    assert_eq!(
        f.connector.begin_network_send_attempt(&live).unwrap(),
        NetworkSendBegin::Refused(NetworkSendRefusal::Expired)
    );
    assert_eq!(attempt_count(&f.connector_db(), &live), 0);
    assert_eq!(request_row(&f.connector_db(), &live).0, "sending");
    // An attempt taken before the restore still reports its state.
    assert_eq!(
        f.connector.begin_network_send_attempt(&before).unwrap(),
        NetworkSendBegin::AlreadyAttempted
    );
    // Startup settles the live request unknown, because an earlier incarnation may have sent it.
    f.connector.pending_network_send_jobs().unwrap();
    assert_eq!(
        request_row(&f.connector_db(), &live),
        ("unknown".to_owned(), None, None)
    );
    f.server.upload(&f.connector);
    f.server.sync(&f.peer);
    assert_eq!(request_row(&f.peer_db(), &live).0, "unknown");
}

#[test]
fn a_snapshot_request_for_this_connector_settles_unknown_once_and_others_stay_open() {
    let mut f = Fixture::new();
    let mine = f.queue("from snapshot");
    let other = f.queue("another connector");
    f.deliver_requests();
    // A restored connector holds a pending request with no result. An earlier incarnation may
    // already have sent it, so the outcome is unknown, never not_sent.
    let db = f.connector_db();
    db.execute(
        "UPDATE network_send_requests SET from_snapshot=1 WHERE request_id=?",
        [&mine],
    )
    .unwrap();
    db.execute(
        "UPDATE network_send_requests SET from_snapshot=1,connector_device_id=? WHERE request_id=?",
        rusqlite::params![DeviceId::new().to_string(), other],
    )
    .unwrap();
    drop(db);

    assert!(f.connector.pending_network_send_jobs().unwrap().is_empty());
    assert_eq!(
        request_row(&f.connector_db(), &mine),
        ("unknown".to_owned(), None, None)
    );
    assert_eq!(
        result_outcomes(&f.connector, &f.vault, &mine),
        vec!["unknown".to_owned()]
    );
    assert_eq!(request_row(&f.connector_db(), &other).0, "sending");
    assert!(result_outcomes(&f.connector, &f.vault, &other).is_empty());

    // A second call publishes nothing for the request.
    assert!(f.connector.pending_network_send_jobs().unwrap().is_empty());
    assert_eq!(
        result_outcomes(&f.connector, &f.vault, &mine),
        vec!["unknown".to_owned()]
    );

    // The requester applies the result and leaves `sending`.
    f.server.upload(&f.connector);
    f.server.sync(&f.peer);
    assert_eq!(request_row(&f.peer_db(), &mine).0, "unknown");
}

#[test]
fn expired_future_dated_and_retired_epoch_requests_settle_not_sent() {
    let mut f = Fixture::new();
    let expired = f.queue("expired");
    let future = f.queue("future");
    let retired = f.queue("retired");
    let fine = f.queue("fine");
    f.deliver_requests();
    let db = f.connector_db();
    db.execute(
        "UPDATE network_send_requests SET requested_at_ms=? WHERE request_id=?",
        rusqlite::params![now_ms() - 700_000, expired],
    )
    .unwrap();
    db.execute(
        "UPDATE network_send_requests SET requested_at_ms=? WHERE request_id=?",
        rusqlite::params![now_ms() + 300_000, future],
    )
    .unwrap();
    db.execute(
        "UPDATE network_send_requests SET key_epoch=2 WHERE request_id=?",
        [&retired],
    )
    .unwrap();
    drop(db);

    assert_eq!(
        f.connector.pending_network_send_jobs().unwrap(),
        vec![fine.clone()]
    );
    for request in [&expired, &future, &retired] {
        assert_eq!(
            request_row(&f.connector_db(), request),
            ("not_sent".to_owned(), Some("expired".to_owned()), None)
        );
        assert_eq!(
            result_outcomes(&f.connector, &f.vault, request),
            vec!["not_sent".to_owned()]
        );
        assert_eq!(
            f.connector.begin_network_send_attempt(request).unwrap(),
            NetworkSendBegin::Refused(NetworkSendRefusal::Expired)
        );
        assert_eq!(attempt_count(&f.connector_db(), request), 0);
    }
    assert!(matches!(
        f.connector.begin_network_send_attempt(&fine).unwrap(),
        NetworkSendBegin::Begin(_)
    ));
}

#[test]
fn an_account_that_is_no_longer_connected_refuses_with_account_unavailable() {
    let mut f = Fixture::new();
    let request = f.queue("hello");
    f.deliver_requests();
    assert!(
        f.connector
            .publish_network_account_state(
                "whatsapp",
                "acct",
                "Me",
                NetworkAccountStatus::LoggedOut,
                30
            )
            .unwrap()
    );
    assert_eq!(
        f.connector.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::Refused(NetworkSendRefusal::AccountUnavailable)
    );
    assert_eq!(
        request_row(&f.connector_db(), &request),
        (
            "not_sent".to_owned(),
            Some("account_unavailable".to_owned()),
            None
        )
    );
    assert_eq!(attempt_count(&f.connector_db(), &request), 0);
}

#[test]
fn a_missing_own_capability_waits_without_an_attempt_or_a_result() {
    let mut f = Fixture::new();
    let request = f.queue("hello");
    f.deliver_requests();
    f.connector_db()
        .execute(
            "DELETE FROM network_capabilities WHERE device_id=?",
            [f.connector_cfg.device_id.to_string()],
        )
        .unwrap();
    assert_eq!(
        f.connector.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::Refused(NetworkSendRefusal::Busy)
    );
    assert_eq!(
        request_row(&f.connector_db(), &request),
        ("sending".to_owned(), None, None)
    );
    assert_eq!(attempt_count(&f.connector_db(), &request), 0);
}

#[test]
fn a_result_is_published_once_and_only_for_an_attempt_the_connector_owns() {
    let mut f = Fixture::new();
    let request = f.queue("hello");
    f.deliver_requests();
    assert!(
        f.connector
            .record_network_send_result(&request, NetworkSendOutcome::Sent, None, Some("wamid-1"))
            .is_err(),
        "a result needs an attempt"
    );
    assert!(matches!(
        f.connector.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::Begin(_)
    ));
    assert!(
        f.connector
            .record_network_send_result(&request, NetworkSendOutcome::NotSent, None, None)
            .is_err(),
        "a not_sent result names its refusal"
    );
    f.connector
        .record_network_send_result(&request, NetworkSendOutcome::Sent, None, Some("wamid-1"))
        .unwrap();
    f.connector
        .record_network_send_result(&request, NetworkSendOutcome::Failed, None, None)
        .unwrap();
    assert_eq!(
        request_row(&f.connector_db(), &request),
        ("sent".to_owned(), None, Some("wamid-1".to_owned()))
    );
    assert_eq!(
        result_outcomes(&f.connector, &f.vault, &request),
        vec!["sent".to_owned()]
    );
}

#[test]
fn an_outgoing_message_projects_the_linked_request_status() {
    let mut f = Fixture::new();
    let request = f.queue("hello");
    f.deliver_requests();
    assert!(matches!(
        f.connector.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::Begin(_)
    ));
    let request_id: Uuid = request.parse().unwrap();
    assert!(
        f.connector
            .capture_network_message(outgoing(
                &f.conversation,
                "wamid-2",
                "hello",
                40,
                request_id
            ))
            .unwrap()
    );
    f.server.upload(&f.connector);
    f.server.sync(&f.peer);

    let page = f
        .peer
        .network_messages_page(f.conversation.conversation_id, None, 10)
        .unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].direction, NetworkDirection::Outgoing);
    assert_eq!(page[0].body, "hello");
    assert_eq!(page[0].request_id, Some(request_id));
    assert_eq!(page[0].send_state.as_deref(), Some("sent"));
    assert_eq!(page[0].send_refusal, None);
}

#[test]
fn the_connector_lists_only_its_open_unattempted_unexpired_requests_oldest_first() {
    let mut f = Fixture::new();
    let first = f.queue("first");
    let second = f.queue("second");
    let third = f.queue("third");
    f.deliver_requests();

    assert_eq!(
        f.connector.sendable_network_send_requests(10).unwrap(),
        vec![first.clone(), second.clone(), third.clone()]
    );
    assert_eq!(
        f.connector.sendable_network_send_requests(2).unwrap(),
        vec![first.clone(), second.clone()],
        "the limit caps the list"
    );
    assert!(matches!(
        f.connector.begin_network_send_attempt(&first).unwrap(),
        NetworkSendBegin::Begin(_)
    ));
    assert_eq!(
        f.connector.sendable_network_send_requests(10).unwrap(),
        vec![second.clone(), third.clone()],
        "an attempted request is not listed again"
    );
    // Requests this connector must never attempt are not listed.
    let db = f.connector_db();
    db.execute(
        "UPDATE network_send_requests SET from_snapshot=1 WHERE request_id=?",
        [&second],
    )
    .unwrap();
    db.execute(
        "UPDATE network_send_requests SET requested_at_ms=? WHERE request_id=?",
        params![now_ms() - 700_000, third],
    )
    .unwrap();
    assert!(
        f.connector
            .sendable_network_send_requests(10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_device_that_is_not_the_connector_lists_no_requests() {
    let mut f = Fixture::new();
    f.queue("hello");
    f.deliver_requests();
    assert!(
        f.peer
            .sendable_network_send_requests(10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_stored_message_resolves_to_its_conversation_ref_and_remote_id_within_its_conversation() {
    let f = Fixture::new();
    let message = outgoing(&f.conversation, "m-1", "hi", now_ms(), Uuid::new_v4());
    let message_id = message.message_id;
    f.connector.capture_network_message(message).unwrap();

    assert_eq!(
        f.connector
            .network_message_remote_ref(f.conversation.conversation_id, message_id)
            .unwrap(),
        Some(("chat".to_owned(), "m-1".to_owned()))
    );
    let elsewhere = conversation("acct", "other", "Bob", 20);
    assert_eq!(
        f.connector
            .network_message_remote_ref(elsewhere.conversation_id, message_id)
            .unwrap(),
        None,
        "a message is only resolved inside its own conversation"
    );
    let unknown = network_message_id("whatsapp", "acct", "chat", "m-404");
    assert_eq!(
        f.connector
            .network_message_remote_ref(f.conversation.conversation_id, unknown)
            .unwrap(),
        None
    );
}

#[test]
fn an_expired_unattempted_request_settles_not_sent_on_the_next_pass_without_a_restart() {
    let mut f = Fixture::new();
    let request = f.queue("late");
    f.deliver_requests();
    f.connector_db()
        .execute(
            "UPDATE network_send_requests SET requested_at_ms=? WHERE request_id=?",
            params![now_ms() - 700_000, request],
        )
        .unwrap();

    assert!(
        f.connector
            .sendable_network_send_requests(10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        result_outcomes(&f.connector, &f.vault, &request),
        vec!["not_sent".to_owned()],
        "the first pass publishes the expiry"
    );
    assert!(
        f.connector
            .sendable_network_send_requests(10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        result_outcomes(&f.connector, &f.vault, &request),
        vec!["not_sent".to_owned()],
        "a second pass publishes nothing more"
    );
    f.server.upload(&f.connector);
    f.server.sync(&f.peer);
    assert_eq!(
        request_row(&f.peer_db(), &request),
        ("not_sent".to_owned(), Some("expired".to_owned()), None)
    );
}

#[test]
fn an_attempted_request_is_never_settled_as_expired() {
    let mut f = Fixture::new();
    let request = f.queue("in flight");
    f.deliver_requests();
    assert!(matches!(
        f.connector.begin_network_send_attempt(&request).unwrap(),
        NetworkSendBegin::Begin(_)
    ));
    f.connector_db()
        .execute(
            "UPDATE network_send_requests SET requested_at_ms=? WHERE request_id=?",
            params![now_ms() - 700_000, request],
        )
        .unwrap();

    assert!(
        f.connector
            .sendable_network_send_requests(10)
            .unwrap()
            .is_empty()
    );
    assert!(result_outcomes(&f.connector, &f.vault, &request).is_empty());
    assert_eq!(request_row(&f.connector_db(), &request).0, "sending");
}
