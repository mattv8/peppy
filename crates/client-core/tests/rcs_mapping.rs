use super::common::*;

fn observation(participant: &str, revision: u64) -> RcsMappingObservation {
    RcsMappingObservation {
        google_conversation_id: "google-conversation".into(),
        google_candidate_count: 1,
        participants: vec![RcsParticipantObservation {
            identity: participant.into(),
            google_participant_id: "google-peer".into(),
            identifier_type: 1,
            is_visible: true,
            is_me: false,
        }],
        conversation_type: RcsConversationType::Rcs,
        status: "eligible".into(),
        send_mode: RcsSendMode::Automatic,
        read_only: false,
        default_outgoing: true,
        selected_sim_id: "android-subscription-7".into(),
        selected_sim_own_identity: "+12025550100".into(),
        carrier_binding: NativeCarrierRouteBinding {
            carrier_route_id: "android-subscription-7".into(),
            android_subscription_id: 7,
            is_current_default_sms: true,
            own_number_raw: "+12025550100".into(),
            own_number_source: NativeOwnNumberSource::SubscriptionManagerPhoneNumber,
            route_observed_at_ms: 1_000,
            route_context_revision: 1,
            same_handset_evidence_id: "verified-handset".into(),
        },
        outgoing: NativeRcsOutgoing {
            outgoing_id: "google-outgoing".into(),
            sim_participant_id: "google-outgoing".into(),
            own_identity_raw: "+12025550100".into(),
            sim_payload: NativeRcsSimPayload {
                two: 2,
                sim_number: 7,
            },
            rcs_chats_enabled: true,
        },
        native_evidence: NativeRcsEvidence {
            lifetime: NativeRcsLifetime {
                runtime_id: "runtime".into(),
                run_generation: 1,
                link_generation: 4,
                session_generation: 7,
                context_revision: 1,
            },
            lookup_id: "lookup".into(),
            lookup_complete: true,
            google_candidate_count: 1,
            settings_revision: 1,
            settings_provenance: NativeSettingsProvenance::CurrentEvent,
            settings_observed_at_ms: 1_000,
            settings_stream_epoch: 1,
            settings_currentness: NativeSettingsCurrentness::ContinuousVerifiedFeed,
            current_settings_sims: vec![NativeRcsOutgoing {
                outgoing_id: "google-outgoing".into(),
                sim_participant_id: "google-outgoing".into(),
                own_identity_raw: "+12025550100".into(),
                sim_payload: NativeRcsSimPayload {
                    two: 2,
                    sim_number: 7,
                },
                rcs_chats_enabled: true,
            }],
            settings_validated_at_ms: 1_000,
            conversation_observed_at_ms: 1_000,
        },
        identity_region: "ZZ".into(),
        observed_at_ms: 1_000,
        link_generation: 4,
        session_generation: 7,
        context_revision: 1,
        canonicalizer_revision: 1,
        mapping_revision: revision,
        link_state: RcsLinkState::Linked,
    }
}

fn client_with_participant(
    participant: &str,
) -> (tempfile::TempDir, ClientConfig, Client, ConversationId) {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "rcs-mapping", &vault);
    let client = open(&config);
    let captured = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: participant.into(),
            body: String::new(),
            provider_message_id: Some("provider-row".into()),
            imported: true,
        })
        .unwrap();
    (directory, config, client, captured.conversation_id)
}

fn capture_in_conversation(
    client: &Client,
    participant: &str,
    provider_id: &str,
) -> ConversationId {
    capture_in_conversation_with_id(client, participant, provider_id, ConversationId::new())
}

fn capture_in_conversation_with_id(
    client: &Client,
    participant: &str,
    provider_id: &str,
    conversation_id: ConversationId,
) -> ConversationId {
    client
        .capture_incoming(IncomingSms {
            conversation_id: Some(conversation_id),
            sender_address: participant.into(),
            body: String::new(),
            provider_message_id: Some(provider_id.into()),
            imported: true,
        })
        .unwrap();
    conversation_id
}

const THREAD_PEER: &str = "+12025550123";
const THREAD_OWN: &str = "+12025550100";
const THREAD_OTHER: &str = "+12025550199";

const THREAD_SUBSCRIPTION: &str = "android-subscription-7";

fn thread_gateway_without_own_number(name: &str) -> (tempfile::TempDir, Client) {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&directory, name, &vault), &vault);
    (directory, client)
}

/// A gateway that has recorded the SIM's own number, as the phone does once it knows it.
fn thread_gateway(name: &str) -> (tempfile::TempDir, Client) {
    let (directory, client) = thread_gateway_without_own_number(name);
    client
        .set_mms_own_address(THREAD_SUBSCRIPTION, THREAD_OWN)
        .unwrap();
    (directory, client)
}

/// One captured provider SMS in `thread`, as the phone's native capture stores it.
fn capture_thread_sms(
    client: &Client,
    thread: &str,
    row: &str,
    direction: Direction,
    counterpart: &str,
) -> ConversationId {
    let acquisition = client
        .begin_sms_acquisition(SmsAcquisitionInput {
            source: SmsSource {
                source_generation: "phone-install-a".into(),
                subscription_id: THREAD_SUBSCRIPTION.into(),
                provider_message_id: row.into(),
                provider_thread_id: Some(thread.into()),
                broadcast_id: None,
            },
            direction,
            sender_address: (direction == Direction::Incoming).then(|| counterpart.into()),
            recipients: match direction {
                Direction::Incoming => Vec::new(),
                Direction::Outgoing => vec![counterpart.into()],
            },
            body: "text".into(),
            imported: true,
            sent_at_ms: Some(1),
            date_sent_ms: Some(1),
            creator: None,
            provider_read: None,
            source_row_fingerprint: format!("fingerprint-{row}"),
        })
        .unwrap();
    client
        .complete_sms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    acquisition.conversation_id
}

/// One captured provider MMS in `thread`. Google Messages mirrors RCS messages into the provider
/// as such rows, so an RCS contact's thread normally holds them.
fn capture_thread_mms(
    client: &Client,
    thread: &str,
    row: &str,
    direction: Direction,
    sender: Option<&str>,
    recipients: &[&str],
) -> ConversationId {
    let acquisition = client
        .begin_mms_acquisition(MmsAcquisitionInput {
            source: MmsSource {
                source_generation: "phone-install-a".into(),
                subscription_id: THREAD_SUBSCRIPTION.into(),
                provider_message_id: row.into(),
                provider_thread_id: Some(thread.into()),
            },
            direction,
            sender_address: sender.map(Into::into),
            recipients: recipients.iter().map(|address| (*address).into()).collect(),
            subject: None,
            body: "mirrored chat message".into(),
            imported: true,
            observed_at_ms: 1,
            provider_read: None,
            transaction_id: None,
        })
        .unwrap();
    client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    acquisition.conversation_id
}

fn mapped_conversation(client: &Client, peer: &str) -> ConversationId {
    let outcome = client
        .verify_rcs_mapping(&observation(peer, 1), 1_000)
        .unwrap();
    let RcsMappingOutcome::Mapped(mapping) = outcome else {
        panic!("expected a mapping, got {outcome:?}");
    };
    mapping.conversation_id
}

#[test]
fn a_contacts_thread_with_captured_mms_maps_to_that_thread() {
    let (_directory, client) = thread_gateway("rcs-mapping-thread");
    let thread = capture_thread_sms(
        &client,
        "thread-peer",
        "sms-1",
        Direction::Incoming,
        THREAD_PEER,
    );
    let mirrored = capture_thread_mms(
        &client,
        "thread-peer",
        "mms-1",
        Direction::Incoming,
        Some(THREAD_PEER),
        &[THREAD_OWN],
    );
    capture_thread_mms(
        &client,
        "thread-peer",
        "mms-2",
        Direction::Outgoing,
        None,
        &[THREAD_PEER],
    );

    assert_eq!(mirrored, thread);
    assert_eq!(mapped_conversation(&client, THREAD_PEER), thread);
}

#[test]
fn a_group_mms_in_another_thread_does_not_block_the_contacts_mapping() {
    let (_directory, client) = thread_gateway("rcs-mapping-group-elsewhere");
    let thread = capture_thread_sms(
        &client,
        "thread-peer",
        "sms-1",
        Direction::Incoming,
        THREAD_PEER,
    );
    capture_thread_mms(
        &client,
        "thread-group",
        "mms-1",
        Direction::Incoming,
        Some(THREAD_PEER),
        &[THREAD_OWN, THREAD_OTHER],
    );

    assert_eq!(mapped_conversation(&client, THREAD_PEER), thread);
}

#[test]
fn send_rebinds_a_polluted_carrier_mms_index_to_the_proven_thread() {
    let gateway = send_gateway("rcs-mapping-polluted-index");
    let clean = capture_thread_sms(
        &gateway.client,
        "clean",
        "sms-clean",
        Direction::Incoming,
        THREAD_PEER,
    );
    let mms = capture_thread_mms(
        &gateway.client,
        "group",
        "mms-group",
        Direction::Incoming,
        Some(THREAD_PEER),
        &[THREAD_OWN, THREAD_OTHER],
    );
    assert_ne!(clean, mms);
    let command = gateway.queue_text(clean, THREAD_PEER);
    let conn = encrypted_mapping_connection(&gateway.config);
    conn.execute(
        "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
        rusqlite::params![THREAD_PEER, mms.to_string()],
    )
    .unwrap();
    drop(conn);
    let (outcome, retired) = gateway
        .client
        .verify_rcs_send_mapping_with_retirement(&observation(THREAD_PEER, 1), command, 1_000)
        .unwrap();
    let RcsMappingOutcome::Mapped(mapping) = outcome else {
        panic!("expected clean mapping, got {outcome:?}");
    };
    assert_eq!(mapping.conversation_id, clean);
    assert!(!retired);
    let conn = encrypted_mapping_connection(&gateway.config);
    let indexed: String = conn
        .query_row(
            "SELECT conversation_id FROM addresses WHERE address=?",
            [THREAD_PEER],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexed, clean.to_string());
    let guarded: String = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [format!("rcs_receive_guarded:{clean}")],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(guarded, "1");
}

#[test]
fn send_does_not_rebind_an_index_with_link_mirror_authority() {
    let gateway = send_gateway("rcs-mapping-link-index");
    let clean = capture_thread_sms(
        &gateway.client,
        "clean",
        "sms-clean",
        Direction::Incoming,
        THREAD_PEER,
    );
    let indexed = capture_thread_mms(
        &gateway.client,
        "group",
        "mms-group",
        Direction::Incoming,
        Some(THREAD_PEER),
        &[THREAD_OWN, THREAD_OTHER],
    );
    let command = gateway.queue_text(clean, THREAD_PEER);
    let conn = encrypted_mapping_connection(&gateway.config);
    conn.execute(
        "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
        rusqlite::params![THREAD_PEER, indexed.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO rcs_mirror_ids(mirror_id,conversation_id,source,message_id,recorded_at_ms) VALUES('mirror',?,'link','message',1)",
        [indexed.to_string()],
    ).unwrap();
    drop(conn);
    let outcome = gateway
        .client
        .verify_rcs_send_mapping(&observation(THREAD_PEER, 1), command, 1_000)
        .unwrap();
    assert_eq!(
        outcome,
        RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationAmbiguous)
    );
}

#[test]
fn send_reconciles_proven_aliases_but_preserves_uncertain_regional_holders() {
    for (alias, provenance, linked, should_refuse, should_rebind) in [
        ("+1 (202) 555-0123", None, false, false, true),
        ("+1 (202) 555-0123", None, true, true, false),
        ("2025550123", None, false, false, false),
        ("2025550123", Some("GB"), false, false, false),
        ("2025550123", Some("US"), false, false, true),
        ("2025550123", Some("US"), true, true, false),
    ] {
        let gateway = send_gateway("rcs-alias-plan");
        let clean = capture_thread_sms(
            &gateway.client,
            "clean",
            "sms-clean",
            Direction::Incoming,
            THREAD_PEER,
        );
        let other = capture_thread_mms(
            &gateway.client,
            "group",
            "mms-group",
            Direction::Incoming,
            Some(THREAD_PEER),
            &[THREAD_OWN, THREAD_OTHER],
        );
        let command = gateway.queue_text(clean, THREAD_PEER);
        let conn = encrypted_mapping_connection(&gateway.config);
        conn.execute(
            "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
            rusqlite::params![THREAD_PEER, clean.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
            rusqlite::params![alias, other.to_string()],
        )
        .unwrap();
        if let Some(provenance) = provenance {
            conn.execute(
                "INSERT OR REPLACE INTO metadata(k,v) VALUES(?,?)",
                rusqlite::params![
                    format!("conversation_counterpart_region:{other}"),
                    provenance
                ],
            )
            .unwrap();
        } else {
            conn.execute(
                "DELETE FROM metadata WHERE k=?",
                [format!("conversation_counterpart_region:{other}")],
            )
            .unwrap();
        }
        if linked {
            conn.execute(
                "INSERT INTO rcs_mirror_ids(mirror_id,conversation_id,source,message_id,recorded_at_ms) VALUES('mirror',?,'link','message',1)",
                [other.to_string()],
            ).unwrap();
        }
        let mut observed = observation(THREAD_PEER, 1);
        observed.identity_region = "US".into();
        let outcome = gateway
            .client
            .verify_rcs_send_mapping(&observed, command, 1_000)
            .unwrap();
        if should_refuse {
            assert_eq!(
                outcome,
                RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationAmbiguous),
                "{alias} {provenance:?}"
            );
        } else {
            assert!(
                matches!(outcome, RcsMappingOutcome::Mapped(_)),
                "{alias} {provenance:?}: {outcome:?}"
            );
        }
        let stored: String = conn
            .query_row(
                "SELECT conversation_id FROM addresses WHERE address=?",
                [alias],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            stored,
            if should_rebind { clean } else { other }.to_string(),
            "{alias} {provenance:?}"
        );
        if alias.starts_with('+') && should_rebind {
            let captured = gateway
                .client
                .capture_incoming(IncomingSms {
                    conversation_id: None,
                    sender_address: alias.into(),
                    body: "alias lookup".into(),
                    provider_message_id: Some("alias-lookup".into()),
                    imported: true,
                })
                .unwrap();
            assert_eq!(captured.conversation_id, clean);
        }
    }
}

#[test]
fn raw_send_does_not_overwrite_a_protected_international_holder() {
    let gateway = send_gateway("rcs-raw-alias");
    let clean = capture_in_conversation(&gateway.client, "2025550123", "raw");
    let other = capture_thread_mms(
        &gateway.client,
        "group",
        "group",
        Direction::Incoming,
        Some(THREAD_PEER),
        &[THREAD_OWN, THREAD_OTHER],
    );
    let command = gateway.queue_text(clean, "2025550123");
    let conn = encrypted_mapping_connection(&gateway.config);
    conn.execute(
        "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
        rusqlite::params![THREAD_PEER, other.to_string()],
    )
    .unwrap();
    conn.execute("DELETE FROM addresses WHERE address=?", ["2025550123"])
        .unwrap();
    conn.execute("INSERT INTO rcs_mirror_ids(mirror_id,conversation_id,source,message_id,recorded_at_ms) VALUES('mirror',?,'link','message',1)", [other.to_string()]).unwrap();
    let _ = gateway
        .client
        .verify_rcs_send_mapping(&observation("2025550123", 1), command, 1_000)
        .unwrap();
    let holder: String = conn
        .query_row(
            "SELECT conversation_id FROM addresses WHERE address=?",
            [THREAD_PEER],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(holder, other.to_string());
}

#[test]
fn send_refuses_an_unlinked_index_holder_with_a_pending_merge() {
    let gateway = send_gateway("rcs-alias-pending-merge");
    let clean = capture_thread_sms(
        &gateway.client,
        "clean",
        "clean",
        Direction::Incoming,
        THREAD_PEER,
    );
    let other = capture_thread_mms(
        &gateway.client,
        "group",
        "group",
        Direction::Incoming,
        Some(THREAD_PEER),
        &[THREAD_OWN, THREAD_OTHER],
    );
    let command = gateway.queue_text(clean, THREAD_PEER);
    let conn = encrypted_mapping_connection(&gateway.config);
    conn.execute(
        "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
        rusqlite::params![THREAD_PEER, other.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_merge_jobs(source_id,target_id,cursor) VALUES(?,?,0)",
        rusqlite::params![other.to_string(), ConversationId::new().to_string()],
    )
    .unwrap();
    let outcome = gateway
        .client
        .verify_rcs_send_mapping(&observation(THREAD_PEER, 1), command, 1_000)
        .unwrap();
    assert_eq!(
        outcome,
        RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationAmbiguous)
    );
}

#[test]
fn secondary_alias_pending_merge_does_not_retire_command() {
    let gateway = send_gateway("rcs-secondary-pending-merge");
    let clean = capture_thread_sms(
        &gateway.client,
        "clean",
        "clean",
        Direction::Incoming,
        THREAD_PEER,
    );
    let mms_polluted = capture_thread_mms(
        &gateway.client,
        "mms-group",
        "mms-group",
        Direction::Incoming,
        Some(THREAD_PEER),
        &[THREAD_OWN, THREAD_OTHER],
    );
    let merging_holder = capture_thread_sms(
        &gateway.client,
        "merging",
        "merging",
        Direction::Incoming,
        "+1 (202) 555-0123",
    );
    let command = gateway.queue_text(clean, THREAD_PEER);
    let conn = encrypted_mapping_connection(&gateway.config);
    conn.execute(
        "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
        rusqlite::params![THREAD_PEER, mms_polluted.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
        rusqlite::params!["+1 (202) 555-0123", merging_holder.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_merge_jobs(source_id,target_id,cursor) VALUES(?,?,0)",
        rusqlite::params![
            merging_holder.to_string(),
            ConversationId::new().to_string()
        ],
    )
    .unwrap();
    let (outcome, retired) = gateway
        .client
        .verify_rcs_send_mapping_with_retirement(&observation(THREAD_PEER, 1), command, 1_000)
        .unwrap();
    assert_eq!(
        (outcome, retired),
        (
            RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationAmbiguous),
            false
        )
    );
    let db_retired: bool = conn
        .query_row(
            "SELECT retired FROM command_ledger WHERE command_id=?",
            [command.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!db_retired);
}

#[test]
fn send_reconciles_and_protects_whitespace_prefixed_international_aliases() {
    for (alias, protected, should_refuse, should_rebind) in [
        ("  \t+1 (202) 555-0123", true, true, false),
        ("  \t+1 (202) 555-0123", false, false, true),
    ] {
        let gateway = send_gateway("rcs-ws-intl-alias");
        let clean = capture_thread_sms(
            &gateway.client,
            "clean",
            "clean",
            Direction::Incoming,
            THREAD_PEER,
        );
        let holder = capture_thread_mms(
            &gateway.client,
            "group",
            "group",
            Direction::Incoming,
            Some(THREAD_PEER),
            &[THREAD_OWN, THREAD_OTHER],
        );
        let command = gateway.queue_text(clean, THREAD_PEER);
        let conn = encrypted_mapping_connection(&gateway.config);
        conn.execute(
            "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
            rusqlite::params![THREAD_PEER, clean.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
            rusqlite::params![alias, holder.to_string()],
        )
        .unwrap();
        if protected {
            conn.execute(
                "INSERT INTO rcs_mirror_ids(mirror_id,conversation_id,source,message_id,recorded_at_ms) VALUES('mirror',?,'link','message',1)",
                [holder.to_string()],
            )
            .unwrap();
        }
        let outcome = gateway
            .client
            .verify_rcs_send_mapping(&observation(THREAD_PEER, 1), command, 1_000)
            .unwrap();
        if should_refuse {
            assert_eq!(
                outcome,
                RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationAmbiguous)
            );
        } else {
            assert!(
                matches!(outcome, RcsMappingOutcome::Mapped(ref mapping) if mapping.conversation_id == clean)
            );
        }
        let stored_holder: String = conn
            .query_row(
                "SELECT conversation_id FROM addresses WHERE address=?",
                [alias],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            stored_holder,
            if should_rebind { clean } else { holder }.to_string()
        );
    }
}

/// Without the SIM's recorded number, the other address of a received MMS may be a third party.
#[test]
fn a_received_mms_addressed_to_an_unrecorded_number_is_not_bound() {
    let (_directory, client) = thread_gateway_without_own_number("rcs-mapping-unrecorded-own");
    capture_thread_sms(
        &client,
        "thread-peer",
        "sms-1",
        Direction::Incoming,
        THREAD_PEER,
    );
    capture_thread_mms(
        &client,
        "thread-peer",
        "mms-1",
        Direction::Incoming,
        Some(THREAD_PEER),
        &[THREAD_OWN],
    );

    assert_eq!(
        client
            .verify_rcs_mapping(&observation(THREAD_PEER, 1), 1_000)
            .unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationUncertain)
    );
}

/// The number index can point at a thread that also carries other people; such a thread is not
/// bound as the contact's one-to-one conversation.
#[test]
fn an_indexed_thread_that_holds_another_party_is_not_bound() {
    type Capture = fn(&Client);
    let other_parties: [(&str, Capture); 4] = [
        ("a text to someone else", |client| {
            capture_thread_sms(
                client,
                "thread-peer",
                "sms-2",
                Direction::Outgoing,
                THREAD_OTHER,
            );
        }),
        ("an MMS from someone else", |client| {
            capture_thread_mms(
                client,
                "thread-peer",
                "mms-1",
                Direction::Incoming,
                Some(THREAD_OTHER),
                &[THREAD_OWN, THREAD_PEER],
            );
        }),
        ("an MMS sent to several people", |client| {
            capture_thread_mms(
                client,
                "thread-peer",
                "mms-1",
                Direction::Outgoing,
                None,
                &[THREAD_PEER, THREAD_OTHER],
            );
        }),
        ("an MMS the contact sent to several people", |client| {
            capture_thread_mms(
                client,
                "thread-peer",
                "mms-1",
                Direction::Incoming,
                Some(THREAD_PEER),
                &[THREAD_OWN, THREAD_OTHER],
            );
        }),
    ];
    for (name, capture_other_party) in other_parties {
        let (_directory, client) = thread_gateway("rcs-mapping-mixed-thread");
        capture_thread_sms(
            &client,
            "thread-peer",
            "sms-1",
            Direction::Incoming,
            THREAD_PEER,
        );
        capture_other_party(&client);

        assert_eq!(
            client
                .verify_rcs_mapping(&observation(THREAD_PEER, 1), 1_000)
                .unwrap(),
            RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationUncertain),
            "{name}"
        );
    }
}

/// A gateway and a second device whose text to `recipient`, queued in `conversation_id`, has
/// reached the gateway as a pending command.
fn queue_text_from_another_device(
    directory: &tempfile::TempDir,
    vault: &Vault,
    gateway: &Client,
    gateway_config: &ClientConfig,
    conversation_id: ConversationId,
    recipient: &str,
) -> CommandId {
    let sender = unlocked(&config(directory, "rcs-mapping-sender", vault), vault);
    let queued = sender
        .queue_send(
            OutgoingSms {
                conversation_id,
                recipients: vec![recipient.into()],
                body: "hello".into(),
            },
            GatewayRoute::RcsLink {
                gateway_device_id: gateway_config.device_id,
            },
        )
        .unwrap();
    let mut server = Server::default();
    server.upload(&sender);
    server.sync(gateway);
    queued.command_id
}

struct SendGateway {
    directory: tempfile::TempDir,
    vault: Vault,
    config: ClientConfig,
    client: Client,
}

fn send_gateway(name: &str) -> SendGateway {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let config = config(&directory, name, &vault);
    let client = unlocked(&config, &vault);
    SendGateway {
        directory,
        vault,
        config,
        client,
    }
}

impl SendGateway {
    fn queue_text(&self, conversation_id: ConversationId, recipient: &str) -> CommandId {
        queue_text_from_another_device(
            &self.directory,
            &self.vault,
            &self.client,
            &self.config,
            conversation_id,
            recipient,
        )
    }
}

/// The owner's stuck send: the contact's thread holds mirrored chat messages, and the phone has
/// no recorded own number to explain their second address.
#[test]
fn a_send_maps_to_its_own_thread_whatever_captured_mms_the_thread_holds() {
    let gateway = send_gateway("rcs-mapping-send");
    let thread = capture_thread_mms(
        &gateway.client,
        "thread-peer",
        "mms-1",
        Direction::Incoming,
        Some(THREAD_PEER),
        &[THREAD_OWN],
    );
    let command_id = gateway.queue_text(thread, THREAD_PEER);

    let outcome = gateway
        .client
        .verify_rcs_send_mapping(&observation(THREAD_PEER, 1), command_id, 1_000)
        .unwrap();

    let RcsMappingOutcome::Mapped(mapping) = outcome else {
        panic!("expected a mapping, got {outcome:?}");
    };
    assert_eq!(mapping.conversation_id, thread);
    assert_eq!(mapping.proof.canonical_participant, THREAD_PEER);
}

#[test]
fn a_send_addressed_to_someone_else_is_refused_and_leaves_the_chats_mapping() {
    let gateway = send_gateway("rcs-mapping-send-mismatch");
    let peer_thread = capture_thread_sms(
        &gateway.client,
        "thread-peer",
        "sms-1",
        Direction::Incoming,
        THREAD_PEER,
    );
    let other_thread = capture_thread_sms(
        &gateway.client,
        "thread-other",
        "sms-2",
        Direction::Incoming,
        THREAD_OTHER,
    );
    assert_eq!(
        mapped_conversation(&gateway.client, THREAD_PEER),
        peer_thread
    );
    let command_id = gateway.queue_text(other_thread, THREAD_OTHER);

    let outcome = gateway
        .client
        .verify_rcs_send_mapping(&observation(THREAD_PEER, 2), command_id, 1_000)
        .unwrap();

    assert_eq!(
        outcome,
        RcsMappingOutcome::Refused(RcsMappingRefusal::RecipientMismatch)
    );
    assert!(gateway.client.rcs_mapping(peer_thread).unwrap().is_some());
    assert!(gateway.client.rcs_mapping(other_thread).unwrap().is_none());
}

#[test]
fn a_send_from_a_thread_that_is_not_the_numbers_indexed_thread_is_refused() {
    let lower = "00000000-0000-4000-8000-000000000001".parse().unwrap();
    let higher = "ffffffff-ffff-4fff-8fff-ffffffffffff".parse().unwrap();
    for (indexed, duplicate) in [(lower, higher), (higher, lower)] {
        let gateway = send_gateway("rcs-mapping-send-duplicate");
        capture_in_conversation_with_id(&gateway.client, THREAD_PEER, "row-a", indexed);
        // A live mapping keeps these genuinely distinct threads out of carrier convergence.
        let RcsMappingOutcome::Mapped(mapping) = gateway
            .client
            .verify_rcs_mapping(&observation(THREAD_PEER, 1), 1_000)
            .unwrap()
        else {
            panic!("expected the indexed thread to have a mapping");
        };
        assert_eq!(mapping.conversation_id, indexed);
        capture_in_conversation_with_id(&gateway.client, THREAD_PEER, "row-b", duplicate);
        assert_ne!(indexed, duplicate);
        let command_id = gateway.queue_text(duplicate, THREAD_PEER);

        // queue_text applies sync records, including bounded conversation convergence.
        assert_eq!(gateway.client.conversation_redirect(indexed).unwrap(), None);
        assert_eq!(
            gateway.client.conversation_redirect(duplicate).unwrap(),
            None
        );
        assert_eq!(
            gateway.client.rcs_mapping(indexed).unwrap(),
            Some(mapping.clone())
        );
        assert_eq!(gateway.client.rcs_mapping(duplicate).unwrap(), None);

        let outcome = gateway
            .client
            .verify_rcs_send_mapping(&observation(THREAD_PEER, 2), command_id, 1_000)
            .unwrap();

        assert_eq!(
            outcome,
            RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationAmbiguous)
        );
        assert_eq!(gateway.client.rcs_mapping(indexed).unwrap(), Some(mapping));
        assert_eq!(gateway.client.rcs_mapping(duplicate).unwrap(), None);
    }
}

#[test]
fn unattempted_send_on_nonconverging_duplicate_is_retired() {
    let indexed = "00000000-0000-4000-8000-000000000001".parse().unwrap();
    let duplicate = "ffffffff-ffff-4fff-8fff-ffffffffffff".parse().unwrap();
    let gateway = send_gateway("rcs-mapping-retire-duplicate");
    capture_in_conversation_with_id(&gateway.client, THREAD_PEER, "row-a", indexed);
    assert!(matches!(
        gateway
            .client
            .verify_rcs_mapping(&observation(THREAD_PEER, 1), 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    capture_in_conversation_with_id(&gateway.client, THREAD_PEER, "row-b", duplicate);
    let command = gateway.queue_text(duplicate, THREAD_PEER);

    assert_eq!(
        gateway
            .client
            .verify_rcs_send_mapping_with_retirement(&observation(THREAD_PEER, 2), command, 1_000)
            .unwrap(),
        (
            RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationAmbiguous),
            true
        )
    );
    assert!(
        gateway
            .client
            .pending_native_rcs_commands()
            .unwrap()
            .iter()
            .all(|item| item.command_id != command)
    );
}

#[test]
fn pending_merge_and_progressed_media_do_not_retire_while_group_conflict_retires() {
    let indexed = "00000000-0000-4000-8000-000000000001".parse().unwrap();
    let duplicate = "ffffffff-ffff-4fff-8fff-ffffffffffff".parse().unwrap();
    let gateway = send_gateway("rcs-mapping-retire-guards");
    capture_in_conversation_with_id(&gateway.client, THREAD_PEER, "row-a", indexed);
    assert!(matches!(
        gateway
            .client
            .verify_rcs_mapping(&observation(THREAD_PEER, 1), 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    capture_in_conversation_with_id(&gateway.client, THREAD_PEER, "row-b", duplicate);
    let command = gateway.queue_text(duplicate, THREAD_PEER);
    let conn = encrypted_mapping_connection(&gateway.config);
    conn.execute(
        "INSERT INTO conversation_merge_jobs(source_id,target_id) VALUES(?,?)",
        [duplicate.to_string(), indexed.to_string()],
    )
    .unwrap();
    let expected = (
        RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationAmbiguous),
        false,
    );
    assert_eq!(
        gateway
            .client
            .verify_rcs_send_mapping_with_retirement(&observation(THREAD_PEER, 2), command, 1_000)
            .unwrap(),
        expected
    );
    let retired = || {
        conn.query_row(
            "SELECT retired FROM command_ledger WHERE command_id=?",
            [command.to_string()],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
    };
    assert!(!retired());
    conn.execute(
        "DELETE FROM conversation_merge_jobs WHERE source_id=?",
        [duplicate.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO rcs_media_send_ledger(command_id,attachment_index,attachment_id,state) VALUES(?,0,'attachment','permit_issued')",
        [command.to_string()],
    ).unwrap();
    assert_eq!(
        gateway
            .client
            .verify_rcs_send_mapping_with_retirement(&observation(THREAD_PEER, 2), command, 1_000)
            .unwrap(),
        expected
    );
    assert!(!retired());

    let group_gateway = send_gateway("rcs-mapping-retire-group");
    let group = capture_in_conversation(&group_gateway.client, THREAD_PEER, "group-row");
    let group_command = group_gateway.queue_text(group, THREAD_PEER);
    let group_conn = encrypted_mapping_connection(&group_gateway.config);
    group_conn.execute(
        "INSERT INTO rcs_group_mapping VALUES(?, 'group-google', ?, 'live', 1, 'digest', 1000, 'token', 1000, 1000)",
        [group.to_string(), group_gateway.config.device_id.to_string()],
    ).unwrap();
    assert_eq!(
        group_gateway
            .client
            .verify_rcs_send_mapping_with_retirement(
                &observation(THREAD_PEER, 1),
                group_command,
                1_000
            )
            .unwrap(),
        (
            RcsMappingOutcome::Refused(RcsMappingRefusal::MappingConflict),
            true
        )
    );
    assert!(
        group_conn
            .query_row(
                "SELECT retired FROM command_ledger WHERE command_id=?",
                [group_command.to_string()],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
    );
    assert_eq!(
        group_conn
            .query_row(
                "SELECT state FROM send_status WHERE command_id=? AND producer_device_id=?",
                [
                    group_command.to_string(),
                    group_gateway.config.device_id.to_string()
                ],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "failed_before_submission"
    );
}

#[test]
fn one_to_one_mapping_conflict_withdraws_mappings_without_retirement() {
    let gateway = send_gateway("rcs-mapping-send-conflict");
    let a = capture_in_conversation(&gateway.client, "peer-a", "conflict-a");
    let b = capture_in_conversation(&gateway.client, "peer-b", "conflict-b");
    let mut mapping_a = observation("peer-a", 1);
    mapping_a.google_conversation_id = "google-a".into();
    let mut mapping_b = observation("peer-b", 1);
    mapping_b.google_conversation_id = "google-b".into();
    assert!(matches!(
        gateway
            .client
            .verify_rcs_mapping(&mapping_a, 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    assert!(matches!(
        gateway
            .client
            .verify_rcs_mapping(&mapping_b, 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    let command = gateway.queue_text(a, "peer-a");
    let mut conflict = observation("peer-a", 2);
    conflict.google_conversation_id = "google-b".into();
    let conn = encrypted_mapping_connection(&gateway.config);
    conn.execute(
        "INSERT INTO rcs_group_mapping VALUES(?, 'group-google', ?, 'live', 1, 'digest', 1000, 'token', 1000, 1000)",
        [a.to_string(), gateway.config.device_id.to_string()],
    ).unwrap();

    assert_eq!(
        gateway
            .client
            .verify_rcs_send_mapping_with_retirement(&conflict, command, 1_000)
            .unwrap(),
        (
            RcsMappingOutcome::Refused(RcsMappingRefusal::MappingConflict),
            false
        )
    );
    assert!(gateway.client.rcs_mapping(a).unwrap().is_none());
    assert!(gateway.client.rcs_mapping(b).unwrap().is_none());
    let retired: bool = conn
        .query_row(
            "SELECT retired FROM command_ledger WHERE command_id=?",
            [command.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!retired);
    assert_eq!(
        gateway
            .client
            .verify_rcs_send_mapping_with_retirement(&conflict, command, 1_000)
            .unwrap(),
        (
            RcsMappingOutcome::Refused(RcsMappingRefusal::MappingConflict),
            true
        )
    );
    assert!(
        conn.query_row(
            "SELECT retired FROM command_ledger WHERE command_id=?",
            [command.to_string()],
            |row| row.get::<_, bool>(0)
        )
        .unwrap()
    );
}

#[test]
fn pre_merged_desktop_self_heals_and_sibling_carrier_proof_permits_sms() {
    let low = "00000000-0000-4000-8000-000000000001".parse().unwrap();
    let high = "ffffffff-ffff-4fff-8fff-ffffffffffff".parse().unwrap();
    let gateway = send_gateway("rcs-eligible-duplicate-gateway");
    let desktop_config = config(
        &gateway.directory,
        "rcs-eligible-duplicate-desktop",
        &gateway.vault,
    );
    let desktop = unlocked(&desktop_config, &gateway.vault);
    capture_in_conversation_with_id(&gateway.client, THREAD_PEER, "eligible-high", high);
    assert!(matches!(
        gateway.client.verify_rcs_mapping(&observation(THREAD_PEER, 1), 1_000).unwrap(),
        RcsMappingOutcome::Mapped(ref mapping) if mapping.conversation_id == high
    ));
    capture_in_conversation_with_id(&gateway.client, THREAD_PEER, "eligible-low", low);
    let device = gateway.config.device_id;
    gateway
        .client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: device,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: 1_000,
                capability_revision: 1,
                feature_bits: 0,
                linked_since_ms: Some(1_000),
            },
            &[RcsEligibilityProjection {
                conversation_id: high,
                eligibility: RcsEligibility::Eligible,
                feature_bits: 0,
                mapping_revision: 1,
                observed_at_ms: 1_000,
                gateway_device_id: device,
            }],
            1_000,
        )
        .unwrap();
    let mut server = Server::default();
    server.upload(&gateway.client);
    server.sync(&desktop);
    assert_eq!(desktop.conversation_redirect(high).unwrap(), None);
    assert_eq!(desktop.conversation_redirect(low).unwrap(), Some(high));
    let conn = encrypted_mapping_connection(&desktop_config);
    conn.execute("DELETE FROM conversation_merges", []).unwrap();
    conn.execute(
        "UPDATE messages SET effective_conversation_id=conversation_id",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
        [high.to_string(), low.to_string()],
    )
    .unwrap();
    conn.execute(
        "UPDATE rcs_link_eligibility_projection SET conversation_id=? WHERE gateway_device_id=? AND conversation_id=?",
        [low.to_string(), device.to_string(), high.to_string()],
    ).unwrap();
    let sequence: i64 = conn.query_row(
        "SELECT producer_sequence FROM rcs_link_eligibility_projection WHERE gateway_device_id=? AND conversation_id=?",
        [device.to_string(), low.to_string()], |row| row.get(0)
    ).unwrap();
    conn.execute(
        "INSERT INTO compaction_frontier(producer_device_id,source_sequence,identity) VALUES(?,?,?) ON CONFLICT(producer_device_id,source_sequence) DO UPDATE SET identity=excluded.identity",
        rusqlite::params![device.to_string(), sequence, format!("rcs-link-eligibility:{device}:{high}")],
    ).unwrap();
    conn.execute(
        "DELETE FROM metadata WHERE k IN (?, 'conversation_merge_rcs_repair_v1')",
        [format!("conversation_rcs_reported:{high}")],
    )
    .unwrap();
    conn.execute("INSERT INTO metadata(k,v) VALUES('compaction_backfill_complete','1') ON CONFLICT(k) DO UPDATE SET v='1'", []).unwrap();
    conn.execute("DELETE FROM compaction_backfill_skipped", [])
        .unwrap();
    while desktop.converge_conversations(16).unwrap() {}
    assert!(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_link_eligibility_projection WHERE gateway_device_id=? AND conversation_id=? AND eligibility='eligible')",
        [device.to_string(), high.to_string()], |row| row.get::<_, bool>(0)
    ).unwrap());
    assert_eq!(desktop.conversation_redirect(high).unwrap(), None);
    assert_eq!(desktop.conversation_redirect(low).unwrap(), Some(high));
    let message_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE effective_conversation_id=?",
            [high.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(message_count, 2);
    let draft = desktop
        .save_new_compose_draft(ComposeDraftUpdate {
            recipients: vec![THREAD_PEER.into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(draft.conversation_id, high);
    let command = desktop
        .queue_send(
            OutgoingSms {
                conversation_id: high,
                recipients: vec![THREAD_PEER.into()],
                body: "hello".into(),
            },
            GatewayRoute::RcsLink {
                gateway_device_id: device,
            },
        )
        .unwrap()
        .command_id;
    server.upload(&desktop);
    server.sync(&gateway.client);
    assert!(matches!(
        gateway.client.verify_rcs_send_mapping(&observation(THREAD_PEER, 2), command, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(ref mapping) if mapping.conversation_id == high
    ));

    let sms_gateway = send_gateway("rcs-carrier-sibling-gateway");
    let sender = unlocked(
        &config(
            &sms_gateway.directory,
            "rcs-carrier-sibling-sender",
            &sms_gateway.vault,
        ),
        &sms_gateway.vault,
    );
    capture_in_conversation_with_id(&sms_gateway.client, THREAD_PEER, "sms-indexed", high);
    let mut route_observation = observation(THREAD_PEER, 1);
    route_observation.google_candidate_count = 0;
    route_observation.native_evidence.google_candidate_count = 0;
    route_observation.identity_region = "US".into();
    assert_eq!(
        sms_gateway
            .client
            .verify_rcs_mapping(&route_observation, 1_000)
            .unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::GoogleConversationAmbiguous)
    );
    let queued = sender
        .queue_send(
            OutgoingSms {
                conversation_id: high,
                recipients: vec![THREAD_PEER.into()],
                body: "sms".into(),
            },
            GatewayRoute::Carrier {
                gateway_device_id: sms_gateway.config.device_id,
                subscription_id: "android-subscription-7".into(),
            },
        )
        .unwrap();
    let mut sms_server = Server::default();
    sms_server.upload(&sender);
    sms_server.sync(&sms_gateway.client);
    capture_in_conversation_with_id(&sms_gateway.client, THREAD_PEER, "sms-sibling", low);
    let sms_conn = encrypted_mapping_connection(&sms_gateway.config);
    sms_conn
        .execute(
            "UPDATE addresses SET conversation_id=? WHERE address=?",
            [low.to_string(), THREAD_PEER.to_string()],
        )
        .unwrap();
    let indexed: String = sms_conn
        .query_row(
            "SELECT conversation_id FROM addresses WHERE address=?",
            [THREAD_PEER],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexed, low.to_string());
    assert!(sms_conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_message_counts WHERE conversation_id=? AND total>0 AND total=processed)",
        [high.to_string()],
        |row| row.get::<_, bool>(0),
    ).unwrap());
    let snapshot = serde_json::json!({
        "code": "conversation_candidate_snapshot",
        "snapshot_token": "1:1:1",
        "generation": 1, "stream_epoch": 1, "revision": 1,
        "run_incarnation": "runtime",
        "pairing_evidence_id": "verified-handset",
        "complete": true, "conversations": []
    })
    .to_string();
    assert!(matches!(
        sms_gateway
            .client
            .classify_and_commit_rcs_target(high, THREAD_PEER, &snapshot, 1_000)
            .unwrap(),
        RcsTargetDecision::NotFoundComplete { .. }
    ));
    assert!(matches!(
        sms_gateway
            .client
            .begin_send_attempt_at(queued.command_id, 1_000)
            .unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn sends_from_converged_carrier_threads_map_only_from_the_survivor() {
    let survivor = "00000000-0000-4000-8000-000000000001".parse().unwrap();
    let source = "ffffffff-ffff-4fff-8fff-ffffffffffff".parse().unwrap();
    for command_thread in [survivor, source] {
        let gateway = send_gateway("rcs-mapping-send-converged");
        capture_in_conversation_with_id(&gateway.client, THREAD_PEER, "row-a", source);
        capture_in_conversation_with_id(&gateway.client, THREAD_PEER, "row-b", survivor);
        assert_eq!(gateway.client.rcs_mapping(source).unwrap(), None);
        assert_eq!(gateway.client.rcs_mapping(survivor).unwrap(), None);
        let command_id = gateway.queue_text(command_thread, THREAD_PEER);

        assert_eq!(
            gateway.client.conversation_redirect(survivor).unwrap(),
            None
        );
        assert_eq!(
            gateway.client.conversation_redirect(source).unwrap(),
            Some(survivor)
        );
        let outcome = gateway
            .client
            .verify_rcs_send_mapping(&observation(THREAD_PEER, 1), command_id, 1_000)
            .unwrap();

        if command_thread == survivor {
            let RcsMappingOutcome::Mapped(mapping) = outcome else {
                panic!("expected the surviving thread to map, got {outcome:?}");
            };
            assert_eq!(mapping.conversation_id, survivor);
            assert_eq!(mapping.google_conversation_id, "google-conversation");
            assert_eq!(gateway.client.rcs_mapping(survivor).unwrap(), Some(mapping));
        } else {
            // Fail closed: commands keep their original id; a merged-away id is currently refused as ambiguous, not redirected.
            assert_eq!(
                outcome,
                RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationAmbiguous)
            );
            assert_eq!(gateway.client.rcs_mapping(survivor).unwrap(), None);
        }
        assert_eq!(gateway.client.rcs_mapping(source).unwrap(), None);
    }
}

#[test]
fn a_send_verification_for_an_unknown_command_is_an_error() {
    let gateway = send_gateway("rcs-mapping-send-unknown");

    let result = gateway.client.verify_rcs_send_mapping(
        &observation(THREAD_PEER, 1),
        CommandId::new(),
        1_000,
    );

    assert!(matches!(result, Err(Error::NotFound)));
}

#[test]
fn verified_mapping_is_fresh_local_and_survives_reopen() {
    let (_directory, config, client, conversation_id) = client_with_participant("raw-peer");
    let mapped = client
        .verify_rcs_mapping(&observation("raw-peer", 1), 1_000)
        .unwrap();
    let RcsMappingOutcome::Mapped(mapping) = mapped else {
        panic!("expected mapping");
    };
    assert_eq!(mapping.conversation_id, conversation_id);
    assert_eq!(mapping.proof.canonical_participant, "raw:raw-peer");
    assert_eq!(
        client.rcs_mapping(conversation_id).unwrap(),
        Some(mapping.clone())
    );
    drop(client);
    let reopened = open(&config);
    assert_eq!(
        reopened.rcs_mapping(conversation_id).unwrap(),
        Some(mapping)
    );
}

#[test]
fn refuses_stale_ambiguous_and_invalid_non_e164_observations() {
    let (_directory, _config, client, _conversation_id) = client_with_participant("raw-peer");
    let mut stale = observation("raw-peer", 1);
    stale.observed_at_ms = 1_000 - RCS_MAPPING_FRESHNESS_MS - 1;
    let mut ambiguous = observation("raw-peer", 2);
    ambiguous.participants.push(RcsParticipantObservation {
        identity: "other-peer".into(),
        google_participant_id: "other-google-peer".into(),
        identifier_type: 1,
        is_visible: true,
        is_me: false,
    });
    let missing = observation("unseen-raw-peer", 3);
    let mut multiple_google = observation("raw-peer", 4);
    multiple_google.google_candidate_count = 2;

    for (input, reason) in [
        (stale, RcsMappingRefusal::StaleObservation),
        (ambiguous, RcsMappingRefusal::ParticipantAmbiguous),
        (missing, RcsMappingRefusal::PeppyConversationMissing),
        (
            multiple_google,
            RcsMappingRefusal::GoogleConversationAmbiguous,
        ),
    ] {
        assert_eq!(
            client.verify_rcs_mapping(&input, 1_000).unwrap(),
            RcsMappingOutcome::Refused(reason)
        );
    }
}

#[test]
fn mapping_binds_region_identity_and_live_conversation_facts() {
    let (_directory, _config, client, conversation_id) = client_with_participant("raw-peer");
    let first = client
        .verify_rcs_mapping(&observation("raw-peer", 1), 1_000)
        .unwrap();
    let RcsMappingOutcome::Mapped(first) = first else {
        panic!("expected mapping");
    };

    let mut changed = observation("raw-peer", 2);
    changed.identity_region = "XY".into();
    changed.selected_sim_own_identity = "+12025550101".into();
    changed.context_revision = 2;
    changed.carrier_binding.own_number_raw = "+12025550101".into();
    changed.carrier_binding.route_context_revision = 2;
    changed.outgoing.own_identity_raw = "+12025550101".into();
    changed.native_evidence.current_settings_sims[0].own_identity_raw = "+12025550101".into();
    changed.native_evidence.lifetime.context_revision = 2;
    changed.read_only = true;
    assert_eq!(
        client.verify_rcs_mapping(&changed, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::IneligibleConversation)
    );
    assert!(client.rcs_mapping(conversation_id).unwrap().is_none());

    let mut refreshed = observation("raw-peer", 3);
    refreshed.identity_region = "XY".into();
    refreshed.selected_sim_own_identity = "+12025550101".into();
    refreshed.context_revision = 2;
    refreshed.carrier_binding.own_number_raw = "+12025550101".into();
    refreshed.carrier_binding.route_context_revision = 2;
    refreshed.outgoing.own_identity_raw = "+12025550101".into();
    refreshed.native_evidence.current_settings_sims[0].own_identity_raw = "+12025550101".into();
    refreshed.native_evidence.lifetime.context_revision = 2;
    let RcsMappingOutcome::Mapped(refreshed) =
        client.verify_rcs_mapping(&refreshed, 1_000).unwrap()
    else {
        panic!("expected refreshed mapping");
    };
    assert_ne!(first.proof.digest, refreshed.proof.digest);
}

#[test]
fn duplicate_conversations_for_one_identity_map_to_the_indexed_one() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "rcs-mapping-duplicates", &vault);
    let client = open(&config);
    let indexed = capture_in_conversation(&client, "raw-peer", "row-a");
    capture_in_conversation(&client, "raw-peer", "row-b");

    assert_eq!(mapped_conversation(&client, "raw-peer"), indexed);
}

#[test]
fn raw_national_identity_never_matches_inferred_international_alias_without_a_resolved_region() {
    let (_directory, _config, client, _conversation_id) = client_with_participant("2025550123");
    let international = format!("+{}{}", "1202", "5550123");
    assert_eq!(
        client
            .verify_rcs_mapping(&observation(&international, 1), 1_000)
            .unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationMissing)
    );
}

#[test]
fn formatted_explicit_international_identity_is_canonical_equivalent() {
    let international = format!("+{}{}", "1202", "5550123");
    let formatted = format!("+{} {}", "1", "202 555 0123");
    let (_directory, _config, client, _conversation_id) = client_with_participant(&formatted);
    assert!(matches!(
        client
            .verify_rcs_mapping(&observation(&international, 1), 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
}

#[test]
fn context_and_conflict_invalidate_all_affected_mappings() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "rcs-mapping-context", &vault);
    let client = open(&config);
    let conversation_a = capture_in_conversation(&client, "peer-a", "row-a");
    let conversation_b = capture_in_conversation(&client, "peer-b", "row-b");
    let mut mapping_a = observation("peer-a", 1);
    mapping_a.google_conversation_id = "google-a".into();
    let mut mapping_b = observation("peer-b", 1);
    mapping_b.google_conversation_id = "google-b".into();
    assert!(matches!(
        client.verify_rcs_mapping(&mapping_a, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    assert!(matches!(
        client.verify_rcs_mapping(&mapping_b, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));

    let mut conflict = observation("peer-a", 2);
    conflict.google_conversation_id = "google-b".into();
    assert_eq!(
        client.verify_rcs_mapping(&conflict, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::MappingConflict)
    );
    assert!(client.rcs_mapping(conversation_a).unwrap().is_none());
    assert!(client.rcs_mapping(conversation_b).unwrap().is_none());

    let mut refreshed = mapping_a.clone();
    refreshed.mapping_revision = 3;
    refreshed.session_generation = 8;
    refreshed.context_revision = 2;
    refreshed.carrier_binding.route_context_revision = 2;
    refreshed.native_evidence.lifetime.session_generation = 8;
    refreshed.native_evidence.lifetime.context_revision = 2;
    assert!(matches!(
        client.verify_rcs_mapping(&refreshed, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    assert!(client.rcs_mapping(conversation_b).unwrap().is_none());

    let mut delayed = mapping_b.clone();
    delayed.mapping_revision = 2;
    delayed.context_revision = 1;
    assert_eq!(
        client.verify_rcs_mapping(&delayed, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::RetiredContext)
    );

    let mut terminal = refreshed;
    terminal.google_conversation_id.clear();
    terminal.link_state = RcsLinkState::Unlinked;
    terminal.session_generation = 9;
    assert!(matches!(
        client.verify_rcs_mapping(&terminal, 1_000).unwrap(),
        RcsMappingOutcome::Refused(_)
    ));
    assert!(client.rcs_mapping(conversation_a).unwrap().is_none());
}

#[test]
fn empty_participants_do_not_create_or_change_a_mapping_candidate() {
    let (_directory, _config, client, _conversation_id) = client_with_participant("raw-peer");
    let mut mixed = observation("raw-peer", 1);
    mixed.participants.insert(
        0,
        RcsParticipantObservation {
            identity: "  ".into(),
            google_participant_id: "blank".into(),
            identifier_type: 1,
            is_visible: true,
            is_me: false,
        },
    );
    assert_eq!(
        client.verify_rcs_mapping(&mixed, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::InvalidIdentity)
    );
    let mut empty = mixed;
    empty.mapping_revision = 2;
    empty.participants = vec![RcsParticipantObservation {
        identity: String::new(),
        google_participant_id: "empty".into(),
        identifier_type: 1,
        is_visible: true,
        is_me: false,
    }];
    assert_eq!(
        client.verify_rcs_mapping(&empty, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::InvalidIdentity)
    );
    let mut malformed = observation("raw-peer", 3);
    malformed.participants.push(RcsParticipantObservation {
        identity: "+not-an-identity".into(),
        google_participant_id: "malformed".into(),
        identifier_type: 1,
        is_visible: true,
        is_me: false,
    });
    assert_eq!(
        client.verify_rcs_mapping(&malformed, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::InvalidIdentity)
    );
}

#[test]
fn ineligible_route_context_is_refused() {
    let (_directory, _config, client, _conversation_id) = client_with_participant("raw-peer");
    let mut malformed_route = observation("raw-peer", 1);
    malformed_route.selected_sim_id = "google-outgoing".into();
    assert_eq!(
        client.verify_rcs_mapping(&malformed_route, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::IneligibleConversation)
    );
}

#[test]
fn malformed_or_multiple_google_observation_revokes_a_stored_mapping() {
    let (_directory, _config, client, conversation_id) = client_with_participant("raw-peer");
    assert!(matches!(
        client
            .verify_rcs_mapping(&observation("raw-peer", 1), 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    let mut malformed = observation("raw-peer", 2);
    malformed.participants.push(RcsParticipantObservation {
        identity: "+not-an-identity".into(),
        google_participant_id: "malformed-google-peer".into(),
        identifier_type: 1,
        is_visible: true,
        is_me: false,
    });
    assert_eq!(
        client.verify_rcs_mapping(&malformed, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::InvalidIdentity)
    );
    assert!(client.rcs_mapping(conversation_id).unwrap().is_none());

    let fresh = observation("raw-peer", 3);
    assert!(matches!(
        client.verify_rcs_mapping(&fresh, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    let mut multiple = observation("raw-peer", 4);
    multiple.google_candidate_count = 2;
    assert_eq!(
        client.verify_rcs_mapping(&multiple, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::GoogleConversationAmbiguous)
    );
    assert!(client.rcs_mapping(conversation_id).unwrap().is_none());
}

#[test]
fn self_chat_observations_are_refused_without_a_mapping() {
    let (_directory, _config, client, conversation_id) = client_with_participant("+12025550100");
    let mut original = observation("+12025550100", 1);
    original.google_conversation_id = "google-a".into();
    original.participants[0].is_me = true;
    assert_eq!(
        client.verify_rcs_mapping(&original, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::SelfChatUnsupported)
    );
    let mut conflicting = original.clone();
    conflicting.google_conversation_id = "google-b".into();
    conflicting.mapping_revision = 2;
    assert_eq!(
        client.verify_rcs_mapping(&conflicting, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::SelfChatUnsupported)
    );
    assert!(client.rcs_mapping(conversation_id).unwrap().is_none());
}

#[test]
fn older_mapping_revision_preserves_newer_authority() {
    let (_directory, _config, client, conversation_id) = client_with_participant("raw-peer");
    let newer = observation("raw-peer", 2);
    let RcsMappingOutcome::Mapped(mapping) = client.verify_rcs_mapping(&newer, 1_000).unwrap()
    else {
        panic!("expected newer mapping");
    };

    assert_eq!(
        client
            .verify_rcs_mapping(&observation("raw-peer", 1), 1_000)
            .unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::NonMonotonicRevision)
    );
    assert_eq!(client.rcs_mapping(conversation_id).unwrap(), Some(mapping));
}

#[test]
fn settings_continuity_and_generation_evidence_fail_closed_without_a_receipt_ttl() {
    for mutation in 0..8 {
        let (_directory, _config, client, _conversation_id) = client_with_participant("raw-peer");
        let mut current = observation("raw-peer", 1);
        match mutation {
            0 => current.native_evidence.settings_observed_at_ms = 0,
            1 => current.native_evidence.settings_observed_at_ms = 1_001,
            2 => current.native_evidence.lifetime.link_generation = 0,
            3 => current.native_evidence.lifetime.session_generation = 0,
            4 => current.native_evidence.lifetime.run_generation = 0,
            5 => current.native_evidence.settings_stream_epoch = 0,
            6 => current.native_evidence.settings_revision = 0,
            7 => current.native_evidence.settings_currentness = NativeSettingsCurrentness::Unproven,
            _ => unreachable!(),
        }
        assert_eq!(
            client.verify_rcs_mapping(&current, 1_000).unwrap(),
            RcsMappingOutcome::Refused(RcsMappingRefusal::IneligibleConversation)
        );
    }

    let (_directory, _config, client, _conversation_id) = client_with_participant("raw-peer");
    let mut old_receipt = observation("raw-peer", 1);
    old_receipt.native_evidence.settings_observed_at_ms = 1;
    assert!(matches!(
        client.verify_rcs_mapping(&old_receipt, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
}

#[test]
fn native_prepare_observation_rejects_unknown_fields() {
    let observation = observation("raw-peer", 1);
    let mut value = serde_json::to_value(&observation).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .insert("unexpected".into(), true.into());
    assert!(serde_json::from_value::<RcsMappingObservation>(value).is_err());
}

fn encrypted_mapping_connection(config: &ClientConfig) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(&config.database_path).unwrap();
    connection
        .execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
    connection
}

#[test]
fn legacy_context_requires_a_fresh_v2_observation_and_preserves_revision_fences() {
    let (_directory, config, client, conversation_id) = client_with_participant("raw-peer");
    assert!(matches!(
        client
            .verify_rcs_mapping(&observation("raw-peer", 1), 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    drop(client);

    let connection = encrypted_mapping_connection(&config);
    connection
        .execute(
            "UPDATE metadata SET v=? WHERE k='rcs_mapping_context_v1'",
            [r#"{"link_generation":1,"session_generation":1,"context_revision":1}"#],
        )
        .unwrap();
    drop(connection);

    let client = open(&config);
    let mut retired = observation("raw-peer", 2);
    retired.context_revision = 0;
    retired.native_evidence.lifetime.context_revision = 0;
    retired.carrier_binding.route_context_revision = 0;
    assert_eq!(
        client.verify_rcs_mapping(&retired, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::RetiredContext)
    );
    assert!(client.rcs_mapping(conversation_id).unwrap().is_some());

    let mut fresh = observation("raw-peer", 2);
    fresh.context_revision = 2;
    fresh.native_evidence.lifetime.context_revision = 2;
    fresh.carrier_binding.route_context_revision = 2;
    let RcsMappingOutcome::Mapped(mapping) = client.verify_rcs_mapping(&fresh, 1_000).unwrap()
    else {
        panic!("fresh v2 observation should replace the legacy context");
    };
    assert_eq!(mapping.mapping_revision, 2);

    let mut replay = observation("raw-peer", 1);
    replay.context_revision = 1;
    replay.native_evidence.lifetime.context_revision = 1;
    replay.carrier_binding.route_context_revision = 1;
    assert_eq!(
        client.verify_rcs_mapping(&replay, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::RetiredContext)
    );
}

#[test]
fn same_revision_payload_contradiction_invalidates_old_mapping_authority() {
    let (_directory, _config, client, conversation_id) = client_with_participant("raw-peer");
    assert!(matches!(
        client
            .verify_rcs_mapping(&observation("raw-peer", 1), 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    let mut contradictory = observation("raw-peer", 2);
    contradictory.mapping_revision = 2;
    contradictory.outgoing.sim_payload.two += 1;

    assert_eq!(
        client.verify_rcs_mapping(&contradictory, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::RetiredContext)
    );
    assert!(client.rcs_mapping(conversation_id).unwrap().is_none());
}

#[test]
fn initial_mapping_requires_one_sim_participant_id_join_before_card_validation() {
    let (_directory, _config, client, _conversation_id) = client_with_participant("raw-peer");
    let mut mismatched = observation("raw-peer", 1);
    mismatched.outgoing.outgoing_id = "conversation-outgoing".into();
    mismatched.native_evidence.current_settings_sims[0].outgoing_id =
        "conversation-outgoing".into();
    assert_eq!(
        client.verify_rcs_mapping(&mismatched, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::IneligibleConversation)
    );

    let (_directory, _config, client, _conversation_id) = client_with_participant("raw-peer");
    let mut duplicate = observation("raw-peer", 1);
    let mut other = duplicate.native_evidence.current_settings_sims[0].clone();
    other.sim_payload.sim_number += 1;
    other.own_identity_raw = "+12025550101".into();
    other.rcs_chats_enabled = false;
    duplicate.native_evidence.current_settings_sims.push(other);
    assert_eq!(
        client.verify_rcs_mapping(&duplicate, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::IneligibleConversation)
    );
}

#[test]
fn bootstrap_resolution_uses_the_same_canonical_lookup_as_verify() {
    let (_directory, _config, client, conversation_id) = client_with_participant("raw-peer");
    let google_id = observation("raw-peer", 1).google_conversation_id;
    assert_eq!(
        client
            .resolve_rcs_bootstrap_conversation("raw-peer", &google_id)
            .unwrap(),
        RcsBootstrapResolution::Resolved { conversation_id }
    );
    assert!(matches!(
        client
            .verify_rcs_mapping(&observation("raw-peer", 1), 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(mapping) if mapping.conversation_id == conversation_id
    ));

    let international = format!("+{}{}", "1202", "5550123");
    let formatted = format!("+{} {}", "1", "202 555 0123");
    let (_directory, _config, client, conversation_id) = client_with_participant(&formatted);
    assert_eq!(
        client
            .resolve_rcs_bootstrap_conversation(&international, &google_id)
            .unwrap(),
        RcsBootstrapResolution::Resolved { conversation_id }
    );
}

#[test]
fn bootstrap_resolution_refuses_missing_invalid_and_conflicting_candidates() {
    let (_directory, _config, client, _conversation_id) = client_with_participant("2025550123");
    let google_id = observation("raw-peer", 1).google_conversation_id;
    let international = format!("+{}{}", "1202", "5550123");
    assert_eq!(
        client
            .resolve_rcs_bootstrap_conversation(&international, &google_id)
            .unwrap(),
        RcsBootstrapResolution::Unanchored
    );
    assert_eq!(
        client
            .resolve_rcs_bootstrap_conversation("+12025550199", &google_id)
            .unwrap(),
        RcsBootstrapResolution::Missing
    );
    assert_eq!(
        client
            .resolve_rcs_bootstrap_conversation("   ", &google_id)
            .unwrap(),
        RcsBootstrapResolution::InvalidIdentity
    );

    let indexed_duplicate = capture_in_conversation(&client, "raw-dup", "dup-a");
    capture_in_conversation(&client, "raw-dup", "dup-b");
    assert_eq!(
        client
            .resolve_rcs_bootstrap_conversation("raw-dup", &google_id)
            .unwrap(),
        RcsBootstrapResolution::Resolved {
            conversation_id: indexed_duplicate
        }
    );

    let (_directory, _config, client, _conversation_id) = client_with_participant("raw-peer");
    assert!(matches!(
        client
            .verify_rcs_mapping(&observation("raw-peer", 1), 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    assert_eq!(
        client
            .resolve_rcs_bootstrap_conversation("raw-peer", "another-google-conversation")
            .unwrap(),
        RcsBootstrapResolution::AlreadyMappedElsewhere
    );
    capture_in_conversation(&client, "raw-other", "other-row");
    assert_eq!(
        client
            .resolve_rcs_bootstrap_conversation("raw-other", &google_id)
            .unwrap(),
        RcsBootstrapResolution::AlreadyMappedElsewhere
    );
}

#[test]
fn bootstrap_batch_matches_single_candidate_resolution_in_input_order() {
    let (_directory, _config, client, conv_e164) = client_with_participant("+1 202 555 0123");
    let conv_nat = capture_in_conversation(&client, "2025550123", "nat-row");
    let conv_raw = capture_in_conversation(&client, "raw-peer", "peer-row");
    let indexed_duplicate = capture_in_conversation(&client, "raw-dup", "dup-a");
    capture_in_conversation(&client, "raw-dup", "dup-b");
    assert!(matches!(
        client
            .verify_rcs_mapping(&observation("raw-peer", 1), 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(mapping) if mapping.conversation_id == conv_raw
    ));
    capture_in_conversation(&client, "raw-other", "other-row");

    let google = "google-conversation";
    let unmapped = "google-unmapped";
    let candidates = [
        ("raw-other", google),
        ("raw-dup", unmapped),
        ("   ", google),
        ("+12025550199", unmapped),
        ("+12025550123", unmapped),
        ("2025550123", unmapped),
        ("raw-peer", "another-google-conversation"),
        ("raw-peer", google),
    ];
    let expected = [
        RcsBootstrapResolution::AlreadyMappedElsewhere,
        RcsBootstrapResolution::Resolved {
            conversation_id: indexed_duplicate,
        },
        RcsBootstrapResolution::InvalidIdentity,
        RcsBootstrapResolution::Missing,
        RcsBootstrapResolution::Resolved {
            conversation_id: conv_e164,
        },
        RcsBootstrapResolution::Resolved {
            conversation_id: conv_nat,
        },
        RcsBootstrapResolution::AlreadyMappedElsewhere,
        RcsBootstrapResolution::Resolved {
            conversation_id: conv_raw,
        },
    ];
    let batch = client
        .resolve_rcs_bootstrap_conversations(&candidates)
        .unwrap();
    assert_eq!(batch, expected);
    for ((identity, google_id), resolution) in candidates.iter().zip(&batch) {
        assert_eq!(
            client
                .resolve_rcs_bootstrap_conversation(identity, google_id)
                .unwrap(),
            *resolution
        );
    }
}

#[test]
fn bootstrap_batch_accepts_forty_and_rejects_forty_one_candidates() {
    let (_directory, _config, client, _conversation_id) = client_with_participant("raw-peer");
    let google_id = observation("raw-peer", 1).google_conversation_id;
    let candidate = ("raw-peer", google_id.as_str());
    assert_eq!(
        client
            .resolve_rcs_bootstrap_conversations(&[candidate; 40])
            .unwrap()
            .len(),
        40
    );
    assert_eq!(
        client.resolve_rcs_bootstrap_conversations(&[candidate; 41]),
        Err(Error::InvalidRequest("too many bootstrap candidates"))
    );
}

fn seed_contact_book(client: &Client, config: &ClientConfig, book_id: &str, region: &str) {
    client
        .capture_contact_book(
            &serde_json::json!({
                "schema_version": 1,
                "book": {
                    "id": book_id,
                    "owner_device_id": config.device_id.to_string(),
                    "generation": "1",
                    "state": "active",
                    "region": region,
                },
                "contacts": [],
            })
            .to_string(),
        )
        .unwrap();
}

fn observation_in_region(
    participant: &str,
    revision: u64,
    region: &str,
    own_identity: &str,
) -> RcsMappingObservation {
    let mut obs = observation(participant, revision);
    obs.identity_region = region.into();
    obs.selected_sim_own_identity = own_identity.into();
    obs.carrier_binding.own_number_raw = own_identity.into();
    obs.outgoing.own_identity_raw = own_identity.into();
    obs.native_evidence.current_settings_sims[0].own_identity_raw = own_identity.into();
    obs
}

fn setup_national_sms_thread(
    name: &str,
    book_region: &str,
) -> (tempfile::TempDir, ClientConfig, Client, ConversationId) {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let cfg = config(&directory, name, &vault);
    let client = unlocked(&cfg, &vault);
    seed_contact_book(&client, &cfg, &format!("book-{book_region}"), book_region);
    let conversation_id = capture_thread_sms(
        &client,
        "thread-national",
        "sms-national-1",
        Direction::Incoming,
        "2025550123",
    );
    (directory, cfg, client, conversation_id)
}

#[test]
fn national_sms_thread_maps_when_region_provenance_and_attestation_match() {
    let (_directory, cfg, client, conversation_id) =
        setup_national_sms_thread("rcs-mapping-national-mapped", "US");
    let obs = observation_in_region(THREAD_PEER, 1, "US", THREAD_OWN);

    assert_eq!(
        client
            .resolve_rcs_bootstrap_conversation(THREAD_PEER, &obs.google_conversation_id)
            .unwrap(),
        RcsBootstrapResolution::Resolved { conversation_id }
    );
    let RcsMappingOutcome::Mapped(mapping) = client.verify_rcs_mapping(&obs, 1_000).unwrap() else {
        panic!("expected nationally-anchored thread to map");
    };
    assert_eq!(mapping.conversation_id, conversation_id);
    assert_eq!(mapping.proof.canonical_participant, THREAD_PEER);

    let conn = encrypted_mapping_connection(&cfg);
    let guarded: String = conn
        .query_row(
            "SELECT v FROM metadata WHERE k=?",
            [format!("rcs_receive_guarded:{conversation_id}")],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(guarded, "1");
}

#[test]
fn national_sms_thread_refuses_when_contact_book_regions_conflict_or_provenance_invalid() {
    // Two distinct contact-book regions ("US" and "CA").
    {
        let (_directory, cfg, client, _conversation_id) =
            setup_national_sms_thread("rcs-mapping-national-two-books", "US");
        seed_contact_book(&client, &cfg, "book-CA", "CA");
        let obs = observation_in_region(THREAD_PEER, 1, "US", THREAD_OWN);
        assert_eq!(
            client
                .resolve_rcs_bootstrap_conversation(THREAD_PEER, &obs.google_conversation_id)
                .unwrap(),
            RcsBootstrapResolution::Unanchored
        );
        assert_eq!(
            client.verify_rcs_mapping(&obs, 1_000).unwrap(),
            RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationMissing)
        );
    }

    // Provenance absent (deleted), "", "*", and mismatched ("CA" with "US" book).
    for mutation in [None, Some(""), Some("*"), Some("CA")] {
        let (_directory, cfg, client, conversation_id) =
            setup_national_sms_thread("rcs-mapping-national-provenance", "US");
        let conn = encrypted_mapping_connection(&cfg);
        let key = format!("conversation_counterpart_region:{conversation_id}");
        match mutation {
            None => {
                conn.execute("DELETE FROM metadata WHERE k=?", [&key])
                    .unwrap();
            }
            Some(value) => {
                conn.execute(
                    "INSERT OR REPLACE INTO metadata(k,v) VALUES(?,?)",
                    rusqlite::params![key, value],
                )
                .unwrap();
            }
        }
        drop(conn);

        let obs = observation_in_region(THREAD_PEER, 1, "US", THREAD_OWN);
        assert_eq!(
            client
                .resolve_rcs_bootstrap_conversation(THREAD_PEER, &obs.google_conversation_id)
                .unwrap(),
            RcsBootstrapResolution::Unanchored,
            "mutation={mutation:?}"
        );
        assert_eq!(
            client.verify_rcs_mapping(&obs, 1_000).unwrap(),
            RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationMissing),
            "mutation={mutation:?}"
        );
    }
}

#[test]
fn national_sms_thread_refuses_observation_region_and_own_country_mismatches() {
    // Observation identity_region mismatch ("CA" while book and provenance are "US").
    {
        let (_directory, _cfg, client, conversation_id) =
            setup_national_sms_thread("rcs-mapping-national-obs-region", "US");
        let obs = observation_in_region(THREAD_PEER, 1, "CA", THREAD_OWN);
        assert_eq!(
            client
                .resolve_rcs_bootstrap_conversation(THREAD_PEER, &obs.google_conversation_id)
                .unwrap(),
            RcsBootstrapResolution::Resolved { conversation_id }
        );
        assert_eq!(
            client.verify_rcs_mapping(&obs, 1_000).unwrap(),
            RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationMissing)
        );
    }

    // Own number from another country code (+442079460018 and 10-digit non-NANP +522225550100).
    for foreign_own in ["+442079460018", "+522225550100"] {
        let (_directory, _cfg, client, conversation_id) =
            setup_national_sms_thread("rcs-mapping-national-foreign-own", "US");
        let obs = observation_in_region(THREAD_PEER, 1, "US", foreign_own);
        assert_eq!(
            client
                .resolve_rcs_bootstrap_conversation(THREAD_PEER, &obs.google_conversation_id)
                .unwrap(),
            RcsBootstrapResolution::Resolved { conversation_id },
            "foreign_own={foreign_own}"
        );
        assert_eq!(
            client.verify_rcs_mapping(&obs, 1_000).unwrap(),
            RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationMissing),
            "foreign_own={foreign_own}"
        );
    }

    // Prove native_observation_is_current still passes with +442079460018 on an E.164 thread.
    {
        let directory = tempfile::tempdir().unwrap();
        let vault = Vault::new();
        let cfg = config(&directory, "rcs-mapping-e164-foreign-own", &vault);
        let client = unlocked(&cfg, &vault);
        seed_contact_book(&client, &cfg, "book-US", "US");
        let e164_thread = capture_thread_sms(
            &client,
            "thread-e164",
            "sms-e164-1",
            Direction::Incoming,
            THREAD_PEER,
        );
        let obs = observation_in_region(THREAD_PEER, 1, "US", "+442079460018");
        let RcsMappingOutcome::Mapped(mapping) = client.verify_rcs_mapping(&obs, 1_000).unwrap()
        else {
            panic!("expected E.164-anchored thread to still map with +442079460018 own number");
        };
        assert_eq!(mapping.conversation_id, e164_thread);
    }
}

#[test]
fn national_mms_only_thread_remains_unanchored_and_refused() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let cfg = config(&directory, "rcs-mapping-national-mms-only", &vault);
    let client = unlocked(&cfg, &vault);
    seed_contact_book(&client, &cfg, "book-US", "US");
    client
        .set_mms_own_address(THREAD_SUBSCRIPTION, THREAD_OWN)
        .unwrap();
    capture_thread_mms(
        &client,
        "thread-mms-only",
        "mms-national-1",
        Direction::Incoming,
        Some("2025550123"),
        &[THREAD_OWN],
    );

    let obs = observation_in_region(THREAD_PEER, 1, "US", THREAD_OWN);
    assert_eq!(
        client
            .resolve_rcs_bootstrap_conversation(THREAD_PEER, &obs.google_conversation_id)
            .unwrap(),
        RcsBootstrapResolution::Unanchored
    );
    assert_eq!(
        client.verify_rcs_mapping(&obs, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationMissing)
    );
}

#[test]
fn national_sms_thread_with_third_party_remains_uncertain() {
    let (_directory, _cfg, client, _conversation_id) =
        setup_national_sms_thread("rcs-mapping-national-third-party", "US");
    capture_thread_sms(
        &client,
        "thread-national",
        "sms-other",
        Direction::Outgoing,
        THREAD_OTHER,
    );

    let obs = observation_in_region(THREAD_PEER, 1, "US", THREAD_OWN);
    assert_eq!(
        client
            .resolve_rcs_bootstrap_conversation(THREAD_PEER, &obs.google_conversation_id)
            .unwrap(),
        RcsBootstrapResolution::Uncertain
    );
    assert_eq!(
        client.verify_rcs_mapping(&obs, 1_000).unwrap(),
        RcsMappingOutcome::Refused(RcsMappingRefusal::PeppyConversationUncertain)
    );
}

fn publish_linked_gateway(gateway: &SendGateway, linked_since_ms: i64) {
    gateway
        .client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: gateway.config.device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: 1_000,
                capability_revision: 1,
                feature_bits: 0,
                linked_since_ms: Some(linked_since_ms),
            },
            &[],
            1_000,
        )
        .unwrap();
}

fn bootstrap_candidate(
    identity: &str,
    last_message_ms: Option<i64>,
    live_trigger_sent_at_ms: Option<i64>,
) -> peppy_client_core::RcsBootstrapCandidate<'_> {
    peppy_client_core::RcsBootstrapCandidate {
        participant_identity: identity,
        google_conversation_id: "google-conversation",
        last_message_ms,
        live_trigger_sent_at_ms,
    }
}

#[test]
fn bootstrap_candidates_wait_until_the_link_is_caught_up() {
    let gateway = send_gateway("rcs-candidate-deferred");
    publish_linked_gateway(&gateway, 1_000_000_000);
    let candidates = [bootstrap_candidate(THREAD_PEER, Some(1_100_000_000), None)];
    assert_eq!(
        gateway
            .client
            .resolve_rcs_bootstrap_candidates(&candidates, 1_500_000_000)
            .unwrap(),
        vec![RcsBootstrapResolution::Deferred]
    );
}

#[test]
fn bootstrap_candidates_create_or_stay_dormant_by_activity_after_the_floor() {
    let gateway = send_gateway("rcs-candidate-create");
    publish_linked_gateway(&gateway, 1_000_000_000);
    catch_up_initial_replay(&gateway.client, 0);
    // The floor is linked_since minus the 15-minute backfill window: 999_100_000 at this time.
    let candidates = [
        bootstrap_candidate(THREAD_PEER, Some(1_100_000_000), None),
        bootstrap_candidate(THREAD_OTHER, Some(900_000_000), None),
        bootstrap_candidate(THREAD_OTHER, Some(900_000_000), Some(1_100_000_000)),
    ];
    assert_eq!(
        gateway
            .client
            .resolve_rcs_bootstrap_candidates(&candidates, 1_500_000_000)
            .unwrap(),
        vec![
            RcsBootstrapResolution::Create,
            RcsBootstrapResolution::Dormant,
            RcsBootstrapResolution::Create,
        ]
    );
}

#[test]
fn bootstrap_candidates_resolve_an_existing_thread_without_creating() {
    let (_directory, _config, client, conversation) = client_with_participant(THREAD_PEER);
    let candidates = [bootstrap_candidate(THREAD_PEER, Some(1_100_000_000), None)];
    assert_eq!(
        client
            .resolve_rcs_bootstrap_candidates(&candidates, 1_500_000_000)
            .unwrap(),
        vec![RcsBootstrapResolution::Resolved {
            conversation_id: conversation
        }]
    );
}

#[test]
fn bootstrap_candidates_refuse_own_and_non_e164_identities() {
    let (_directory, client) = thread_gateway("rcs-candidate-refused");
    let candidates = [
        bootstrap_candidate("2025550123", Some(1_100_000_000), None),
        bootstrap_candidate(THREAD_OWN, Some(1_100_000_000), None),
    ];
    assert_eq!(
        client
            .resolve_rcs_bootstrap_candidates(&candidates, 1_500_000_000)
            .unwrap(),
        vec![
            RcsBootstrapResolution::Missing,
            RcsBootstrapResolution::Missing
        ]
    );
}

#[test]
fn bootstrap_candidates_reject_batches_over_the_limit() {
    let (_directory, client) = thread_gateway_without_own_number("rcs-candidate-limit");
    let candidates = vec![bootstrap_candidate(THREAD_PEER, None, None); 41];
    assert!(matches!(
        client.resolve_rcs_bootstrap_candidates(&candidates, 1_500_000_000),
        Err(peppy_client_core::Error::InvalidRequest(_))
    ));
}

#[test]
fn bootstrap_candidates_refuse_uk_and_us_national_aliases_as_unanchored() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let cfg = config(&directory, "rcs-candidate-national-alias", &vault);
    let client = unlocked(&cfg, &vault);
    seed_contact_book(&client, &cfg, "book-us", "US");
    capture_thread_sms(
        &client,
        "thread-us-national",
        "sms-us-national",
        Direction::Incoming,
        "8018649994",
    );
    capture_thread_sms(
        &client,
        "thread-uk-national",
        "sms-uk-national",
        Direction::Incoming,
        "020-7946-0018",
    );
    let candidates = [
        bootstrap_candidate("+18018649994", Some(1_100_000_000), None),
        bootstrap_candidate("+442079460018", Some(1_100_000_000), None),
    ];
    let resolved = client
        .resolve_rcs_bootstrap_candidates(&candidates, 1_500_000_000)
        .unwrap();
    // The US digits thread is the same number in the vault region, so the ordinary lookup resolves
    // it before the national-alias guard runs. The UK formatted alias has no such anchor.
    assert!(matches!(
        resolved.as_slice(),
        [
            RcsBootstrapResolution::Resolved { .. },
            RcsBootstrapResolution::Unanchored
        ]
    ));
}

#[test]
fn bootstrap_candidates_refuse_invalidated_and_identity_claimed_google_ids() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let cfg = config(&directory, "rcs-candidate-google-claimed", &vault);
    let client = unlocked(&cfg, &vault);
    let conn = encrypted_mapping_connection(&cfg);
    conn.execute(
        "INSERT INTO rcs_conversation_mappings(peppy_conversation_id,google_conversation_id,class,proof_version,proof_hash,mapping_revision,verified_at_ms,invalidated_at_ms,invalidation_code) VALUES(?1,'google-invalidated','one_to_one',1,zeroblob(32),1,1,2,'context_changed')",
        [ConversationId::new().to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO rcs_message_identities(google_message_id,google_conversation_id,conversation_id,ownership_generation,message_id) VALUES('retained-message','google-identity',?1,1,NULL)",
        [ConversationId::new().to_string()],
    )
    .unwrap();
    let candidate =
        |google_conversation_id: &'static str| peppy_client_core::RcsBootstrapCandidate {
            participant_identity: "+14155552671",
            google_conversation_id,
            last_message_ms: Some(1_100_000_000),
            live_trigger_sent_at_ms: None,
        };
    for google_conversation_id in ["google-invalidated", "google-identity"] {
        assert_eq!(
            client
                .resolve_rcs_bootstrap_candidates(
                    &[candidate(google_conversation_id)],
                    1_500_000_000
                )
                .unwrap(),
            vec![RcsBootstrapResolution::AlreadyMappedElsewhere],
            "{google_conversation_id}"
        );
    }
}
