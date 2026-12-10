//! Performance & equivalence regression tests for single-lock conversation projections,
//! additive SQLite covering indexes, statement/page caching, and trigger-gated contact refresh.

use crate::common::*;
use peppy_client_core::networks::payload::{
    NetworkAccountStatus, NetworkConversation, NetworkConversationKind, NetworkDirection,
    NetworkMessage, NetworkParticipant, NetworkPlaceholder, network_conversation_id,
    network_message_id,
};
use peppy_crypto::{KeyPurpose, PurposeKey, derive_purpose_key, derive_root_key, encrypt};
use serde_json::{Value, json};
use tempfile::TempDir;

fn sealed_event(
    vault: &Vault,
    key: &PurposeKey,
    producer: DeviceId,
    sequence: u64,
    payload: PrivatePayload,
) -> Envelope {
    let mut envelope = Envelope {
        owner_only: false,
        protocol_version: 1,
        envelope_id: EnvelopeId::new(),
        command_id: None,
        vault_id: vault.id,
        producer_device_id: producer,
        producer_sequence: SourceSequence(sequence),
        key_epoch: 1,
        crypto_suite: vault.profile.crypto_suite,
        profile_fingerprint: vault.profile.fingerprint().unwrap(),
        purpose: EnvelopePurpose::Event,
        route: None,
        compaction: None,
        origin_tag: None,
        ciphertext: Vec::new(),
    };
    let plain = serde_json::to_vec(&payload).unwrap();
    let encrypted = encrypt(key, &envelope.aad_bytes().unwrap(), &plain).unwrap();
    envelope.ciphertext = [encrypted.nonce.as_slice(), &encrypted.ciphertext].concat();
    envelope
}

fn capture_book(
    client: &Client,
    owner_device_id: DeviceId,
    book_id: &str,
    region: &str,
    generation: &str,
    state: &str,
    contacts: Value,
) {
    client
        .capture_contact_book(
            &json!({
                "schema_version": 1,
                "book": {
                    "id": book_id,
                    "owner_device_id": owner_device_id.to_string(),
                    "generation": generation,
                    "state": state,
                    "region": region,
                },
                "contacts": contacts,
            })
            .to_string(),
        )
        .unwrap();
}

fn contact_json(book_id: &str, id: &str, name: &str, phone: &str) -> Value {
    json!({
        "id": id,
        "book_id": book_id,
        "display_name": name,
        "name": {},
        "phones": [{"id": "p1", "value": phone}],
        "emails": [],
        "addresses": [],
    })
}

fn resolve_addresses(client: &Client, addresses: &[&str]) -> Value {
    serde_json::from_str(
        &client
            .resolve_contact_addresses_json(&json!({"addresses": addresses}).to_string())
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn desktop_cache_size_and_query_plans_eliminate_table_scans() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "plans", &vault);
    let client = unlocked(&cfg, &vault);

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    assert_eq!(
        client.connection_cache_size().unwrap(),
        -32768,
        "desktop and browser connections must set PRAGMA cache_size = -32768 (32 MiB)"
    );

    let plans = client.explain_conversation_loading_plans().unwrap();
    for (name, steps) in &plans {
        eprintln!("EXPLAIN QUERY PLAN [{name}]: {steps:?}");
    }

    for key in ["list_conversations", "list_conversation_projections"] {
        let list_plan = &plans[key];
        assert!(
            list_plan.iter().any(|step| {
                step.contains("COVERING INDEX messages_conversation_summary_cover")
            }),
            "{key} must use COVERING INDEX messages_conversation_summary_cover, got: {list_plan:?}"
        );
        assert!(
            !list_plan.iter().any(|step| {
                step.starts_with("SCAN p") || step.starts_with("SCAN conversation_pins")
            }),
            "{key} must not SCAN conversation_pins: {list_plan:?}"
        );
        assert!(
            !list_plan.iter().any(|step| {
                step.starts_with("SCAN f2") || step.starts_with("SCAN conversation_folders")
            }),
            "{key} must not SCAN conversation_folders: {list_plan:?}"
        );
    }

    let single_plan = &plans["single_conversation_projection"];
    assert!(
        single_plan.iter().any(|step| {
            step.contains("SEARCH m USING COVERING INDEX messages_conversation_summary_cover")
        }),
        "single_conversation_projection must point-SEARCH messages_conversation_summary_cover, got: {single_plan:?}"
    );
    assert!(
        single_plan
            .iter()
            .any(|step| step.contains("SEARCH n USING")),
        "single_conversation_projection must indexed-SEARCH latest messages n, got: {single_plan:?}"
    );
    assert!(
        !single_plan.iter().any(|step| {
            step.starts_with("SCAN m")
                || step.starts_with("SCAN n")
                || step.starts_with("SCAN p")
                || step.starts_with("SCAN f2")
                || step.starts_with("SCAN conversation_pins")
                || step.starts_with("SCAN conversation_folders")
        }),
        "single_conversation_projection must perform zero table/index SCANs: {single_plan:?}"
    );

    let support_plan = &plans["reaction_support_eligibility"];
    assert!(
        support_plan
            .iter()
            .any(|step| step.contains("rcs_link_eligibility_by_conversation")),
        "reactions::support_view must use rcs_link_eligibility_by_conversation, got: {support_plan:?}"
    );
    assert!(
        !support_plan
            .iter()
            .any(|step| step.starts_with("SCAN rcs_link_eligibility_projection")),
        "reactions::support_view must not SCAN rcs_link_eligibility_projection: {support_plan:?}"
    );

    let own_request_plan = &plans["reaction_batch_own_request"];
    assert!(
        own_request_plan
            .iter()
            .any(|step| step.contains("reaction_requests_by_message")),
        "batch reaction requests must use reaction_requests_by_message, got: {own_request_plan:?}"
    );
    assert!(
        !own_request_plan
            .iter()
            .any(|step| step.starts_with("SCAN reaction_requests")),
        "batch reaction requests must not SCAN reaction_requests: {own_request_plan:?}"
    );

    let failed_request_plan = &plans["reaction_latest_failed"];
    assert!(
        failed_request_plan
            .iter()
            .any(|step| step.contains("reaction_requests_by_conversation")),
        "reactions::latest_failed_reaction_request must use reaction_requests_by_conversation, got: {failed_request_plan:?}"
    );
    assert!(
        !failed_request_plan.iter().any(|step| {
            step.starts_with("SCAN reaction_requests") || step.starts_with("SCAN r ")
        }),
        "reactions::latest_failed_reaction_request must not SCAN reaction_requests: {failed_request_plan:?}"
    );

    let draft_plan = &plans["compose_draft_for_conversation"];
    assert!(
        draft_plan
            .iter()
            .any(|step| step.contains("SEARCH compose_drafts USING INDEX")),
        "compose_draft_for_conversation must point-SEARCH compose_drafts unique index, got: {draft_plan:?}"
    );
    assert!(
        !draft_plan
            .iter()
            .any(|step| step.starts_with("SCAN compose_drafts")),
        "compose_draft_for_conversation must not SCAN compose_drafts: {draft_plan:?}"
    );

    let net_conv_plan = &plans["network_conversation"];
    assert!(
        net_conv_plan
            .iter()
            .any(|step| step.contains("SEARCH c USING INDEX")),
        "network_conversation must point-SEARCH network_conversations primary key, got: {net_conv_plan:?}"
    );
    assert!(
        !net_conv_plan.iter().any(|step| {
            step.starts_with("SCAN c")
                || step.starts_with("SCAN network_conversations")
                || step.starts_with("SCAN m")
                || step.starts_with("SCAN p")
                || step.starts_with("SCAN network_messages")
        }),
        "network_conversation must not SCAN network_conversations or network_messages: {net_conv_plan:?}"
    );
}

#[test]
fn contact_resolution_dirty_triggers_skip_clean_refresh_and_drain_batches() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let owner_cfg = config(&dir, "contacts-owner", &vault);
    let client = unlocked(&owner_cfg, &vault);

    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("1"),
        "vault open must initialize contact_resolution_dirty = '1'"
    );

    // Seed 250 contacts (> BATCH = 200) so multi-page draining is exercised.
    let contacts: Vec<Value> = (0..250)
        .map(|i| {
            contact_json(
                "book-main",
                &format!("c-{i:03}"),
                &format!("Person {i:03}"),
                &format!("+1415555{:04}", 1000 + i),
            )
        })
        .collect();
    capture_book(
        &client,
        owner_cfg.device_id,
        "book-main",
        "US",
        "1",
        "active",
        Value::Array(contacts.clone()),
    );
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("1")
    );

    // Page 1 drains first 200 contacts; more_indexing must be true and dirty flag must stay '1'.
    let page1 = resolve_addresses(&client, &["+14155551249"]);
    assert_eq!(page1["more_indexing"], true);
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("1"),
        "dirty flag must remain '1' while has_more == true"
    );

    // Page 2 finishes draining the remaining 50 contacts and clears dirty flag to '0'.
    let page2 = resolve_addresses(&client, &["+14155551249"]);
    assert_eq!(page2["more_indexing"], false);
    assert_eq!(page2["matches"][0]["display_name"], "Person 249");
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("0"),
        "dirty flag must clear to '0' once refresh finishes with has_more == false"
    );

    // Plant a sentinel row in contact_resolution_projection; prepare_refresh would DELETE it if run.
    client
        .insert_contact_resolution_sentinel_for_test()
        .unwrap();
    assert!(client.has_contact_resolution_sentinel_for_test().unwrap());

    // Resolve 2 batches while clean: refresh must short-circuit in O(1) without touching projection.
    let clean1 = resolve_addresses(&client, &["+14155551000", "+14155551100"]);
    let clean2 = resolve_addresses(&client, &["+14155551200", "+14155551249"]);
    assert_eq!(clean1["more_indexing"], false);
    assert_eq!(clean2["more_indexing"], false);
    assert_eq!(clean1["matches"][0]["display_name"], "Person 000");
    assert_eq!(clean2["matches"][1]["display_name"], "Person 249");
    assert!(
        client.has_contact_resolution_sentinel_for_test().unwrap(),
        "clean resolve must skip prepare_refresh and leave projection untouched"
    );
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("0")
    );

    // Mutate contact #249 -> trigger must immediately set contact_resolution_dirty = '1'.
    let mut updated_contacts = contacts;
    updated_contacts[249] = contact_json("book-main", "c-249", "Ada Lovelace", "+14155551249");
    capture_book(
        &client,
        owner_cfg.device_id,
        "book-main",
        "US",
        "2",
        "active",
        Value::Array(updated_contacts.clone()),
    );
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("1"),
        "contact mutation must set contact_resolution_dirty = '1'"
    );
    let after_contact = resolve_addresses(&client, &["+14155551249"]);
    assert_eq!(after_contact["more_indexing"], false);
    assert_eq!(after_contact["matches"][0]["display_name"], "Ada Lovelace");
    assert!(
        !client.has_contact_resolution_sentinel_for_test().unwrap(),
        "dirty resolve must execute prepare_refresh and clean out non-visible sentinel"
    );
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("0")
    );

    // Mutate book lookup exclusion -> trigger must set contact_resolution_dirty = '1'.
    client
        .set_contact_book_lookup_json(
            &json!({"book_id": "book-main", "enabled": false}).to_string(),
        )
        .unwrap();
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("1"),
        "book lookup exclusion mutation must set contact_resolution_dirty = '1'"
    );
    let excluded = resolve_addresses(&client, &["+14155551249"]);
    assert_eq!(excluded["matches"], json!([]));
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("0")
    );

    client
        .set_contact_book_lookup_json(&json!({"book_id": "book-main", "enabled": true}).to_string())
        .unwrap();
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("1")
    );
    let reenabled = resolve_addresses(&client, &["+14155551249"]);
    assert_eq!(reenabled["matches"][0]["display_name"], "Ada Lovelace");
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("0")
    );

    // Mutate book body/region -> trigger on contact_books must set contact_resolution_dirty = '1'.
    capture_book(
        &client,
        owner_cfg.device_id,
        "book-main",
        "CA",
        "3",
        "active",
        Value::Array(updated_contacts),
    );
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("1"),
        "book mutation must set contact_resolution_dirty = '1'"
    );
    // 250 contacts were invalidated by region digest change -> takes 2 pages again!
    let region_p1 = resolve_addresses(&client, &["+14155551249"]);
    assert_eq!(region_p1["more_indexing"], true);
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("1")
    );
    let region_p2 = resolve_addresses(&client, &["+14155551249"]);
    assert_eq!(region_p2["more_indexing"], false);
    assert_eq!(region_p2["matches"][0]["display_name"], "Ada Lovelace");
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("0")
    );

    // Rolled-back SAVEPOINT write must automatically roll back `contact_resolution_dirty` to '0'.
    let observed = client
        .test_rolled_back_contact_write_preserves_clean_dirty_flag()
        .unwrap();
    assert_eq!(observed.as_deref(), Some("1"));
    assert_eq!(
        client.contact_resolution_dirty_flag().unwrap().as_deref(),
        Some("0"),
        "SAVEPOINT rollback must restore contact_resolution_dirty = '0'"
    );
}

#[test]
fn conversation_projections_and_batched_reactions_match_legacy_reads_across_55_conversations() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let gateway_cfg = config(&dir, "gateway", &vault);
    let unupdated_gw_cfg = config(&dir, "old-gateway", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let mut server = Server::default();

    gateway.publish_reaction_capability(true).unwrap();
    gateway.publish_send_cancellation_capability(true).unwrap();
    gateway
        .set_mms_own_address("sim-1", "+15555550100")
        .unwrap();

    // 1. Seed 45 varied 1:1 SMS conversations (pinned, archived, resurfaced, manual spam, unread/read).
    let mut sms_convs = Vec::new();
    for i in 0..45 {
        let peer = format!("+1415555{:04}", 2000 + i);
        let inserted = gateway
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: peer.clone(),
                body: if i % 7 == 0 {
                    String::new()
                } else {
                    format!("Incoming SMS #{i}")
                },
                provider_message_id: Some(format!("prov-sms-{i}")),
                imported: false,
            })
            .unwrap();
        let conv = inserted.conversation_id;
        if i % 4 == 0 {
            desktop
                .queue_send(
                    OutgoingSms {
                        conversation_id: conv,
                        recipients: vec![peer.clone()],
                        body: format!("Outgoing reply #{i}"),
                    },
                    route(&gateway_cfg),
                )
                .unwrap();
        }
        if i % 5 == 0 {
            gateway.mark_seen(inserted.message_id).unwrap();
        }
        if i % 6 == 0 {
            gateway.set_conversation_pinned(conv, true).unwrap();
        }
        if i == 3 || i == 9 {
            gateway
                .set_conversation_folder(conv, ConversationFolder::Archived)
                .unwrap();
        }
        if i == 9 {
            // Resurface archived conversation with a newer message!
            gateway
                .capture_incoming(IncomingSms {
                    conversation_id: Some(conv),
                    sender_address: peer,
                    body: "Resurfaced after archive".into(),
                    provider_message_id: Some("prov-sms-9-resurface".into()),
                    imported: false,
                })
                .unwrap();
        }
        if i == 11 {
            gateway
                .set_conversation_folder(conv, ConversationFolder::Spam)
                .unwrap();
        }
        sms_convs.push(conv);
    }

    // 2. Sender-blocklist spam conversation.
    let blocked_peer = "+14155559901";
    let _blocked_conv = gateway
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: blocked_peer.into(),
            body: "Blocked spam offer".into(),
            provider_message_id: Some("prov-blocked-1".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    gateway
        .publish_sender_blocklist(Some(vec![blocked_peer.into()]), true)
        .unwrap();

    // 3. Merged conversation pair where merged-away source holds the winning pin and folder!
    let mut merge_pair = [ConversationId::new(), ConversationId::new()];
    merge_pair.sort_by_key(ToString::to_string);
    let [merge_survivor, merge_source] = merge_pair;
    for (conv_id, tag) in [(merge_survivor, "m1"), (merge_source, "m2")] {
        gateway
            .capture_incoming(IncomingSms {
                conversation_id: Some(conv_id),
                sender_address: "+12025550177".into(),
                body: format!("Merge body {tag}"),
                provider_message_id: Some(format!("prov-merge-{tag}")),
                imported: false,
            })
            .unwrap();
    }
    gateway
        .set_conversation_pinned(merge_survivor, false)
        .unwrap();
    gateway
        .set_conversation_folder(merge_survivor, ConversationFolder::Inbox)
        .unwrap();
    gateway.set_conversation_pinned(merge_source, true).unwrap();
    gateway
        .set_conversation_folder(merge_source, ConversationFolder::Spam)
        .unwrap();

    // 4. Three MMS group conversations (with attachments and mms_reply_context).
    let img_path = dir.path().join("photo.png");
    std::fs::write(&img_path, b"fake-png-payload").unwrap();
    for g in 0..3 {
        let att = desktop
            .prepare_attachment(&img_path, "image/png", &format!("photo-{g}.png"))
            .unwrap();
        desktop
            .mark_attachment_uploaded(att.attachment_id, &uuid::Uuid::new_v4().to_string())
            .unwrap();
        let mms_conv = ConversationId::new();
        desktop
            .queue_mms(
                OutgoingMms {
                    conversation_id: mms_conv,
                    recipients: vec![
                        "+15555550100".into(),
                        format!("+1415555300{g}"),
                        format!("+1415555400{g}"),
                    ],
                    body: if g == 0 {
                        String::new()
                    } else {
                        format!("Group MMS #{g}")
                    },
                    attachment_ids: vec![att.attachment_id],
                    subject: Some(format!("Topic {g}")),
                },
                route(&gateway_cfg),
            )
            .unwrap();
    }

    // Sync everything so far between desktop and gateway, and converge merges on both!
    server.upload(&gateway);
    server.upload(&desktop);
    server.sync(&gateway);
    server.sync(&desktop);
    while gateway.converge_conversations(100).unwrap() {}
    while desktop.converge_conversations(100).unwrap() {}

    // 5. Confirmed send_cancellations:
    //    (a) `cancelled_only_conv`: its ONLY message is confirmed-cancelled -> disappears completely!
    //    (b) `cancelled_tail_conv`: has an older SMS + a newer confirmed-cancelled SMS -> falls back to older!
    let cancelled_only_conv = ConversationId::new();
    let cancelled_only_send = desktop
        .queue_send(
            OutgoingSms {
                conversation_id: cancelled_only_conv,
                recipients: vec!["+14155558801".into()],
                body: "Will be cancelled completely".into(),
            },
            route(&gateway_cfg),
        )
        .unwrap();
    let cancelled_tail_conv = sms_convs[1];
    let cancelled_tail_send = desktop
        .queue_send(
            OutgoingSms {
                conversation_id: cancelled_tail_conv,
                recipients: vec!["+14155552001".into()],
                body: "Cancelled newer tail".into(),
            },
            route(&gateway_cfg),
        )
        .unwrap();
    server.upload(&desktop);
    server.sync(&gateway);
    desktop
        .request_send_cancellation(cancelled_only_send.message_id)
        .unwrap();
    desktop
        .request_send_cancellation(cancelled_tail_send.message_id)
        .unwrap();
    server.upload(&desktop);
    server.sync(&gateway);
    assert!(gateway.process_pending_send_cancellations().unwrap());
    server.upload(&gateway);
    server.sync(&desktop);

    // 6. Five RCS conversations with metadata, eligibility, reactions, and open reaction requests
    //    (including one 52-message RCS conversation to test batched `project_reactions_all`!).
    let mut seq = 10_000_u64;
    let root = derive_root_key(PASSPHRASE, &vault.profile).unwrap();
    let event_key = derive_purpose_key(&root, &vault.profile, KeyPurpose::Event).unwrap();
    let mut rcs_rich_conv = ConversationId::new();
    let mut rcs_rich_msg_ids = Vec::new();
    for r in 0..5 {
        let conv = if r == 0 {
            rcs_rich_conv
        } else {
            ConversationId::new()
        };
        if r == 0 {
            rcs_rich_conv = conv;
        }
        let gw_id = if r == 4 {
            unupdated_gw_cfg.device_id
        } else {
            gateway_cfg.device_id
        };
        seq += 1;
        let elig = sealed_event(
            &vault,
            &event_key,
            gw_id,
            seq,
            PrivatePayload::RcsLinkEligibility(RcsLinkEligibilityPayload {
                eligibility: RcsEligibilityProjection {
                    conversation_id: conv,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 1,
                    mapping_revision: 1,
                    observed_at_ms: 1_700_000_000_000 + r as i64,
                    gateway_device_id: gw_id,
                },
            }),
        );
        server.log.push(elig);

        seq += 1;
        let meta = sealed_event(
            &vault,
            &event_key,
            gw_id,
            seq,
            PrivatePayload::RcsConversationMetadata(RcsConversationMetadata {
                conversation_id: conv,
                transport: RcsConversationTransport::Rcs,
                rcs_encryption: match r % 3 {
                    0 => Some(true),
                    1 => Some(false),
                    _ => None,
                },
                rcs_history_gap: r % 2 == 1,
                logical_revision: 1,
                writer_device_id: gw_id.to_string(),
            }),
        );
        server.log.push(meta);

        let msg_count = if r == 0 { 52 } else { 2 };
        for m in 0..msg_count {
            seq += 1;
            let msg_id = MessageId::new();
            let payload = MessagePayload {
                reply_to: if r == 0 && m > 0 && m % 5 == 0 {
                    rcs_rich_msg_ids.first().copied()
                } else {
                    None
                },
                record: MessageRecord {
                    message_id: msg_id,
                    conversation_id: conv,
                    source_sequence: SourceSequence(seq),
                    attachments: Vec::new(),
                },
                source_device_id: gw_id,
                provider_message_id: None,
                sender_address: if m % 2 == 0 {
                    Some(format!("+1415555700{r}"))
                } else {
                    None
                },
                recipients: if m % 2 == 0 {
                    Vec::new()
                } else {
                    vec![format!("+1415555700{r}")]
                },
                subject: None,
                body: format!("RCS conv {r} msg {m}"),
                transport: Transport::Rcs,
                direction: if m % 2 == 0 {
                    Direction::Incoming
                } else {
                    Direction::Outgoing
                },
                rcs_capture: true,
                imported: false,
                sent_at_ms: Some(1_700_000_100_000 + (r as i64 * 1000) + m as i64),
                ordered_at_ms: Some(1_700_000_100_000 + (r as i64 * 1000) + m as i64),
                mms_context: None,
            };
            server.log.push(sealed_event(
                &vault,
                &event_key,
                gw_id,
                seq,
                PrivatePayload::Message(payload),
            ));
            if r == 0 {
                if m % 3 == 0 {
                    seq += 1;
                    let reactions_evt = sealed_event(
                        &vault,
                        &event_key,
                        gw_id,
                        seq,
                        PrivatePayload::MessageReactions {
                            message_id: msg_id,
                            conversation_id: conv,
                            gateway_id: gw_id,
                            observed_at_ms: 1_700_000_200_000 + m as i64,
                            reactions: vec![
                                MessageReaction {
                                    emoji: "👍".into(),
                                    actors: vec![
                                        ReactionActor {
                                            is_self: m % 6 == 0,
                                            address: None,
                                        },
                                        ReactionActor {
                                            is_self: false,
                                            address: Some("+14155557000".into()),
                                        },
                                    ],
                                },
                                MessageReaction {
                                    emoji: "❤️".into(),
                                    actors: vec![ReactionActor {
                                        is_self: false,
                                        address: Some("+14155557001".into()),
                                    }],
                                },
                            ],
                        },
                    );
                    server.log.push(reactions_evt);
                }
                rcs_rich_msg_ids.push(msg_id);
            }
        }
    }

    // Sync all RCS records to desktop (in batches so apply_pending drains everything).
    let report = server.sync(&desktop);
    assert_eq!(report.quarantined, 0);
    loop {
        let report = desktop.apply_pending(100).unwrap();
        assert_eq!(report.quarantined, 0);
        if report.applied == 0 {
            break;
        }
    }
    while desktop.converge_conversations(100).unwrap() {}

    // Queue a couple of live native reaction requests on `desktop` so `own_reaction_request` is populated!
    let react1 = desktop
        .react_to_message(rcs_rich_msg_ids[0], Some("😂".into()), true, None)
        .unwrap();
    assert!(react1.accepted);
    let react2 = desktop
        .react_to_message(rcs_rich_msg_ids[2], Some("🔥".into()), true, None)
        .unwrap();
    assert!(react2.accepted);
    let reacted = desktop.message_by_id(rcs_rich_msg_ids[0]).unwrap().unwrap();
    assert_eq!(reacted.reactions.len(), 2);
    assert_eq!(reacted.reactions[0].emoji, "👍");
    assert!(
        reacted.reactions[0]
            .actors
            .iter()
            .any(|actor| actor.is_self)
    );
    assert!(
        reacted.reactions[0]
            .actors
            .iter()
            .any(|actor| actor.address.as_deref() == Some("+14155557000"))
    );
    assert_eq!(reacted.reactions[1].emoji, "❤️");
    assert_eq!(
        reacted.reactions[1].actors[0].address.as_deref(),
        Some("+14155557001")
    );
    assert_eq!(reacted.reactable, Some(ReactionRoute::Native));
    let request = reacted.own_reaction_request.unwrap();
    assert_eq!(request.emoji.as_deref(), Some("😂"));
    assert_eq!(request.previous_emoji.as_deref(), Some("👍"));
    assert_eq!(request.state, OwnReactionState::Sending);

    // 7. Compose drafts: 2 new-compose drafts (`compose_draft_is_new == true`) + 2 reply drafts (`false`).
    let new_draft_1 = desktop.create_compose_draft(None).unwrap();
    let new_draft_1 = desktop
        .save_compose_draft(
            new_draft_1.draft_id,
            new_draft_1.revision,
            ComposeDraftUpdate {
                text: "First new draft".into(),
                recipients: vec!["+14155556601".into()],
                attachment_ids: Vec::new(),
                route: None,
                group_name: None,
            },
        )
        .unwrap();
    let new_draft_2 = desktop.recipientless_compose_draft().unwrap();
    let existing_draft_1 = desktop.create_compose_draft(Some(sms_convs[0])).unwrap();
    let existing_draft_1 = desktop
        .save_compose_draft(
            existing_draft_1.draft_id,
            existing_draft_1.revision,
            ComposeDraftUpdate {
                text: "Reply draft 1".into(),
                recipients: Vec::new(),
                attachment_ids: Vec::new(),
                route: None,
                group_name: None,
            },
        )
        .unwrap();
    let existing_draft_2 = desktop.create_compose_draft(Some(sms_convs[2])).unwrap();
    let existing_draft_2 = desktop
        .save_compose_draft(
            existing_draft_2.draft_id,
            existing_draft_2.revision,
            ComposeDraftUpdate {
                text: "Reply draft 2".into(),
                recipients: Vec::new(),
                attachment_ids: Vec::new(),
                route: None,
                group_name: None,
            },
        )
        .unwrap();

    // Assert `new_compose_draft_ids()` matches `compose_draft_is_new` for every draft!
    let all_drafts = desktop.compose_drafts().unwrap();
    assert!(all_drafts.len() >= 4);
    let expected_new_drafts: std::collections::HashSet<DraftId> = all_drafts
        .iter()
        .filter(|d| desktop.compose_draft_is_new(d.draft_id).unwrap())
        .map(|d| d.draft_id)
        .collect();
    assert!(expected_new_drafts.contains(&new_draft_1.draft_id));
    assert!(expected_new_drafts.contains(&new_draft_2.draft_id));
    assert!(!expected_new_drafts.contains(&existing_draft_1.draft_id));
    assert!(!expected_new_drafts.contains(&existing_draft_2.draft_id));
    assert_eq!(
        desktop.new_compose_draft_ids().unwrap(),
        expected_new_drafts
    );

    // Assert `compose_draft_for_conversation` returns `(draft, is_new)` in O(1) and `None` when absent!
    assert_eq!(
        desktop
            .compose_draft_for_conversation(new_draft_1.conversation_id)
            .unwrap(),
        Some((new_draft_1.clone(), true))
    );
    assert_eq!(
        desktop
            .compose_draft_for_conversation(new_draft_2.conversation_id)
            .unwrap(),
        Some((new_draft_2.clone(), true))
    );
    assert_eq!(
        desktop
            .compose_draft_for_conversation(sms_convs[0])
            .unwrap(),
        Some((existing_draft_1.clone(), false))
    );
    assert_eq!(
        desktop
            .compose_draft_for_conversation(sms_convs[2])
            .unwrap(),
        Some((existing_draft_2.clone(), false))
    );
    assert_eq!(
        desktop
            .compose_draft_for_conversation(sms_convs[1])
            .unwrap(),
        None
    );
    assert_eq!(
        desktop
            .compose_draft_for_conversation(ConversationId::new())
            .unwrap(),
        None
    );

    // Assert 50+ conversations exist and compare `list_conversation_projections` + `single_conversation_projection`
    // field-for-field against legacy per-conversation reads!
    let legacy_conversations = desktop.list_conversations().unwrap();
    assert!(
        legacy_conversations.len() >= 53,
        "expected >= 53 visible conversations, got {}",
        legacy_conversations.len()
    );
    assert!(
        !legacy_conversations
            .iter()
            .any(|c| c.conversation_id == cancelled_only_conv),
        "conversation with only confirmed-cancelled messages must be excluded"
    );

    let legacy_ids: Vec<ConversationId> = legacy_conversations
        .iter()
        .map(|c| c.conversation_id)
        .collect();
    let legacy_activities = desktop.conversation_activity_ms(&legacy_ids).unwrap();

    let projections = desktop.list_conversation_projections().unwrap();
    assert_eq!(projections.len(), legacy_conversations.len());

    for (proj, legacy_conv) in projections.iter().zip(legacy_conversations.iter()) {
        let id = legacy_conv.conversation_id;
        assert_eq!(&proj.summary, legacy_conv, "summary mismatch for {id}");

        let legacy_latest = desktop
            .latest_message(id)
            .unwrap()
            .map(|msg| LatestMessageSummary {
                direction: msg.payload.direction,
                sender_address: msg.payload.sender_address,
                recipients: msg.payload.recipients,
                body: msg.payload.body,
                has_attachments: !msg.payload.record.attachments.is_empty(),
                sent_at_ms: msg.payload.sent_at_ms,
                ordered_at_ms: msg.payload.ordered_at_ms,
            });
        assert_eq!(proj.latest, legacy_latest, "latest mismatch for {id}");

        let legacy_mms = desktop.mms_reply_context(id).ok().map(|ctx| ctx.recipients);
        assert_eq!(
            proj.mms_recipients, legacy_mms,
            "mms_recipients mismatch for {id}"
        );

        let legacy_rcs = desktop.rcs_conversation_metadata(id).unwrap();
        assert_eq!(
            proj.rcs_metadata, legacy_rcs,
            "rcs_metadata mismatch for {id}"
        );

        let legacy_activity = legacy_activities.get(&id).copied().unwrap_or(0);
        assert_eq!(
            proj.activity_ms, legacy_activity,
            "activity_ms mismatch for {id}"
        );

        // `single_conversation_projection(id)` must match `proj` field-for-field!
        let single = desktop
            .single_conversation_projection(id)
            .unwrap()
            .expect("visible conversation must return Some from single_conversation_projection");
        assert_eq!(&single, proj, "single projection mismatch for {id}");
    }

    // Unknown and all-cancelled conversations must return Ok(None) from `single_conversation_projection`.
    assert_eq!(
        desktop
            .single_conversation_projection(ConversationId::new())
            .unwrap(),
        None
    );
    assert_eq!(
        desktop
            .single_conversation_projection(cancelled_only_conv)
            .unwrap(),
        None
    );

    // Verify batched `project_reactions_all` (via `messages_page`) matches single `message_by_id`
    // field-for-field across all 52 messages in `rcs_rich_conv`!
    let page = desktop.messages_page(rcs_rich_conv, None, 60).unwrap();
    assert_eq!(page.messages.len(), 52);
    for msg in &page.messages {
        let single = desktop
            .message_by_id(msg.payload.record.message_id)
            .unwrap()
            .unwrap();
        assert_eq!(msg, &single, "message {}", msg.payload.record.message_id);
    }
}

#[test]
fn network_conversation_point_lookup_matches_network_conversations_and_returns_none_when_absent() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "net-desktop", &vault);
    let connector_cfg = config(&dir, "net-connector", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    let mut server = Server::default();

    desktop
        .register_network_connector(
            connector_cfg.device_id,
            vec!["whatsapp".into(), "signal".into()],
            false,
        )
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);

    connector
        .publish_network_account_state(
            "whatsapp",
            "acct-wa",
            "Alice Phone",
            NetworkAccountStatus::Connected,
            100,
        )
        .unwrap();

    let direct_conv = NetworkConversation {
        conversation_id: network_conversation_id("whatsapp", "acct-wa", "chat-direct"),
        network: "whatsapp".into(),
        account_id: "acct-wa".into(),
        remote_ref: "chat-direct".into(),
        kind: NetworkConversationKind::Direct,
        title: "Alice".into(),
        participants: Vec::new(),
        ephemeral_timer_s: None,
        updated_at_ms: 200,
    };
    let group_conv = NetworkConversation {
        conversation_id: network_conversation_id("signal", "acct-sig", "chat-group"),
        network: "signal".into(),
        account_id: "acct-sig".into(),
        remote_ref: "chat-group".into(),
        kind: NetworkConversationKind::Group,
        title: "Weekend Crew".into(),
        participants: vec![
            NetworkParticipant {
                reference: "bob@sig".into(),
                name: Some("Bob".into()),
            },
            NetworkParticipant {
                reference: "carol@sig".into(),
                name: None,
            },
        ],
        ephemeral_timer_s: Some(3600),
        updated_at_ms: 300,
    };
    connector
        .capture_network_conversation(direct_conv.clone())
        .unwrap();
    connector
        .capture_network_conversation(group_conv.clone())
        .unwrap();

    let direct_m1 = NetworkMessage {
        message_id: network_message_id("whatsapp", "acct-wa", "chat-direct", "m1"),
        conversation_id: direct_conv.conversation_id,
        conversation_ref: direct_conv.remote_ref.clone(),
        network: "whatsapp".into(),
        account_id: "acct-wa".into(),
        remote_id: "m1".into(),
        request_id: None,
        direction: NetworkDirection::Incoming,
        sender_ref: "alice".into(),
        sender_name: Some("Alice".into()),
        body: "First message".into(),
        reply_to_remote_id: None,
        sent_at_ms: 210,
        attachments: Vec::new(),
        placeholder: NetworkPlaceholder::None,
        imported: false,
    };
    let direct_m2 = NetworkMessage {
        message_id: network_message_id("whatsapp", "acct-wa", "chat-direct", "m2"),
        remote_id: "m2".into(),
        body: "Unread follow-up".into(),
        sent_at_ms: 220,
        ..direct_m1.clone()
    };
    let group_m1 = NetworkMessage {
        message_id: network_message_id("signal", "acct-sig", "chat-group", "gm1"),
        conversation_id: group_conv.conversation_id,
        conversation_ref: group_conv.remote_ref.clone(),
        network: "signal".into(),
        account_id: "acct-sig".into(),
        remote_id: "gm1".into(),
        request_id: None,
        direction: NetworkDirection::Incoming,
        sender_ref: "bob@sig".into(),
        sender_name: Some("Bob".into()),
        body: "Group hello".into(),
        reply_to_remote_id: None,
        sent_at_ms: 310,
        attachments: Vec::new(),
        placeholder: NetworkPlaceholder::None,
        imported: false,
    };
    connector
        .capture_network_message(direct_m1.clone())
        .unwrap();
    connector.capture_network_message(direct_m2).unwrap();
    connector.capture_network_message(group_m1).unwrap();

    server.upload(&connector);
    server.sync(&desktop);

    // Advance watermark on `direct_conv` through `direct_m1` so unread_count == 1 is exercised!
    desktop
        .set_network_read_watermark(direct_conv.conversation_id, direct_m1.message_id)
        .unwrap();

    let all = desktop.network_conversations().unwrap();
    assert_eq!(all.len(), 2);
    let direct = desktop
        .network_conversation(direct_conv.conversation_id)
        .unwrap()
        .unwrap();
    assert_eq!(direct.unread_count, 1);
    assert_eq!(direct.preview.as_deref(), Some("Unread follow-up"));
    let group = desktop
        .network_conversation(group_conv.conversation_id)
        .unwrap()
        .unwrap();
    assert_eq!(group.unread_count, 1);
    assert_eq!(group.preview.as_deref(), Some("Group hello"));
    for expected in &all {
        let single = desktop
            .network_conversation(expected.conversation_id)
            .unwrap();
        assert_eq!(single.as_ref(), Some(expected));
    }

    assert_eq!(
        desktop.network_conversation(ConversationId::new()).unwrap(),
        None
    );
}
