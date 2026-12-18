#[cfg(test)]
mod tests {
    use super::*;
    use crate::reaction_tests::{
        Fixture, mark_link_linked, reopen_unlocked, seed_message, seed_rcs_identity,
    };
    use crate::{
        Client, ConversationId, Direction, RcsCapabilityState, RcsLinkStatusEvent,
        RcsObservationProvenance, RcsProjectedRecord, Transport,
    };

    fn setup() -> (Fixture, crate::MessageId, ConversationId) {
        let fixture = Fixture::new();
        let conversation = ConversationId::new();
        let message = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "hello",
            conversation,
        );
        seed_rcs_identity(&fixture, message, conversation, "google-message");
        fixture.execute(&format!(
            "INSERT INTO rcs_lane_ownership(conversation_id,owner,ownership_generation,detector_floor,proof_time_ms,observed_detector_high_water)
             VALUES('{conversation}','link',1,0,0,0)"
        ));
        fixture.execute(&format!(
            "INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms)
             VALUES('{conversation}','google-conversation','{}','live',1,'digest',1,'token',1,1)", fixture.device_id
        ));
        fixture.execute(&format!("INSERT INTO metadata(k,v) VALUES('rcs_link_owner_google:{conversation}','google-conversation')"));
        let mut settings = fixture.client.gateway_settings().unwrap();
        settings.sms_sync_enabled = true;
        settings.phone_read_enabled = true;
        fixture.client.set_gateway_settings(settings).unwrap();
        mark_link_linked(&fixture);
        (fixture, message, conversation)
    }

    #[test]
    fn initializes_local_storage_without_a_schema_version_change() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE rcs_message_identities(google_message_id TEXT,google_conversation_id TEXT,conversation_id TEXT,ownership_generation INTEGER,message_id TEXT);
            CREATE TABLE messages(conversation_id TEXT,local_order INTEGER,actual_sent_at_ms INTEGER,effective_conversation_id TEXT,seen INTEGER);")
            .unwrap();
        super::initialize(&conn).unwrap();
        super::initialize(&conn).unwrap();
        for name in ["rcs_read_effects", "rcs_read_watermarks"] {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=?)",
                    [name],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists, "{name}");
        }
    }

    #[test]
    fn user_read_queues_and_rule_does_not() {
        let (fixture, message, conversation) = setup();
        {
            let mut store = fixture.client.lock().unwrap();
            let (conn, ctx) = store.parts();
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            phone_read::enqueue_phone_read_effect_tx(&tx, message, 10, &ctx, ReadOrigin::Rule)
                .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_effects")
                .as_deref(),
            Some("0")
        );
        assert!(fixture.client.mark_seen(message).unwrap());
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_effects")
                .as_deref(),
            Some("1")
        );
        let reply = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Outgoing,
            "reply",
            conversation,
        );
        seed_rcs_identity(&fixture, reply, conversation, "google-reply");
        let effects = fixture
            .client
            .pending_rcs_read_effects(crate::notifications::now_ms(), 16)
            .unwrap();
        assert_eq!(effects.len(), 1);
        assert!(
            matches!(fixture.client.begin_rcs_read_attempt("google-conversation", crate::notifications::now_ms()).unwrap(),
            RcsReadAttemptDecision::Permit { accepted_latest_ids, .. } if accepted_latest_ids.contains(&"google-reply".to_owned()))
        );
    }

    #[test]
    fn retirement_clears_read_tables() {
        let (fixture, _, conversation) = setup();
        fixture.execute(&format!("INSERT INTO rcs_read_effects(google_conversation_id,lane_conversation_id,created_at_ms,attempts,ownership_generation,read_sort_at_ms,read_local_order,rearm_seq) VALUES('google','{conversation}',1,0,1,1,1,1)"));
        fixture.execute(&format!("INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,ownership_generation) VALUES('google','{conversation}',1,1,1,1)"));
        let mut store = fixture.client.lock().unwrap();
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        phone_read::retire_all_phone_read_effects(&tx).unwrap();
        tx.commit().unwrap();
        for table in ["rcs_read_effects", "rcs_read_watermarks"] {
            let count: i64 = store
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0);
        }
    }

    #[test]
    fn finish_outcomes_and_tokens_preserve_or_retire_attempts() {
        let (fixture, _, conversation) = setup();
        for (outcome, expected) in [
            (RcsReadOutcome::Marked, None),
            (RcsReadOutcome::AlreadyRead, None),
            (RcsReadOutcome::NotLatest, None),
            (RcsReadOutcome::Rejected, None),
            (RcsReadOutcome::Busy, Some("1")),
            (RcsReadOutcome::Unavailable, Some("1")),
            (RcsReadOutcome::NotLatestFromMe, Some("2")),
            (RcsReadOutcome::OutcomeUnknown, None),
        ] {
            fixture.execute(&format!("INSERT OR REPLACE INTO rcs_read_effects(google_conversation_id,lane_conversation_id,created_at_ms,attempts,ownership_generation,read_sort_at_ms,read_local_order,rearm_seq,in_flight_token,reserved_rearm_seq) VALUES('google','{conversation}',123,2,1,1,1,123,123,123)"));
            fixture
                .client
                .finish_rcs_read_attempt("google", 122, outcome)
                .unwrap();
            assert_eq!(fixture.query_text("SELECT attempts FROM rcs_read_effects WHERE google_conversation_id='google'").as_deref(), Some("2"));
            fixture
                .client
                .finish_rcs_read_attempt("google", 123, outcome)
                .unwrap();
            assert_eq!(fixture.query_text("SELECT attempts FROM rcs_read_effects WHERE google_conversation_id='google'").as_deref(), expected);
        }
    }

    #[test]
    fn unseen_blocks_pending_and_begin_then_expired_and_unowned_are_dropped() {
        let (fixture, message, conversation) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        let unseen = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "unread",
            conversation,
        );
        seed_rcs_identity(&fixture, unseen, conversation, "unseen");
        let now = crate::notifications::now_ms();
        assert!(
            fixture
                .client
                .pending_rcs_read_effects(now, 16)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Wait
        );
        fixture.execute("UPDATE rcs_read_effects SET created_at_ms=1");
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Dropped
        );
        fixture.execute(&format!(
            "INSERT INTO rcs_read_effects(google_conversation_id,lane_conversation_id,created_at_ms,attempts,ownership_generation,read_sort_at_ms,read_local_order,rearm_seq) VALUES('google-conversation','{conversation}',{now},3,1,1,1,1)"
        ));
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Dropped
        );
        fixture.execute(&format!(
            "INSERT INTO rcs_read_effects(google_conversation_id,lane_conversation_id,created_at_ms,attempts,ownership_generation,read_sort_at_ms,read_local_order,rearm_seq) VALUES('google-conversation','{conversation}',{now},0,1,1,1,1)"
        ));
        fixture.execute(&format!(
            "UPDATE rcs_lane_ownership SET owner='provider' WHERE conversation_id='{conversation}'"
        ));
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Dropped
        );
    }

    #[test]
    fn disabled_reads_do_not_backfill_and_restore_guard_prevents_queueing() {
        let (fixture, message, conversation) = setup();
        fixture.execute("UPDATE gateway_settings SET phone_read_enabled=0 WHERE id=1");
        assert!(fixture.client.mark_seen(message).unwrap());
        fixture.execute("UPDATE gateway_settings SET phone_read_enabled=1 WHERE id=1");
        assert!(
            fixture
                .client
                .pending_rcs_read_effects(crate::notifications::now_ms(), 16)
                .unwrap()
                .is_empty()
        );
        let other = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "other",
            conversation,
        );
        seed_rcs_identity(&fixture, other, conversation, "other-google");
        fixture.client.mark_restored_gateway().unwrap();
        assert!(fixture.client.mark_seen(other).unwrap());
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_effects")
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn outgoing_message_never_enqueues_effect() {
        let (fixture, _, conversation) = setup();
        let outgoing = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Outgoing,
            "outgoing",
            conversation,
        );
        seed_rcs_identity(&fixture, outgoing, conversation, "outgoing-google");
        let store = fixture.client.lock().unwrap();
        enqueue_effect(&store.conn, outgoing, 1).unwrap();
        let count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM rcs_read_effects", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn same_millisecond_rearm_survives_old_finish() {
        let (fixture, message, _) = setup();
        {
            let store = fixture.client.lock().unwrap();
            enqueue_effect(&store.conn, message, 123).unwrap();
            enqueue_effect(&store.conn, message, 123).unwrap();
        }
        fixture
            .client
            .finish_rcs_read_attempt("google-conversation", 123, RcsReadOutcome::Marked)
            .unwrap();
        assert_eq!(
            fixture
                .query_text("SELECT created_at_ms FROM rcs_read_effects")
                .as_deref(),
            Some("124")
        );
    }

    #[test]
    fn incoming_rcs_without_identity_does_not_queue() {
        let (fixture, known, conversation) = setup();
        let message = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "capture",
            conversation,
        );
        fixture.execute(&format!(
            "UPDATE messages SET seen=1,sort_at_ms=200 WHERE id='{known}'"
        ));
        fixture.execute(&format!(
            "UPDATE messages SET sort_at_ms=100 WHERE id='{message}'"
        ));
        let store = fixture.client.lock().unwrap();
        enqueue_effect(&store.conn, message, 123).unwrap();
        let count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM rcs_read_effects", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn conflicted_mirror_id_is_not_accepted_even_from_identity() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        fixture.execute("UPDATE rcs_mirror_ids SET conflicted=1 WHERE mirror_id='google-message'");
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", crate::notifications::now_ms())
                .unwrap(),
            RcsReadAttemptDecision::Wait
        );
    }

    #[test]
    fn unrelated_newer_rcs_message_does_not_mask_chat_identity() {
        let (fixture, message, conversation) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        let unrelated = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "unrelated",
            conversation,
        );
        fixture.execute(&format!(
            "UPDATE messages SET seen=1 WHERE id='{unrelated}'"
        ));
        assert!(matches!(
            fixture.client.begin_rcs_read_attempt("google-conversation", crate::notifications::now_ms()).unwrap(),
            RcsReadAttemptDecision::Permit { accepted_latest_ids, .. } if accepted_latest_ids == vec!["google-message"]
        ));
    }

    #[test]
    fn existing_v70_schema_can_recreate_read_storage() {
        let (fixture, _, _) = setup();
        let store = fixture.client.lock().unwrap();
        store
            .conn
            .execute_batch(
                "DROP TABLE rcs_read_effects; DROP TABLE rcs_read_watermarks;
             DROP INDEX rcs_message_identities_google_conversation;",
            )
            .unwrap();
        initialize(&store.conn).unwrap();
        for name in [
            "rcs_read_effects",
            "rcs_read_watermarks",
            "rcs_message_identities_google_conversation",
        ] {
            let exists: bool = store
                .conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name=?)",
                    [name],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists);
        }
    }

    #[test]
    fn markers_mark_only_eligible_messages_and_repeat_is_noop() {
        let (fixture, first, conversation) = setup();
        let later = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "later",
            conversation,
        );
        fixture.execute(&format!(
            "UPDATE messages SET actual_sent_at_ms=200 WHERE id='{later}'"
        ));
        let marker = RcsReadMarker {
            google_conversation_id: "google-conversation".into(),
            read_through_ms: 100,
        };
        let report = fixture
            .client
            .apply_rcs_read_markers(std::slice::from_ref(&marker))
            .unwrap();
        assert_eq!(
            report,
            RcsReadMarkerReport {
                marked: 1,
                more: false,
                accepted: true
            }
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{first}'"))
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{later}'"))
                .as_deref(),
            Some("0")
        );
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker])
                .unwrap()
                .marked,
            0
        );
        assert_eq!(
            fixture
                .query_text("SELECT sweep_state FROM rcs_read_watermarks")
                .as_deref(),
            Some("0")
        );
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_effects")
                .as_deref(),
            Some("0")
        );
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM phone_read_effects")
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn markers_reject_when_gate_disabled() {
        let (fixture, _, _) = setup();
        fixture.execute("UPDATE gateway_settings SET phone_read_enabled=0 WHERE id=1");
        let report = fixture
            .client
            .apply_rcs_read_markers(&[RcsReadMarker {
                google_conversation_id: "google-conversation".into(),
                read_through_ms: 1,
            }])
            .unwrap();
        assert_eq!(
            report,
            RcsReadMarkerReport {
                marked: 0,
                more: false,
                accepted: false
            }
        );
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_watermarks")
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn markers_ignore_messages_without_this_chat_identity() {
        let (fixture, first, conversation) = setup();
        let other = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "other",
            conversation,
        );
        fixture.execute(&format!("INSERT INTO rcs_message_identities VALUES('other-message','other-chat','{conversation}',1,'{other}')"));
        let marker = RcsReadMarker {
            google_conversation_id: "google-conversation".into(),
            read_through_ms: 10,
        };
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker])
                .unwrap()
                .marked,
            1
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{first}'"))
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{other}'"))
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn stale_generation_watermark_cannot_mark_after_cutover() {
        let (fixture, message, conversation) = setup();
        fixture.execute(&format!("INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,ownership_generation) VALUES('google-conversation','{conversation}',10,1,1,1)"));
        fixture.execute(&format!("UPDATE rcs_lane_ownership SET ownership_generation=2 WHERE conversation_id='{conversation}'"));
        fixture.execute(&format!(
            "UPDATE rcs_message_identities SET ownership_generation=2 WHERE message_id='{message}'"
        ));
        let report = fixture.client.apply_rcs_read_markers(&[]).unwrap();
        assert_eq!(report.marked, 0);
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{message}'"))
                .as_deref(),
            Some("0")
        );
        {
            let mut store = fixture.client.lock().unwrap();
            let (conn, ctx) = store.parts();
            mark_ingested(conn, &ctx, "google-conversation", message, Some(1)).unwrap();
        }
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{message}'"))
                .as_deref(),
            Some("0")
        );
        let marker = RcsReadMarker {
            google_conversation_id: "google-conversation".into(),
            read_through_ms: 5,
        };
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker])
                .unwrap()
                .marked,
            1
        );
    }

    #[test]
    fn stale_generation_effect_is_not_pending_and_is_dropped() {
        let (fixture, message, conversation) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        fixture.execute(&format!("UPDATE rcs_lane_ownership SET ownership_generation=2 WHERE conversation_id='{conversation}'"));
        let now = crate::notifications::now_ms();
        assert!(
            fixture
                .client
                .pending_rcs_read_effects(now, 16)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Dropped
        );
    }

    #[test]
    fn newer_seen_incoming_identity_drops_older_user_effect() {
        let (fixture, first, conversation) = setup();
        assert!(fixture.client.mark_seen(first).unwrap());
        let second = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "rule",
            conversation,
        );
        seed_rcs_identity(&fixture, second, conversation, "newer");
        fixture.execute(&format!("UPDATE messages SET seen=1 WHERE id='{second}'"));
        let now = crate::notifications::now_ms();
        assert!(
            fixture
                .client
                .pending_rcs_read_effects(now, 16)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Dropped
        );
    }

    #[test]
    fn phone_rule_mark_seen_cannot_authorize_whole_chat() {
        let (fixture, first, conversation) = setup();
        let now = crate::notifications::now_ms();
        fixture.client.publish_phone_rules_capability(now).unwrap();
        let rules: peppy_phone_rules::RuleSet = serde_json::from_value(serde_json::json!({
            "rules": [{
                "id": "mark", "trigger": "messageReceived",
                "conditions": [{"type": "address", "anyOf": ["+15550100"]}],
                "actions": ["markSeen"]
            }]
        }))
        .unwrap();
        fixture
            .client
            .set_phone_rule_set(fixture.device_id, "dev.peppy.rules", "Rules", &rules, now)
            .unwrap();
        fixture.client.run_phone_rules(now, 0).unwrap();
        assert!(fixture.client.mark_seen(first).unwrap());
        let second = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "rule",
            conversation,
        );
        seed_rcs_identity(&fixture, second, conversation, "newer-rule-message");
        fixture.execute(&format!(
            "UPDATE messages SET source_device_id='{device}',sort_at_ms={now},actual_sent_at_ms={now},
             payload=json_set(payload,'$.source_device_id','{device}','$.sent_at_ms',{now}) WHERE id='{second}'",
            device=fixture.device_id,
        ));
        assert_eq!(
            fixture
                .client
                .run_phone_rules(now, 0)
                .unwrap()
                .messages_matched,
            1
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{second}'"))
                .as_deref(),
            Some("1")
        );
        assert!(
            fixture
                .client
                .pending_rcs_read_effects(now, 16)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Dropped
        );
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_effects")
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn rearmed_effect_survives_old_in_flight_finish_and_busy_returns_attempt() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        let now = crate::notifications::now_ms();
        let RcsReadAttemptDecision::Permit {
            attempt_token: old_token,
            ..
        } = fixture
            .client
            .begin_rcs_read_attempt("google-conversation", now)
            .unwrap()
        else {
            panic!("first permit")
        };
        {
            let store = fixture.client.lock().unwrap();
            enqueue_effect(&store.conn, message, now).unwrap();
        }
        assert!(
            fixture
                .client
                .pending_rcs_read_effects(now, 16)
                .unwrap()
                .is_empty()
        );
        fixture
            .client
            .finish_rcs_read_attempt("google-conversation", old_token, RcsReadOutcome::Marked)
            .unwrap();
        let RcsReadAttemptDecision::Permit {
            attempt_token: new_token,
            ..
        } = fixture
            .client
            .begin_rcs_read_attempt("google-conversation", now)
            .unwrap()
        else {
            panic!("rearmed permit")
        };
        assert_ne!(old_token, new_token);
        fixture
            .client
            .finish_rcs_read_attempt("google-conversation", new_token, RcsReadOutcome::Busy)
            .unwrap();
        assert_eq!(
            fixture
                .query_text("SELECT attempts FROM rcs_read_effects")
                .as_deref(),
            Some("0")
        );
        assert!(matches!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Permit { .. }
        ));
    }

    #[test]
    fn in_flight_at_attempt_cap_is_not_cleaned_before_finish() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        let now = crate::notifications::now_ms();
        let RcsReadAttemptDecision::Permit { attempt_token, .. } = fixture
            .client
            .begin_rcs_read_attempt("google-conversation", now)
            .unwrap()
        else {
            panic!("permit")
        };
        fixture.execute("UPDATE rcs_read_effects SET attempts=3");
        assert!(
            fixture
                .client
                .pending_rcs_read_effects(now, 16)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_effects")
                .as_deref(),
            Some("1")
        );
        fixture
            .client
            .finish_rcs_read_attempt(
                "google-conversation",
                attempt_token,
                RcsReadOutcome::Unavailable,
            )
            .unwrap();
        assert_eq!(
            fixture
                .query_text("SELECT attempts FROM rcs_read_effects")
                .as_deref(),
            Some("2")
        );
    }

    #[test]
    fn token_counter_survives_effect_deletion() {
        let (fixture, message, _) = setup();
        let store = fixture.client.lock().unwrap();
        enqueue_effect(&store.conn, message, 123).unwrap();
        let first: i64 = store
            .conn
            .query_row("SELECT rearm_seq FROM rcs_read_effects", [], |row| {
                row.get(0)
            })
            .unwrap();
        store
            .conn
            .execute("DELETE FROM rcs_read_effects", [])
            .unwrap();
        enqueue_effect(&store.conn, message, 123).unwrap();
        let second: i64 = store
            .conn
            .query_row("SELECT rearm_seq FROM rcs_read_effects", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(second > first);
        drop(store);
        fixture
            .client
            .finish_rcs_read_attempt("google-conversation", first, RcsReadOutcome::Marked)
            .unwrap();
        assert_eq!(
            fixture
                .query_text("SELECT rearm_seq FROM rcs_read_effects")
                .unwrap()
                .parse::<i64>()
                .unwrap(),
            second
        );
    }

    #[test]
    fn transient_wait_moves_effect_behind_other_pending_lanes() {
        let (fixture, _, _) = setup();
        let now = crate::notifications::now_ms();
        for index in 0..17 {
            let conversation = ConversationId::new();
            let google = format!("fair-{index:02}");
            fixture.execute(&format!("INSERT INTO rcs_lane_ownership(conversation_id,owner,ownership_generation,detector_floor,proof_time_ms,observed_detector_high_water) VALUES('{conversation}','link',1,0,0,0)"));
            fixture.execute(&format!("INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES('{conversation}','{google}','{}','live',1,'digest',1,'token',1,1)", fixture.device_id));
            fixture.execute(&format!("INSERT INTO metadata(k,v) VALUES('rcs_link_owner_google:{conversation}','{google}')"));
            fixture.execute(&format!("INSERT INTO rcs_read_effects(google_conversation_id,lane_conversation_id,created_at_ms,attempts,ownership_generation,read_sort_at_ms,read_local_order,rearm_seq) VALUES('{google}','{conversation}',{now},0,1,1,1,1)"));
        }
        let before = fixture.client.pending_rcs_read_effects(now, 16).unwrap();
        assert!(
            before
                .iter()
                .any(|effect| effect.google_conversation_id == "fair-00")
        );
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("fair-00", now)
                .unwrap(),
            RcsReadAttemptDecision::Wait
        );
        let after = fixture.client.pending_rcs_read_effects(now, 16).unwrap();
        assert_eq!(after.len(), 16);
        assert!(
            after
                .iter()
                .all(|effect| effect.google_conversation_id != "fair-00")
        );
    }

    #[test]
    fn marker_batch_continues_and_keeps_maximum() {
        let (fixture, _, conversation) = setup();
        let before = crate::reaction_tests::outbox_count(&fixture);
        for index in 0..100 {
            let message = seed_message(
                &fixture,
                Transport::Rcs,
                Direction::Incoming,
                "batch",
                conversation,
            );
            seed_rcs_identity(&fixture, message, conversation, &format!("batch-{index}"));
        }
        let marker = RcsReadMarker {
            google_conversation_id: "google-conversation".into(),
            read_through_ms: 10,
        };
        let report = fixture.client.apply_rcs_read_markers(&[marker]).unwrap();
        assert_eq!(report.marked, 100);
        assert!(report.more);
        let report = fixture.client.apply_rcs_read_markers(&[]).unwrap();
        assert_eq!(report.marked, 1);
        assert!(!report.more);
        assert_eq!(crate::reaction_tests::outbox_count(&fixture) - before, 101);
        let old = RcsReadMarker {
            google_conversation_id: "google-conversation".into(),
            read_through_ms: 5,
        };
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[old])
                .unwrap()
                .marked,
            0
        );
        assert_eq!(
            fixture
                .query_text("SELECT read_through_ms FROM rcs_read_watermarks")
                .as_deref(),
            Some("10")
        );
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_effects")
                .as_deref(),
            Some("0")
        );
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM phone_read_effects")
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn ingest_helper_honors_watermark_and_gate() {
        let (fixture, first, conversation) = setup();
        fixture.execute(&format!("INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,ownership_generation) VALUES('google-conversation','{conversation}',10,1,0,1)"));
        let later = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "later",
            conversation,
        );
        {
            let mut store = fixture.client.lock().unwrap();
            let (conn, ctx) = store.parts();
            mark_ingested(conn, &ctx, "google-conversation", first, Some(10)).unwrap();
            mark_ingested(conn, &ctx, "google-conversation", later, Some(11)).unwrap();
        }
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{first}'"))
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{later}'"))
                .as_deref(),
            Some("0")
        );
        fixture.execute("UPDATE gateway_settings SET phone_read_enabled=0 WHERE id=1");
        {
            let mut store = fixture.client.lock().unwrap();
            let (conn, ctx) = store.parts();
            mark_ingested(conn, &ctx, "google-conversation", later, Some(10)).unwrap();
        }
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{later}'"))
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn live_remote_read_creates_effect() {
        let (fixture, message, _) = setup();
        let event = fixture.event(
            crate::DeviceId::new(),
            1,
            1,
            crate::PrivatePayload::ReadState {
                message_id: message,
            },
        );
        assert_eq!(fixture.apply(&event, 1).applied, 1);
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_effects")
                .as_deref(),
            Some("1")
        );
    }

    #[test]
    fn live_remote_gateway_read_does_not_create_effect() {
        let (fixture, message, _) = setup();
        let producer = crate::DeviceId::new();
        fixture.execute(&format!(
            "INSERT INTO rcs_link_status_projection VALUES('{producer}','linked',1,1,1,1,1,0,1)"
        ));
        let event = fixture.event(
            producer,
            1,
            1,
            crate::PrivatePayload::ReadState {
                message_id: message,
            },
        );
        assert_eq!(fixture.apply(&event, 1).applied, 1);
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_effects")
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn historical_remote_read_does_not_create_effect() {
        let (fixture, message, _) = setup();
        let event = fixture.event(
            crate::DeviceId::new(),
            1,
            1,
            crate::PrivatePayload::ReadState {
                message_id: message,
            },
        );
        let wire = serde_json::to_vec(&event).unwrap();
        {
            let mut store = fixture.client.lock().unwrap();
            let (conn, ctx) = store.parts();
            let mut consumed_unknown = false;
            assert!(
                crate::apply_record(conn, &ctx, &wire, 1, true, &mut consumed_unknown)
                    .unwrap()
                    .is_none()
            );
        }
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_effects")
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn sms_rows_and_effect_consumption_refuse_unseen_link_rcs() {
        let (fixture, unread, _) = setup();
        let input = crate::SmsAcquisitionInput {
            source: crate::SmsSource {
                source_generation: "source".into(),
                subscription_id: "sim".into(),
                provider_message_id: "row".into(),
                provider_thread_id: Some("thread".into()),
                broadcast_id: None,
            },
            direction: Direction::Incoming,
            sender_address: Some("+15550100".into()),
            recipients: vec![],
            body: "sms".into(),
            imported: false,
            sent_at_ms: Some(10),
            date_sent_ms: Some(10),
            creator: None,
            provider_read: None,
            source_row_fingerprint: "fingerprint".into(),
        };
        let acquisition = fixture.client.begin_sms_acquisition(input).unwrap();
        let sms = fixture
            .client
            .complete_sms_acquisition(&acquisition.acquisition_id)
            .unwrap()
            .message_id;
        fixture.execute(&format!("UPDATE messages SET effective_conversation_id=(SELECT effective_conversation_id FROM messages WHERE id='{sms}') WHERE id='{unread}'"));
        assert!(fixture.client.mark_seen(sms).unwrap());
        let row = crate::ProviderRowRef {
            source_generation: "source".into(),
            subscription_id: "sim".into(),
            provider_message_id: "row".into(),
            provider_thread_id: "thread".into(),
            provider_date_ms: 10,
            source_row_fingerprint: "fingerprint".into(),
        };
        assert!(
            !fixture
                .client
                .sms_provider_rows_seen(std::slice::from_ref(&row))
                .unwrap()
        );
        assert_eq!(
            fixture
                .client
                .consume_phone_read_effects(
                    &[sms],
                    std::slice::from_ref(&row),
                    crate::notifications::now_ms()
                )
                .unwrap(),
            0
        );
        assert!(fixture.client.mark_seen(unread).unwrap());
        assert!(
            fixture
                .client
                .sms_provider_rows_seen(std::slice::from_ref(&row))
                .unwrap()
        );
        assert_eq!(
            fixture
                .client
                .consume_phone_read_effects(&[sms], &[row], crate::notifications::now_ms())
                .unwrap(),
            1
        );
    }

    #[test]
    fn failed_rcs_reply_does_not_block_older_read() {
        let (fixture, first, conversation) = setup();
        fixture.client.mark_seen(first).unwrap();
        let reply = seed_message(
            &fixture,
            Transport::Sms,
            Direction::Outgoing,
            "reply",
            conversation,
        );
        let command = crate::CommandId::new();
        fixture.execute(&format!(
            "INSERT INTO commands VALUES('{command}','{reply}','{}')",
            fixture.device_id
        ));
        fixture.execute(&format!("INSERT INTO rcs_send_ledger(command_id,tmp_id,mapping_revision,proof_digest,google_conversation_id,attempted_at_ms) VALUES('{command}','tmp',1,zeroblob(32),'google-conversation',1)"));
        let now = crate::notifications::now_ms();
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Wait
        );
        fixture.execute(&format!("INSERT INTO send_status(command_id,producer_device_id,producer_sequence,state) VALUES('{command}','{}',1,'failed_confirmed')", fixture.device_id));
        assert!(matches!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Permit { .. }
        ));
    }
    #[test]
    fn markers_wait_for_a_linked_link_before_accepting() {
        let (fixture, first, _) = setup();
        fixture.execute("DELETE FROM metadata WHERE k='rcs_link_lifecycle_v1'");
        let marker = RcsReadMarker {
            google_conversation_id: "google-conversation".into(),
            read_through_ms: 10,
        };
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(std::slice::from_ref(&marker))
                .unwrap(),
            RcsReadMarkerReport {
                marked: 0,
                more: false,
                accepted: false
            }
        );
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_watermarks")
                .as_deref(),
            Some("0")
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{first}'"))
                .as_deref(),
            Some("0")
        );
        mark_link_linked(&fixture);
        assert_eq!(
            fixture.client.apply_rcs_read_markers(&[marker]).unwrap(),
            RcsReadMarkerReport {
                marked: 1,
                more: false,
                accepted: true
            }
        );
        assert_eq!(
            fixture
                .query_text("SELECT read_through_ms FROM rcs_read_watermarks")
                .as_deref(),
            Some("10")
        );
    }

    #[test]
    fn read_then_reply_waits_for_the_reply_identity_then_permits_its_id() {
        let (fixture, first, conversation) = setup();
        assert!(fixture.client.mark_seen(first).unwrap());
        let reply = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Outgoing,
            "reply",
            conversation,
        );
        let command = crate::CommandId::new();
        fixture.execute(&format!(
            "INSERT INTO commands VALUES('{command}','{reply}','{}')",
            fixture.device_id
        ));
        fixture.execute(&format!("INSERT INTO rcs_send_ledger(command_id,tmp_id,mapping_revision,proof_digest,google_conversation_id,attempted_at_ms) VALUES('{command}','tmp',1,zeroblob(32),'google-conversation',1)"));
        let now = crate::notifications::now_ms();
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Wait
        );
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_read_effects")
                .as_deref(),
            Some("1")
        );
        fixture
            .client
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: fixture.device_id,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: now,
                    capability_revision: 1,
                    feature_bits: 1,
                    linked_since_ms: Some(now),
                },
                &[],
                now,
            )
            .unwrap();
        fixture
            .client
            .ingest_rcs_receive_observation_replying(
                conversation,
                1,
                RcsProjectedRecord {
                    google_message_id: "reply-google".into(),
                    google_conversation_id: "google-conversation".into(),
                    direction: Direction::Outgoing,
                    body: "echo".into(),
                    sent_at_ms: Some(now),
                    tmp_id: None,
                    rcs_reported: false,
                    e2ee_reported: None,
                    alternate_message_ids: Vec::new(),
                    attachments: Vec::new(),
                },
                None,
                RcsObservationProvenance::Live,
                None,
            )
            .unwrap();
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM rcs_message_identities WHERE google_message_id='reply-google' AND message_id IS NOT NULL")
                .as_deref(),
            Some("1")
        );
        assert!(matches!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Permit { accepted_latest_ids, .. }
                if accepted_latest_ids == vec!["reply-google".to_owned()]
        ));
    }

    #[test]
    fn read_queries_use_message_and_identity_indexes() {
        let (fixture, _, _) = setup();
        let store = fixture.client.lock().unwrap();
        let queries: [(String, &[&str]); 20] = [
            (
                pending_effects_sql(),
                &[
                    "rcs_read_effects_attempts",
                    "rcs_message_identities_google_conversation",
                    "messages_rcs_read_unseen_effective",
                ],
            ),
            (
                NEWER_INCOMING_SEEN_SQL.to_owned(),
                &["rcs_message_identities_google_conversation"],
            ),
            (
                UNSEEN_EFFECTIVE_SQL.to_owned(),
                &["messages_rcs_read_unseen_effective"],
            ),
            (
                NEWEST_CHAT_MESSAGE_SQL.to_owned(),
                &["messages_sort", "rcs_message_identities_membership"],
            ),
            (
                ACCEPTED_LATEST_IDS_SQL.to_owned(),
                &[
                    "rcs_message_identities_membership",
                    "rcs_mirror_ids_conversation_source_message",
                ],
            ),
            (
                INBOUND_SWEEP_SQL.to_owned(),
                &[
                    "messages_rcs_read_unseen_lane",
                    "rcs_message_identities_membership",
                ],
            ),
            (
                MARK_INGESTED_COVERED_SQL.to_owned(),
                &["rcs_message_identities_membership"],
            ),
            (
                phone_read::unseen_link_rcs_sql(),
                &["messages_rcs_read_unseen_effective"],
            ),
            (
                QUEUED_WATERMARKS_SQL.to_owned(),
                &["rcs_read_watermarks_queued"],
            ),
            (
                PARKED_WATERMARKS_SQL.to_owned(),
                &["rcs_read_watermarks_parked"],
            ),
            (
                PENDING_SWEEP_SQL.to_owned(),
                &["rcs_read_watermarks_parked"],
            ),
            (
                ADOPT_UNCLAIMED_SQL.to_owned(),
                &["sqlite_autoindex_rcs_read_watermarks_1"],
            ),
            (
                UNCLAIMED_EXISTS_SQL.to_owned(),
                &["sqlite_autoindex_rcs_read_watermarks_1"],
            ),
            (
                UNCLAIMED_READ_SQL.to_owned(),
                &["sqlite_autoindex_rcs_read_watermarks_1"],
            ),
            (
                OVER_UNCLAIMED_SQL.to_owned(),
                &["rcs_read_watermarks_unclaimed"],
            ),
            (
                EVICT_OLDEST_UNCLAIMED_SQL.to_owned(),
                &["rcs_read_watermarks_unclaimed"],
            ),
            (
                ATTEMPT_RESERVATION_SQL.to_owned(),
                &["sqlite_autoindex_rcs_read_effects_1"],
            ),
            (
                LIVE_WATERMARK_SQL.to_owned(),
                &["sqlite_autoindex_rcs_read_watermarks_1"],
            ),
            (
                DROP_EXPIRED_PARKED_SQL.to_owned(),
                &["sqlite_autoindex_rcs_read_watermarks_1"],
            ),
            (
                RETAIN_ADVANCE_SQL.to_owned(),
                &["sqlite_autoindex_rcs_read_watermarks_1"],
            ),
        ];
        for (query, indexes) in queries {
            let parameters = store.conn.prepare(&query).unwrap().parameter_count();
            let mut statement = store
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .unwrap();
            let nulls = vec![rusqlite::types::Value::Null; parameters];
            let details = statement
                .query_map(rusqlite::params_from_iter(nulls), |row| {
                    row.get::<_, String>(3)
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            for detail in &details {
                assert!(
                    !detail.starts_with("SCAN ") || detail == "SCAN CONSTANT ROW",
                    "full scan in {details:?}"
                );
            }
            for index in indexes {
                assert!(
                    details.iter().any(|detail| detail.contains(index)),
                    "{index} unused in {details:?}"
                );
            }
        }
    }
    #[test]
    fn watermark_selections_read_in_index_order_without_a_sort() {
        let (fixture, _, _) = setup();
        let store = fixture.client.lock().unwrap();
        for query in [QUEUED_WATERMARKS_SQL, PARKED_WATERMARKS_SQL] {
            let details = store
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .unwrap()
                .query_map(rusqlite::params![SWEEP_QUEUED, 1_i64], |row| {
                    row.get::<_, String>(3)
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert!(
                !details.iter().any(|detail| detail.contains("TEMP B-TREE")),
                "sort beyond the limit in {details:?}"
            );
        }
    }
    fn scalar(client: &Client, sql: &str) -> i64 {
        client
            .lock()
            .unwrap()
            .conn
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }

    /// Stores a second link-owned 1:1 lane for `google` that is held by another device's writer.
    fn held_lane(fixture: &Fixture, google: &str) -> ConversationId {
        let held = ConversationId::new();
        let holder = crate::DeviceId::new();
        let writer = crate::DeviceId::new();
        fixture.execute(&format!("INSERT INTO rcs_lane_ownership(conversation_id,owner,ownership_generation,detector_floor,proof_time_ms,observed_detector_high_water) VALUES('{held}','link',1,0,0,0)"));
        fixture.execute(&format!("INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES('{held}','{google}','{holder}','live',1,'digest',1,'token',1,1)"));
        fixture.execute(&format!(
            "INSERT INTO metadata(k,v) VALUES('rcs_link_owner_google:{held}','{google}')"
        ));
        fixture.execute(&format!("INSERT INTO conversation_group_meta(conversation_id,name,name_logical_revision,name_writer_device_id,members_logical_revision,members_writer_device_id,member_revision,observed_at_ms,source,link_logical_revision,link_writer_device_id,link_state,link_create_state) VALUES('{held}',NULL,1,'{writer}',1,'{writer}',1,1,'event',1,'{writer}','live','none')"));
        held
    }

    #[test]
    fn newer_seen_capture_first_copy_never_contributes_a_permit_id() {
        let (fixture, first, conversation) = setup();
        assert!(fixture.client.mark_seen(first).unwrap());
        let captured = seed_message(
            &fixture,
            Transport::Mms,
            Direction::Incoming,
            "capture",
            conversation,
        );
        fixture.execute(&format!(
            "UPDATE messages SET sort_at_ms=500 WHERE id='{captured}'"
        ));
        {
            let store = fixture.client.lock().unwrap();
            store
                .conn
                .execute(
                    "INSERT INTO rcs_message_identities VALUES('capture-id','google-conversation',?,1,NULL)",
                    [conversation.to_string()],
                )
                .unwrap();
            for (source, id) in [
                (crate::rcs_mirror::MirrorSource::Capture, captured),
                (crate::rcs_mirror::MirrorSource::Link, MessageId::new()),
            ] {
                crate::rcs_mirror::record(
                    &store.conn,
                    crate::rcs_mirror::MirrorKey {
                        mirror_id: "capture-id",
                        conversation_id: conversation,
                        source,
                    },
                    id,
                )
                .unwrap();
            }
        }
        assert!(fixture.client.mark_seen(captured).unwrap());
        assert!(matches!(
            fixture.client.begin_rcs_read_attempt("google-conversation", crate::notifications::now_ms()).unwrap(),
            RcsReadAttemptDecision::Permit { accepted_latest_ids, .. } if accepted_latest_ids == vec!["google-message".to_owned()]
        ));
    }

    #[test]
    fn phone_rules_producer_read_is_a_rule_and_an_unknown_producer_is_a_user_read() {
        let (fixture, message, conversation) = setup();
        let rules_phone = crate::DeviceId::new();
        fixture.execute(&format!(
            "INSERT INTO phone_rules_capabilities(device_id,version,key_epoch,producer_sequence) VALUES('{rules_phone}',1,1,1)"
        ));
        let event = fixture.event(
            rules_phone,
            1,
            1,
            crate::PrivatePayload::ReadState {
                message_id: message,
            },
        );
        assert_eq!(fixture.apply(&event, 1).applied, 1);
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_effects"),
            0
        );

        let other = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "other",
            conversation,
        );
        seed_rcs_identity(&fixture, other, conversation, "other-google");
        let event = fixture.event(
            crate::DeviceId::new(),
            2,
            1,
            crate::PrivatePayload::ReadState { message_id: other },
        );
        assert_eq!(fixture.apply(&event, 2).applied, 1);
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_effects"),
            1
        );
    }

    #[test]
    fn same_chat_on_another_lane_with_the_same_generation_drops_effect_and_watermark() {
        let (fixture, first, conversation) = setup();
        assert!(fixture.client.mark_seen(first).unwrap());
        fixture.execute(&format!("INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,ownership_generation) VALUES('google-conversation','{conversation}',10,1,0,1)"));
        let moved = ConversationId::new();
        fixture.execute(&format!(
            "DELETE FROM rcs_group_mapping WHERE conversation_id='{conversation}'"
        ));
        fixture.execute(&format!(
            "DELETE FROM metadata WHERE k='rcs_link_owner_google:{conversation}'"
        ));
        fixture.execute(&format!("INSERT INTO rcs_lane_ownership(conversation_id,owner,ownership_generation,detector_floor,proof_time_ms,observed_detector_high_water) VALUES('{moved}','link',1,0,0,0)"));
        fixture.execute(&format!("INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES('{moved}','google-conversation','{}','live',1,'digest',1,'token',1,1)", fixture.device_id));
        fixture.execute(&format!(
            "INSERT INTO metadata(k,v) VALUES('rcs_link_owner_google:{moved}','google-conversation')"
        ));
        let now = crate::notifications::now_ms();
        assert!(
            fixture
                .client
                .pending_rcs_read_effects(now, 16)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Dropped
        );

        let second = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "second",
            moved,
        );
        seed_rcs_identity(&fixture, second, moved, "second-google");
        {
            let mut store = fixture.client.lock().unwrap();
            let (conn, ctx) = store.parts();
            mark_ingested(conn, &ctx, "google-conversation", second, Some(1)).unwrap();
        }
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{second}'"))
                .as_deref(),
            Some("0")
        );

        fixture.execute("UPDATE rcs_read_watermarks SET sweep_state=1");
        assert_eq!(
            fixture.client.apply_rcs_read_markers(&[]).unwrap().marked,
            0
        );
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_watermarks"),
            0
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{second}'"))
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn rearm_during_attempt_survives_a_marked_finish() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        let now = crate::notifications::now_ms();
        let RcsReadAttemptDecision::Permit {
            attempt_token: token,
            ..
        } = fixture
            .client
            .begin_rcs_read_attempt("google-conversation", now)
            .unwrap()
        else {
            panic!("permit")
        };
        {
            let store = fixture.client.lock().unwrap();
            enqueue_effect(&store.conn, message, now).unwrap();
        }
        fixture
            .client
            .finish_rcs_read_attempt("google-conversation", token, RcsReadOutcome::Marked)
            .unwrap();
        assert_eq!(
            scalar(
                &fixture.client,
                "SELECT COUNT(*) FROM rcs_read_effects WHERE in_flight_token IS NULL"
            ),
            1
        );
        assert!(matches!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Permit { .. }
        ));
    }

    #[test]
    fn unavailable_attempt_is_deferred_behind_the_other_pending_chat() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        let now = crate::notifications::now_ms();
        let other = ConversationId::new();
        fixture.execute(&format!("INSERT INTO rcs_lane_ownership(conversation_id,owner,ownership_generation,detector_floor,proof_time_ms,observed_detector_high_water) VALUES('{other}','link',1,0,0,0)"));
        fixture.execute(&format!("INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES('{other}','google-zz','{}','live',1,'digest',1,'token',1,1)", fixture.device_id));
        fixture.execute(&format!(
            "INSERT INTO metadata(k,v) VALUES('rcs_link_owner_google:{other}','google-zz')"
        ));
        let created = scalar(
            &fixture.client,
            "SELECT created_at_ms FROM rcs_read_effects WHERE google_conversation_id='google-conversation'",
        );
        fixture.execute(&format!("INSERT INTO rcs_read_effects(google_conversation_id,lane_conversation_id,created_at_ms,attempts,ownership_generation,read_sort_at_ms,read_local_order,rearm_seq) VALUES('google-zz','{other}',{created},0,1,1,1,1)"));
        let google_ids = |pending: Vec<RcsReadEffect>| {
            pending
                .into_iter()
                .map(|effect| effect.google_conversation_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            google_ids(fixture.client.pending_rcs_read_effects(now, 16).unwrap()),
            vec!["google-conversation".to_owned(), "google-zz".to_owned()]
        );
        let RcsReadAttemptDecision::Permit { attempt_token, .. } = fixture
            .client
            .begin_rcs_read_attempt("google-conversation", now)
            .unwrap()
        else {
            panic!("permit")
        };
        fixture
            .client
            .finish_rcs_read_attempt(
                "google-conversation",
                attempt_token,
                RcsReadOutcome::Unavailable,
            )
            .unwrap();
        assert_eq!(
            google_ids(fixture.client.pending_rcs_read_effects(now, 16).unwrap())[0],
            "google-zz"
        );
    }

    #[test]
    fn rule_cleared_older_message_still_permits_on_newest_user_read() {
        // The anchor is the user read of the newest incoming message, not the later rule mark.
        let (fixture, older, conversation) = setup();
        let newest = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "newest",
            conversation,
        );
        seed_rcs_identity(&fixture, newest, conversation, "newest-google");
        fixture.execute(&format!(
            "UPDATE messages SET sort_at_ms=500 WHERE id='{newest}'"
        ));
        assert!(fixture.client.mark_seen(newest).unwrap());
        let now = crate::notifications::now_ms();
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Wait
        );
        {
            let mut store = fixture.client.lock().unwrap();
            let (conn, ctx) = store.parts();
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            Client::mark_seen_in(&tx, &ctx, older, ReadOrigin::Rule).unwrap();
            tx.commit().unwrap();
        }
        assert!(matches!(
            fixture.client.begin_rcs_read_attempt("google-conversation", now).unwrap(),
            RcsReadAttemptDecision::Permit { accepted_latest_ids, .. } if accepted_latest_ids == vec!["newest-google".to_owned()]
        ));
    }
    #[test]
    fn legacy_unseen_effective_index_is_upgraded_on_reopen() {
        let (fixture, _, _) = setup();
        fixture.execute("DROP INDEX messages_rcs_read_unseen_effective");
        fixture.execute(
            "CREATE INDEX messages_rcs_read_unseen_effective ON messages(effective_conversation_id) WHERE seen=0",
        );
        let (_dir, reopened, _) = reopen_unlocked(fixture);
        let sql: String = reopened
            .lock()
            .unwrap()
            .conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='index' AND name='messages_rcs_read_unseen_effective'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(sql.contains("effective_conversation_id, id"), "{sql}");
        // Already-current index: ensure_indexes must not write anything.
        let store = reopened.lock().unwrap();
        store.conn.execute_batch("PRAGMA query_only = ON;").unwrap();
        ensure_indexes(&store.conn).unwrap();
        store
            .conn
            .execute_batch("PRAGMA query_only = OFF;")
            .unwrap();
    }

    const READ_ONLY_INDEXES: [&str; 4] = [
        "rcs_message_identities_google_conversation",
        "rcs_message_identities_membership",
        "messages_rcs_read_unseen_lane",
        "messages_rcs_read_unseen_effective",
    ];

    fn read_indexes_present(client: &Client) -> usize {
        let store = client.lock().unwrap();
        let mut statement = store
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type='index' AND name IN (?,?,?,?)")
            .unwrap();
        statement
            .query_map(rusqlite::params_from_iter(READ_ONLY_INDEXES), |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
            .count()
    }

    #[test]
    fn fresh_client_with_setting_off_creates_tables_but_not_the_read_only_indexes() {
        let fixture = Fixture::new();
        assert_eq!(
            fixture
                .query_text("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('rcs_read_effects','rcs_read_watermarks')")
                .as_deref(),
            Some("2")
        );
        assert_eq!(read_indexes_present(&fixture.client), 0);
    }

    #[test]
    fn enabling_the_setting_creates_the_read_only_indexes() {
        let fixture = Fixture::new();
        let mut settings = fixture.client.gateway_settings().unwrap();
        settings.phone_read_enabled = true;
        fixture.client.set_gateway_settings(settings).unwrap();
        assert_eq!(read_indexes_present(&fixture.client), 4);
    }

    #[test]
    fn reopen_with_the_setting_on_recreates_missing_read_only_indexes() {
        let (fixture, _, _) = setup();
        for index in READ_ONLY_INDEXES {
            fixture.execute(&format!("DROP INDEX {index}"));
        }
        let (_dir, reopened, _) = reopen_unlocked(fixture);
        assert_eq!(read_indexes_present(&reopened), 4);
    }

    #[test]
    fn unseen_queries_run_without_the_optional_read_only_indexes() {
        let fixture = Fixture::new();
        assert_eq!(read_indexes_present(&fixture.client), 0);
        let store = fixture.client.lock().unwrap();
        store
            .conn
            .query_row(UNSEEN_EFFECTIVE_SQL, ["conversation".to_owned()], |row| {
                row.get::<_, bool>(0)
            })
            .unwrap();
        let sql = pending_effects_sql();
        let mut statement = store.conn.prepare(&sql).unwrap();
        let integers = vec![rusqlite::types::Value::Integer(10); statement.parameter_count()];
        statement
            .query_map(rusqlite::params_from_iter(integers), |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
    }
    fn report(marked: u32, more: bool) -> RcsReadMarkerReport {
        RcsReadMarkerReport {
            marked,
            more,
            accepted: true,
        }
    }

    fn marker(google: &str, read_through_ms: i64) -> RcsReadMarker {
        RcsReadMarker {
            google_conversation_id: google.into(),
            read_through_ms,
        }
    }

    fn empty_call(client: &Client) -> RcsReadMarkerReport {
        client.apply_rcs_read_markers(&[]).unwrap()
    }

    fn watermark_column(client: &Client, google: &str, column: &str) -> i64 {
        scalar(
            client,
            &format!(
                "SELECT {column} FROM rcs_read_watermarks WHERE google_conversation_id='{google}'"
            ),
        )
    }

    fn state_count(client: &Client, state: i64) -> i64 {
        scalar(
            client,
            &format!("SELECT COUNT(*) FROM rcs_read_watermarks WHERE sweep_state={state}"),
        )
    }

    fn seen_count(client: &Client, conversation: ConversationId) -> i64 {
        scalar(
            client,
            &format!(
                "SELECT COUNT(*) FROM messages WHERE conversation_id='{conversation}' AND seen=1"
            ),
        )
    }

    fn checked_snapshot(client: &Client) -> Vec<(String, i64)> {
        let store = client.lock().unwrap();
        let mut statement = store
            .conn
            .prepare("SELECT google_conversation_id,checked_at_ms FROM rcs_read_watermarks WHERE sweep_state=2 ORDER BY google_conversation_id")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    /// A queued watermark with the default queue position (0).
    fn insert_watermark(
        fixture: &Fixture,
        google: &str,
        lane: &str,
        generation: i64,
        updated_at_ms: i64,
    ) {
        fixture.execute(&format!("INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,ownership_generation) VALUES('{google}','{lane}',10,{updated_at_ms},1,{generation})"));
    }

    fn insert_parked(fixture: &Fixture, google: &str, lane: &str, updated_at_ms: i64) {
        fixture.execute(&format!("INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,ownership_generation) VALUES('{google}','{lane}',10,{updated_at_ms},2,1)"));
    }

    fn insert_group_lane(fixture: &Fixture, google: &str, generation: i64) -> ConversationId {
        let conversation = ConversationId::new();
        fixture.execute(&format!("INSERT INTO rcs_lane_ownership(conversation_id,owner,ownership_generation,detector_floor,proof_time_ms,observed_detector_high_water) VALUES('{conversation}','link',{generation},0,0,0)"));
        fixture.execute(&format!("INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES('{conversation}','{google}','{}','live',1,'digest',1,'token',1,1)", fixture.device_id));
        fixture.execute(&format!(
            "INSERT INTO metadata(k,v) VALUES('rcs_link_owner_google:{conversation}','{google}')"
        ));
        conversation
    }

    fn one_to_one_lane(
        fixture: &Fixture,
        conversation: ConversationId,
        google: &str,
        generation: i64,
    ) {
        fixture.execute(&format!("INSERT INTO rcs_lane_ownership(conversation_id,owner,ownership_generation,detector_floor,proof_time_ms,observed_detector_high_water) VALUES('{conversation}','link',{generation},0,0,0)"));
        fixture.execute(&format!("INSERT INTO rcs_conversation_mappings(peppy_conversation_id,google_conversation_id,class,proof_version,proof_hash,mapping_revision,verified_at_ms,invalidated_at_ms,invalidation_code) VALUES('{conversation}','{google}','one_to_one',2,zeroblob(32),1,1,NULL,NULL)"));
        fixture.execute(&format!(
            "INSERT INTO metadata(k,v) VALUES('rcs_link_owner_google:{conversation}','{google}')"
        ));
        fixture.execute(&format!(
            "INSERT INTO metadata(k,v) VALUES('rcs_receive_guarded:{conversation}','1')"
        ));
    }

    /// Another device's writer holds the chat: the lane is active and the writer is not the holder.
    fn hold_elsewhere(fixture: &Fixture, conversation: ConversationId) {
        let writer = crate::DeviceId::new();
        fixture.execute(&format!("INSERT INTO conversation_group_meta(conversation_id,name,name_logical_revision,name_writer_device_id,members_logical_revision,members_writer_device_id,member_revision,observed_at_ms,source,link_logical_revision,link_writer_device_id,link_state,link_create_state) VALUES('{conversation}',NULL,1,'{writer}',1,'{writer}',1,1,'event',1,'{writer}','live','none')"));
    }

    fn release(fixture: &Fixture, conversation: ConversationId) {
        fixture.execute(&format!(
            "DELETE FROM conversation_group_meta WHERE conversation_id='{conversation}'"
        ));
    }

    /// Inserts `count` incoming RCS messages (sent at 1 ms, unseen) with their identities for one
    /// Google chat. `base` keeps the ids of separate calls apart.
    fn bulk_messages(
        fixture: &Fixture,
        conversation: ConversationId,
        google: &str,
        count: i64,
        base: i64,
    ) {
        let device = fixture.device_id;
        let store = fixture.client.lock().unwrap();
        store
            .conn
            .execute_batch(&format!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<{count})
                 INSERT INTO messages(id,conversation_id,effective_conversation_id,source_device_id,source_sequence,provider_message_id,payload,actual_sent_at_ms,sort_at_ms,seen)
                 SELECT printf('00000000-0000-4000-8000-%012d', i+{base}), '{conversation}', '{conversation}', '{device}', i+{base}, NULL,
                    json_object('direction','incoming','transport','rcs','imported',0), 1, 1, 0 FROM n;
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<{count})
                 INSERT INTO rcs_message_identities(google_message_id,google_conversation_id,conversation_id,ownership_generation,message_id)
                 SELECT printf('{google}-%d', i), '{google}', '{conversation}', 1, printf('00000000-0000-4000-8000-%012d', i+{base}) FROM n;"
            ))
            .unwrap();
    }

    #[test]
    fn unusable_watermarks_do_not_block_a_valid_sweep() {
        let (fixture, first, conversation) = setup();
        let now = crate::notifications::now_ms();
        for index in 0..50 {
            let google = format!("aa-{index:03}");
            insert_group_lane(&fixture, &google, 1);
            // Obsolete: the current lane for this chat has another conversation.
            insert_watermark(
                &fixture,
                &google,
                &ConversationId::new().to_string(),
                1,
                now,
            );
        }
        for index in 0..49 {
            // Blocked: no lane at all, so the row is parked after its one examination.
            insert_watermark(
                &fixture,
                &format!("ab-{index:03}"),
                &conversation.to_string(),
                1,
                now,
            );
        }
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("google-conversation", 10)])
                .unwrap(),
            report(1, false)
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{first}'"))
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            scalar(
                &fixture.client,
                "SELECT COUNT(*) FROM rcs_read_watermarks WHERE google_conversation_id LIKE 'aa-%'"
            ),
            0
        );
        assert_eq!(state_count(&fixture.client, SWEEP_PARKED), 49);
        assert_eq!(state_count(&fixture.client, SWEEP_QUEUED), 0);
    }

    #[test]
    fn held_elsewhere_queued_watermark_is_parked_and_keeps_more_false() {
        let (fixture, _, _) = setup();
        let held = held_lane(&fixture, "held-google");
        insert_watermark(
            &fixture,
            "held-google",
            &held.to_string(),
            1,
            crate::notifications::now_ms(),
        );
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(
            watermark_column(&fixture.client, "held-google", "sweep_state"),
            SWEEP_PARKED
        );
    }

    #[test]
    fn held_chat_resumes_at_the_same_watermark_when_authority_returns() {
        let (fixture, _, conversation) = setup();
        bulk_messages(
            &fixture,
            conversation,
            "google-conversation",
            150,
            1_000_000,
        );
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("google-conversation", 10)])
                .unwrap(),
            report(100, true)
        );
        hold_elsewhere(&fixture, conversation);
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(state_count(&fixture.client, SWEEP_PARKED), 1);
        release(&fixture, conversation);
        assert_eq!(empty_call(&fixture.client), report(51, false));
        assert_eq!(state_count(&fixture.client, SWEEP_QUEUED), 0);
        assert_eq!(state_count(&fixture.client, SWEEP_PARKED), 0);
        assert_eq!(
            watermark_column(&fixture.client, "google-conversation", "read_through_ms"),
            10
        );
    }

    #[test]
    fn invalidated_one_to_one_lane_resumes_the_sweep_when_reproved() {
        let (fixture, _, _) = setup();
        let conversation = ConversationId::new();
        one_to_one_lane(&fixture, conversation, "one-google", 1);
        bulk_messages(&fixture, conversation, "one-google", 101, 7_000_000);
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("one-google", 10)])
                .unwrap(),
            report(100, true)
        );
        fixture.execute(&format!("UPDATE rcs_conversation_mappings SET invalidated_at_ms=1 WHERE peppy_conversation_id='{conversation}'"));
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(state_count(&fixture.client, SWEEP_PARKED), 1);
        fixture.execute(&format!("UPDATE rcs_conversation_mappings SET invalidated_at_ms=NULL WHERE peppy_conversation_id='{conversation}'"));
        assert_eq!(empty_call(&fixture.client), report(1, false));
        assert_eq!(state_count(&fixture.client, SWEEP_QUEUED), 0);
        assert_eq!(state_count(&fixture.client, SWEEP_PARKED), 0);
    }

    #[test]
    fn one_to_one_lane_returning_with_another_conversation_deletes_the_watermark() {
        let (fixture, _, _) = setup();
        let first = ConversationId::new();
        one_to_one_lane(&fixture, first, "one-google", 1);
        insert_watermark(
            &fixture,
            "one-google",
            &first.to_string(),
            1,
            crate::notifications::now_ms(),
        );
        fixture.execute(&format!("UPDATE rcs_conversation_mappings SET invalidated_at_ms=1 WHERE peppy_conversation_id='{first}'"));
        one_to_one_lane(&fixture, ConversationId::new(), "one-google", 1);
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(
            scalar(
                &fixture.client,
                "SELECT COUNT(*) FROM rcs_read_watermarks WHERE google_conversation_id='one-google'"
            ),
            0
        );
    }

    #[test]
    fn group_lane_returning_with_another_generation_deletes_the_watermark() {
        let (fixture, _, _) = setup();
        let conversation = insert_group_lane(&fixture, "gen-google", 1);
        insert_watermark(
            &fixture,
            "gen-google",
            &conversation.to_string(),
            1,
            crate::notifications::now_ms(),
        );
        fixture.execute(&format!("UPDATE rcs_lane_ownership SET ownership_generation=2 WHERE conversation_id='{conversation}'"));
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(
            scalar(
                &fixture.client,
                "SELECT COUNT(*) FROM rcs_read_watermarks WHERE google_conversation_id='gen-google'"
            ),
            0
        );
    }

    #[test]
    fn blocked_watermark_older_than_the_ttl_is_deleted_and_a_recent_one_is_kept() {
        let (fixture, _, _) = setup();
        let now = crate::notifications::now_ms();
        insert_watermark(
            &fixture,
            "old-google",
            &ConversationId::new().to_string(),
            1,
            1,
        );
        insert_watermark(
            &fixture,
            "fresh-google",
            &ConversationId::new().to_string(),
            1,
            now,
        );
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(state_count(&fixture.client, SWEEP_PARKED), 2);
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(
            scalar(
                &fixture.client,
                "SELECT COUNT(*) FROM rcs_read_watermarks WHERE google_conversation_id='old-google'"
            ),
            0
        );
        assert_eq!(
            watermark_column(&fixture.client, "fresh-google", "sweep_state"),
            SWEEP_PARKED
        );
    }

    #[test]
    fn one_call_handles_one_hundred_queued_rows_and_the_next_call_the_rest() {
        let (fixture, _, _) = setup();
        let now = crate::notifications::now_ms();
        for index in 0..150 {
            let google = format!("b-{index:03}");
            let conversation = insert_group_lane(&fixture, &google, 1);
            // Valid with nothing to mark.
            insert_watermark(&fixture, &google, &conversation.to_string(), 1, now);
        }
        assert_eq!(empty_call(&fixture.client), report(0, true));
        assert_eq!(state_count(&fixture.client, SWEEP_CLEAN), 100);
        assert_eq!(state_count(&fixture.client, SWEEP_QUEUED), 50);
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(state_count(&fixture.client, SWEEP_CLEAN), 150);
        assert_eq!(state_count(&fixture.client, SWEEP_QUEUED), 0);
    }

    #[test]
    fn more_clears_when_the_blocked_rows_are_parked() {
        let (fixture, _, _) = setup();
        let now = crate::notifications::now_ms();
        for index in 0..101 {
            insert_watermark(
                &fixture,
                &format!("blocked-{index:03}"),
                &ConversationId::new().to_string(),
                1,
                now,
            );
        }
        assert_eq!(empty_call(&fixture.client), report(0, true));
        assert_eq!(state_count(&fixture.client, SWEEP_PARKED), 100);
        assert_eq!(state_count(&fixture.client, SWEEP_QUEUED), 1);
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(state_count(&fixture.client, SWEEP_PARKED), 101);
        let before = checked_snapshot(&fixture.client);
        assert_eq!(empty_call(&fixture.client), report(0, false));
        let after = checked_snapshot(&fixture.client);
        let touched = before
            .iter()
            .zip(&after)
            .filter(|(old, new)| old != new)
            .count();
        assert_eq!(touched, RCS_READ_SWEEP_PARKED_MAX);
    }

    #[test]
    fn parked_rows_are_rechecked_in_order_and_a_usable_one_is_promoted_and_swept() {
        let (fixture, _, _) = setup();
        let now = crate::notifications::now_ms();
        for index in 0..44 {
            insert_parked(
                &fixture,
                &format!("p-{index:03}"),
                &ConversationId::new().to_string(),
                now,
            );
        }
        let target = insert_group_lane(&fixture, "zz-target", 1);
        bulk_messages(&fixture, target, "zz-target", 1, 6_000_000);
        insert_parked(&fixture, "zz-target", &target.to_string(), now);
        // Calls 1 and 2 recheck the 40 rows with the oldest check; call 3 reaches the target.
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(empty_call(&fixture.client), report(1, false));
        assert_eq!(
            watermark_column(&fixture.client, "zz-target", "sweep_state"),
            SWEEP_CLEAN
        );
        assert_eq!(seen_count(&fixture.client, target), 1);
        assert_eq!(
            watermark_column(&fixture.client, "zz-target", "read_through_ms"),
            10
        );
    }

    #[test]
    fn budget_hit_row_keeps_its_queue_position_and_is_first_on_the_next_call() {
        let (fixture, _, conversation) = setup();
        bulk_messages(
            &fixture,
            conversation,
            "google-conversation",
            150,
            1_000_000,
        );
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("google-conversation", 10)])
                .unwrap(),
            report(100, true)
        );
        let first_seq = watermark_column(&fixture.client, "google-conversation", "queued_seq");
        let other = insert_group_lane(&fixture, "y-google", 1);
        bulk_messages(&fixture, other, "y-google", 60, 2_000_000);
        // The newly queued chat must not overtake the row that hit the budget.
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("y-google", 10)])
                .unwrap(),
            report(100, true)
        );
        assert_eq!(
            watermark_column(&fixture.client, "google-conversation", "sweep_state"),
            SWEEP_CLEAN
        );
        assert_eq!(
            watermark_column(&fixture.client, "google-conversation", "queued_seq"),
            first_seq
        );
        assert_eq!(seen_count(&fixture.client, other), 49);
        assert_eq!(
            watermark_column(&fixture.client, "y-google", "sweep_state"),
            SWEEP_QUEUED
        );
    }

    #[test]
    fn promoted_row_is_not_overtaken_by_rows_queued_after_its_promotion() {
        let (fixture, _, conversation) = setup();
        bulk_messages(
            &fixture,
            conversation,
            "google-conversation",
            350,
            3_000_000,
        );
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("google-conversation", 10)])
                .unwrap(),
            report(100, true)
        );
        hold_elsewhere(&fixture, conversation);
        assert_eq!(empty_call(&fixture.client), report(0, false));
        release(&fixture, conversation);
        // Promotion sweeps the first 100 of the remaining messages and leaves the row queued.
        assert_eq!(empty_call(&fixture.client), report(100, true));
        let other = insert_group_lane(&fixture, "q-google", 1);
        bulk_messages(&fixture, other, "q-google", 60, 4_000_000);
        // The promoted row still has the budget's worth of messages; the later row gets none.
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("q-google", 10)])
                .unwrap(),
            report(100, true)
        );
        assert_eq!(
            watermark_column(&fixture.client, "google-conversation", "sweep_state"),
            SWEEP_QUEUED
        );
        assert_eq!(seen_count(&fixture.client, other), 0);
    }

    #[test]
    fn rearmed_chat_cannot_starve_an_older_queued_row() {
        let (fixture, _, _) = setup();
        let older = insert_group_lane(&fixture, "o-google", 1);
        bulk_messages(&fixture, older, "o-google", 150, 9_000_000);
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("o-google", 10)])
                .unwrap(),
            report(100, true)
        );
        let rearmed = insert_group_lane(&fixture, "r-google", 1);
        // The re-armed chat is queued behind the older row, which finishes first.
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("r-google", 10)])
                .unwrap(),
            report(50, false)
        );
        assert_eq!(
            watermark_column(&fixture.client, "o-google", "sweep_state"),
            SWEEP_CLEAN
        );
        assert_eq!(seen_count(&fixture.client, rearmed), 0);
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("r-google", 11)])
                .unwrap(),
            report(0, false)
        );
        assert_eq!(
            watermark_column(&fixture.client, "r-google", "sweep_state"),
            SWEEP_CLEAN
        );
    }

    #[test]
    fn repeated_marker_changes_nothing_on_a_queued_or_parked_row() {
        let (fixture, _, _) = setup();
        let queued = insert_group_lane(&fixture, "rq-google", 1);
        bulk_messages(&fixture, queued, "rq-google", 250, 8_000_000);
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("rq-google", 10)])
                .unwrap(),
            report(100, true)
        );
        let (state, seq, checked) = (
            watermark_column(&fixture.client, "rq-google", "sweep_state"),
            watermark_column(&fixture.client, "rq-google", "queued_seq"),
            watermark_column(&fixture.client, "rq-google", "checked_at_ms"),
        );
        // The repeated value does not advance the row, and its budget-limited sweep leaves it queued.
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("rq-google", 10)])
                .unwrap(),
            report(100, true)
        );
        assert_eq!(
            watermark_column(&fixture.client, "rq-google", "sweep_state"),
            state
        );
        assert_eq!(
            watermark_column(&fixture.client, "rq-google", "queued_seq"),
            seq
        );
        assert_eq!(
            watermark_column(&fixture.client, "rq-google", "checked_at_ms"),
            checked
        );

        let held = held_lane(&fixture, "pk-google");
        insert_parked(
            &fixture,
            "pk-google",
            &held.to_string(),
            crate::notifications::now_ms(),
        );
        let parked_seq = watermark_column(&fixture.client, "pk-google", "queued_seq");
        // The repeated value keeps the row parked and does not change its position in the queue.
        // The same call sweeps the queued chat's last 50 messages; the recheck rotates
        // `checked_at_ms` on the parked row, so only that column may move.
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("pk-google", 10)])
                .unwrap(),
            report(50, false)
        );
        assert_eq!(
            watermark_column(&fixture.client, "pk-google", "sweep_state"),
            SWEEP_PARKED
        );
        assert_eq!(
            watermark_column(&fixture.client, "pk-google", "queued_seq"),
            parked_seq
        );
        assert_eq!(
            watermark_column(&fixture.client, "pk-google", "read_through_ms"),
            10
        );
    }

    #[test]
    fn sweep_path_has_no_count_statement() {
        let source = include_str!("rcs_read.rs");
        let production = &source[source.rfind("\nuse crate::{Client").unwrap()..];
        assert!(!production.contains("COUNT("));
    }
    fn unclaimed_count(client: &Client) -> i64 {
        scalar(
            client,
            "SELECT COUNT(*) FROM rcs_read_watermarks WHERE lane_conversation_id=''",
        )
    }

    fn trigger_count(client: &Client) -> i64 {
        scalar(
            client,
            "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name='rcs_read_retire_on_disable'",
        )
    }

    fn read_tables_empty(client: &Client) -> bool {
        scalar(client, "SELECT COUNT(*) FROM rcs_read_effects") == 0
            && scalar(client, "SELECT COUNT(*) FROM rcs_read_watermarks") == 0
    }

    #[test]
    fn unknown_outcome_removes_the_read_and_it_is_never_sent_again() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        let now = crate::notifications::now_ms();
        let RcsReadAttemptDecision::Permit { attempt_token, .. } = fixture
            .client
            .begin_rcs_read_attempt("google-conversation", now)
            .unwrap()
        else {
            panic!("permit")
        };
        fixture
            .client
            .finish_rcs_read_attempt(
                "google-conversation",
                attempt_token,
                RcsReadOutcome::OutcomeUnknown,
            )
            .unwrap();
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_effects"),
            0
        );
        assert!(
            fixture
                .client
                .pending_rcs_read_effects(now, 16)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Dropped
        );
    }

    #[test]
    fn unknown_outcome_after_a_rearm_keeps_the_read_for_a_new_permit() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        let now = crate::notifications::now_ms();
        let RcsReadAttemptDecision::Permit {
            attempt_token: token,
            ..
        } = fixture
            .client
            .begin_rcs_read_attempt("google-conversation", now)
            .unwrap()
        else {
            panic!("permit")
        };
        {
            let store = fixture.client.lock().unwrap();
            enqueue_effect(&store.conn, message, now).unwrap();
        }
        fixture
            .client
            .finish_rcs_read_attempt("google-conversation", token, RcsReadOutcome::OutcomeUnknown)
            .unwrap();
        assert_eq!(
            scalar(
                &fixture.client,
                "SELECT COUNT(*) FROM rcs_read_effects WHERE in_flight_token IS NULL"
            ),
            1
        );
        let RcsReadAttemptDecision::Permit {
            attempt_token: next,
            ..
        } = fixture
            .client
            .begin_rcs_read_attempt("google-conversation", now)
            .unwrap()
        else {
            panic!("permit after the re-arm")
        };
        assert_ne!(token, next);
    }

    #[test]
    fn later_read_after_an_unknown_outcome_queues_a_fresh_effect() {
        let (fixture, first, conversation) = setup();
        assert!(fixture.client.mark_seen(first).unwrap());
        let now = crate::notifications::now_ms();
        let RcsReadAttemptDecision::Permit { attempt_token, .. } = fixture
            .client
            .begin_rcs_read_attempt("google-conversation", now)
            .unwrap()
        else {
            panic!("permit")
        };
        fixture
            .client
            .finish_rcs_read_attempt(
                "google-conversation",
                attempt_token,
                RcsReadOutcome::OutcomeUnknown,
            )
            .unwrap();
        let newer = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "newer",
            conversation,
        );
        seed_rcs_identity(&fixture, newer, conversation, "newer-google");
        fixture.execute(&format!(
            "UPDATE messages SET sort_at_ms=500 WHERE id='{newer}'"
        ));
        assert!(fixture.client.mark_seen(newer).unwrap());
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_effects"),
            1
        );
        assert_eq!(
            fixture
                .client
                .pending_rcs_read_effects(now, 16)
                .unwrap()
                .into_iter()
                .map(|effect| effect.google_conversation_id)
                .collect::<Vec<_>>(),
            vec!["google-conversation".to_owned()]
        );
        assert!(matches!(
            fixture.client.begin_rcs_read_attempt("google-conversation", now).unwrap(),
            RcsReadAttemptDecision::Permit { accepted_latest_ids, .. } if accepted_latest_ids == vec!["newer-google".to_owned()]
        ));
    }

    #[test]
    fn interrupted_attempt_is_dropped_on_reopen() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        let now = crate::notifications::now_ms();
        assert!(matches!(
            fixture
                .client
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Permit { .. }
        ));
        let (_dir, reopened, _) = reopen_unlocked(fixture);
        assert_eq!(
            scalar(&reopened, "SELECT COUNT(*) FROM rcs_read_effects"),
            0
        );
        assert!(
            reopened
                .pending_rcs_read_effects(now, 16)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reopened
                .begin_rcs_read_attempt("google-conversation", now)
                .unwrap(),
            RcsReadAttemptDecision::Dropped
        );
    }

    #[test]
    fn old_reservation_token_cannot_settle_a_reservation_made_after_reopen() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        let now = crate::notifications::now_ms();
        let RcsReadAttemptDecision::Permit {
            attempt_token: old, ..
        } = fixture
            .client
            .begin_rcs_read_attempt("google-conversation", now)
            .unwrap()
        else {
            panic!("first permit")
        };
        {
            // Re-armed during the attempt, so the reopen keeps the read.
            let store = fixture.client.lock().unwrap();
            enqueue_effect(&store.conn, message, now).unwrap();
        }
        let (_dir, reopened, _) = reopen_unlocked(fixture);
        let RcsReadAttemptDecision::Permit {
            attempt_token: new, ..
        } = reopened
            .begin_rcs_read_attempt("google-conversation", now)
            .unwrap()
        else {
            panic!("permit after reopen")
        };
        assert_ne!(old, new);
        reopened
            .finish_rcs_read_attempt("google-conversation", old, RcsReadOutcome::Marked)
            .unwrap();
        assert_eq!(
            scalar(
                &reopened,
                &format!("SELECT COUNT(*) FROM rcs_read_effects WHERE in_flight_token={new}")
            ),
            1
        );
        reopened
            .finish_rcs_read_attempt("google-conversation", new, RcsReadOutcome::Marked)
            .unwrap();
        assert_eq!(
            scalar(&reopened, "SELECT COUNT(*) FROM rcs_read_effects"),
            0
        );
    }

    #[test]
    fn unowned_chat_marker_is_retained_and_adopted_when_the_chat_is_claimed() {
        let (fixture, first, conversation) = setup();
        // No usable lane: the marker is kept as an unclaimed row.
        hold_elsewhere(&fixture, conversation);
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("google-conversation", 10)])
                .unwrap(),
            report(0, false)
        );
        assert_eq!(unclaimed_count(&fixture.client), 1);
        release(&fixture, conversation);
        // The claimed lane is adopted and its earlier message is swept without another marker.
        assert_eq!(empty_call(&fixture.client), report(1, false));
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{first}'"))
                .as_deref(),
            Some("1")
        );
        assert_eq!(unclaimed_count(&fixture.client), 0);
        assert_eq!(
            fixture
                .query_text("SELECT lane_conversation_id FROM rcs_read_watermarks")
                .as_deref(),
            Some(conversation.to_string().as_str())
        );
        assert_eq!(state_count(&fixture.client, SWEEP_CLEAN), 1);
    }

    #[test]
    fn newer_marker_for_an_unclaimed_chat_advances_it_and_keeps_it_unclaimed() {
        let (fixture, _, conversation) = setup();
        hold_elsewhere(&fixture, conversation);
        fixture
            .client
            .apply_rcs_read_markers(&[marker("google-conversation", 10)])
            .unwrap();
        fixture
            .client
            .apply_rcs_read_markers(&[marker("google-conversation", 20)])
            .unwrap();
        assert_eq!(unclaimed_count(&fixture.client), 1);
        assert_eq!(
            watermark_column(&fixture.client, "google-conversation", "read_through_ms"),
            20
        );
        assert_eq!(state_count(&fixture.client, SWEEP_PARKED), 1);
    }

    #[test]
    fn marker_with_a_usable_lane_replaces_an_unclaimed_row_with_the_larger_read() {
        let (fixture, first, conversation) = setup();
        hold_elsewhere(&fixture, conversation);
        fixture
            .client
            .apply_rcs_read_markers(&[marker("google-conversation", 20)])
            .unwrap();
        release(&fixture, conversation);
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("google-conversation", 10)])
                .unwrap(),
            report(1, false)
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{first}'"))
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            watermark_column(&fixture.client, "google-conversation", "read_through_ms"),
            20
        );
        assert_eq!(unclaimed_count(&fixture.client), 0);
    }

    #[test]
    fn unclaimed_chats_are_bounded_and_the_oldest_is_evicted() {
        let (fixture, _, _) = setup();
        let markers: Vec<RcsReadMarker> = (0..257)
            .map(|index| marker(&format!("u-{index:03}"), 10))
            .collect();
        for chunk in markers.chunks(RCS_READ_MARKERS_MAX) {
            assert!(
                fixture
                    .client
                    .apply_rcs_read_markers(chunk)
                    .unwrap()
                    .accepted
            );
        }
        assert_eq!(
            unclaimed_count(&fixture.client),
            RCS_READ_UNCLAIMED_MAX as i64
        );
        assert_eq!(
            scalar(
                &fixture.client,
                "SELECT COUNT(*) FROM rcs_read_watermarks WHERE google_conversation_id='u-000'"
            ),
            0
        );
        assert_eq!(
            scalar(
                &fixture.client,
                "SELECT COUNT(*) FROM rcs_read_watermarks WHERE google_conversation_id='u-256'"
            ),
            1
        );
    }

    #[test]
    fn unclaimed_row_older_than_the_ttl_is_deleted_at_recheck() {
        let (fixture, _, _) = setup();
        fixture.execute("INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,queued_seq,checked_at_ms,ownership_generation,key_epoch) VALUES('old-unclaimed','',10,1,2,0,0,0,0)");
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(unclaimed_count(&fixture.client), 0);
    }

    #[test]
    fn unclaimed_row_never_makes_more_true_or_is_deleted_as_obsolete() {
        let (fixture, _, _) = setup();
        fixture.execute(&format!("INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,queued_seq,checked_at_ms,ownership_generation,key_epoch) VALUES('unowned','',10,{},2,0,0,0,0)", crate::notifications::now_ms()));
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(unclaimed_count(&fixture.client), 1);
    }

    #[test]
    fn marker_for_an_unowned_chat_is_kept_as_an_unclaimed_row_and_oversize_is_rejected() {
        let (fixture, _, _) = setup();
        let unknown = marker("unknown", 10);
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(std::slice::from_ref(&unknown))
                .unwrap(),
            report(0, false)
        );
        assert_eq!(unclaimed_count(&fixture.client), 1);
        assert!(matches!(
            fixture.client.apply_rcs_read_markers(&vec![unknown; 65]),
            Err(Error::InvalidRequest(_))
        ));
    }

    #[test]
    fn disabling_the_setting_from_an_older_build_retires_the_read_tables() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        insert_watermark(
            &fixture,
            "other-google",
            &ConversationId::new().to_string(),
            1,
            crate::notifications::now_ms(),
        );
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_effects"),
            1
        );
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_watermarks"),
            1
        );
        let mut settings = fixture.client.gateway_settings().unwrap();
        settings.phone_read_enabled = false;
        {
            // The literal statement an older build runs: no explicit retirement.
            let store = fixture.client.lock().unwrap();
            crate::gateway_settings::save(&store.conn, &settings).unwrap();
        }
        assert!(read_tables_empty(&fixture.client));
        settings.phone_read_enabled = true;
        fixture.client.set_gateway_settings(settings).unwrap();
        assert!(
            fixture
                .client
                .pending_rcs_read_effects(crate::notifications::now_ms(), 16)
                .unwrap()
                .is_empty()
        );
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert!(read_tables_empty(&fixture.client));
    }

    #[test]
    fn saving_with_the_toggle_on_keeps_the_read_tables() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        insert_watermark(
            &fixture,
            "other-google",
            &ConversationId::new().to_string(),
            1,
            crate::notifications::now_ms(),
        );
        let settings = fixture.client.gateway_settings().unwrap();
        fixture.client.set_gateway_settings(settings).unwrap();
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_effects"),
            1
        );
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_watermarks"),
            1
        );
    }

    #[test]
    fn read_retire_trigger_exists_after_open_and_reopen_and_creating_it_again_is_harmless() {
        let fixture = Fixture::new();
        assert_eq!(trigger_count(&fixture.client), 1);
        {
            let store = fixture.client.lock().unwrap();
            initialize(&store.conn).unwrap();
            initialize(&store.conn).unwrap();
        }
        assert_eq!(trigger_count(&fixture.client), 1);
        let (_dir, reopened, _) = reopen_unlocked(fixture);
        assert_eq!(trigger_count(&reopened), 1);
    }

    #[test]
    fn reopen_after_the_active_epoch_changes_empties_the_read_tables() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        insert_watermark(
            &fixture,
            "other-google",
            &ConversationId::new().to_string(),
            1,
            crate::notifications::now_ms(),
        );
        fixture.execute("INSERT INTO metadata(k,v) VALUES('active_epoch','2') ON CONFLICT(k) DO UPDATE SET v=excluded.v");
        let (_dir, reopened, _) = reopen_unlocked(fixture);
        assert!(read_tables_empty(&reopened));
    }

    #[test]
    fn reopen_with_a_restore_guard_empties_the_read_tables() {
        let (fixture, message, _) = setup();
        assert!(fixture.client.mark_seen(message).unwrap());
        insert_watermark(
            &fixture,
            "other-google",
            &ConversationId::new().to_string(),
            1,
            crate::notifications::now_ms(),
        );
        fixture.execute("INSERT INTO metadata(k,v) VALUES('restore_guard','1') ON CONFLICT(k) DO UPDATE SET v=excluded.v");
        let (_dir, reopened, _) = reopen_unlocked(fixture);
        assert!(read_tables_empty(&reopened));
    }
    /// Read state a relink must not inherit: an unclaimed row, a claimed watermark, and a queued
    /// effect for the first chat. Returns the second message, which is still unread.
    fn retain_read_state(
        fixture: &Fixture,
        first: MessageId,
        conversation: ConversationId,
    ) -> MessageId {
        let second = seed_message(
            fixture,
            Transport::Rcs,
            Direction::Incoming,
            "second",
            conversation,
        );
        seed_rcs_identity(fixture, second, conversation, "second-google");
        assert!(fixture.client.mark_seen(first).unwrap());
        let now = crate::notifications::now_ms();
        fixture.execute(&format!("INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,queued_seq,checked_at_ms,ownership_generation,key_epoch) VALUES('google-conversation','',10,{now},2,0,0,0,0)"));
        insert_watermark(
            fixture,
            "other-google",
            &ConversationId::new().to_string(),
            1,
            now,
        );
        second
    }

    #[test]
    fn marker_while_unusable_after_a_clean_sweep_sweeps_the_gap_on_return() {
        let (fixture, first, conversation) = setup();
        let between = seed_message(
            &fixture,
            Transport::Rcs,
            Direction::Incoming,
            "between",
            conversation,
        );
        seed_rcs_identity(&fixture, between, conversation, "between-google");
        fixture.execute(&format!(
            "UPDATE messages SET actual_sent_at_ms=10 WHERE id='{between}'"
        ));
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("google-conversation", 5)])
                .unwrap(),
            report(1, false)
        );
        assert_eq!(
            watermark_column(&fixture.client, "google-conversation", "sweep_state"),
            SWEEP_CLEAN
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{first}'"))
                .as_deref(),
            Some("1")
        );
        // The chat is unusable while the newer marker arrives; it must not leave the row clean.
        hold_elsewhere(&fixture, conversation);
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("google-conversation", 20)])
                .unwrap(),
            report(0, false)
        );
        assert_eq!(
            watermark_column(&fixture.client, "google-conversation", "sweep_state"),
            SWEEP_PARKED
        );
        release(&fixture, conversation);
        assert_eq!(empty_call(&fixture.client), report(1, false));
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{between}'"))
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            watermark_column(&fixture.client, "google-conversation", "read_through_ms"),
            20
        );
    }

    #[test]
    fn unclaimed_row_expired_before_its_chat_becomes_usable_is_deleted_and_marks_nothing() {
        let (fixture, first, _) = setup();
        fixture.execute("INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,queued_seq,checked_at_ms,ownership_generation,key_epoch) VALUES('google-conversation','',10,1,2,0,0,0,0)");
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_watermarks"),
            0
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{first}'"))
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn fresh_lower_marker_over_an_expired_higher_unclaimed_row_stores_only_the_fresh_value() {
        let (fixture, _, _) = setup();
        fixture.execute("INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,queued_seq,checked_at_ms,ownership_generation,key_epoch) VALUES('unclaimed-google','',50,1,2,0,0,0,0)");
        assert_eq!(
            fixture
                .client
                .apply_rcs_read_markers(&[marker("unclaimed-google", 10)])
                .unwrap(),
            report(0, false)
        );
        assert_eq!(
            watermark_column(&fixture.client, "unclaimed-google", "read_through_ms"),
            10
        );
        assert_eq!(unclaimed_count(&fixture.client), 1);
    }

    #[test]
    fn expired_parked_claimed_row_whose_chat_is_usable_again_is_deleted_not_swept() {
        let (fixture, first, conversation) = setup();
        insert_parked(
            &fixture,
            "google-conversation",
            &conversation.to_string(),
            1,
        );
        assert_eq!(empty_call(&fixture.client), report(0, false));
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_watermarks"),
            0
        );
        assert_eq!(
            fixture
                .query_text(&format!("SELECT seen FROM messages WHERE id='{first}'"))
                .as_deref(),
            Some("0")
        );
    }

    #[test]
    fn terminal_link_states_clear_retained_read_state_and_a_relink_cannot_adopt_it() {
        for state in [
            RcsCapabilityState::Unlinked,
            RcsCapabilityState::NeedsRelink,
            RcsCapabilityState::SignedOut,
        ] {
            let (fixture, first, conversation) = setup();
            let second = retain_read_state(&fixture, first, conversation);
            let now = crate::notifications::now_ms();
            fixture
                .client
                .record_rcs_link_lifecycle(state, false, false, false, now, now)
                .unwrap();
            assert!(read_tables_empty(&fixture.client), "{state:?}");
            fixture
                .client
                .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
                .unwrap();
            assert_eq!(empty_call(&fixture.client), report(0, false), "{state:?}");
            assert_eq!(
                fixture
                    .query_text(&format!("SELECT seen FROM messages WHERE id='{second}'"))
                    .as_deref(),
                Some("0"),
                "{state:?}"
            );
            assert!(
                fixture
                    .client
                    .pending_rcs_read_effects(now, 16)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                fixture
                    .client
                    .begin_rcs_read_attempt("google-conversation", now)
                    .unwrap(),
                RcsReadAttemptDecision::Dropped,
                "{state:?}"
            );
        }
    }

    #[test]
    fn non_terminal_link_state_change_keeps_retained_read_state() {
        let (fixture, first, conversation) = setup();
        retain_read_state(&fixture, first, conversation);
        let now = crate::notifications::now_ms();
        fixture
            .client
            .record_rcs_link_lifecycle(
                RcsCapabilityState::Unavailable,
                false,
                false,
                false,
                now,
                now,
            )
            .unwrap();
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_effects"),
            1
        );
        assert_eq!(
            scalar(&fixture.client, "SELECT COUNT(*) FROM rcs_read_watermarks"),
            2
        );
    }
}
use crate::{Client, ConversationId, DeviceId, Error, MessageId, phone_read, rcs_receive};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

const RCS_READ_EFFECT_TTL_MS: i64 = 86_400_000;
const RCS_READ_MAX_ATTEMPTS: i64 = 3;
const RCS_READ_PENDING_MAX: u32 = 16;
const RCS_READ_ACCEPTED_IDS_MAX: usize = 8;
const RCS_READ_ACCEPTED_ID_MAX_BYTES: usize = 256;
const RCS_READ_MARKERS_MAX: usize = 64;
const RCS_READ_MARK_BATCH_MAX: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsReadMarker {
    pub google_conversation_id: String,
    pub read_through_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsReadMarkerReport {
    pub marked: u32,
    pub more: bool,
    pub accepted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadOrigin {
    User,
    Rule,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RcsReadEffect {
    pub google_conversation_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RcsReadAttemptDecision {
    Permit {
        google_conversation_id: String,
        accepted_latest_ids: Vec<String>,
        attempt_token: i64,
    },
    Wait,
    Dropped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RcsReadOutcome {
    Marked,
    AlreadyRead,
    NotLatest,
    NotLatestFromMe,
    Rejected,
    Busy,
    Unavailable,
    OutcomeUnknown,
}

const NEWER_INCOMING_SEEN_SQL: &str =
    "SELECT EXISTS(SELECT 1 FROM rcs_message_identities i JOIN messages m ON m.id=i.message_id
    WHERE i.google_conversation_id=? AND i.ownership_generation=? AND i.conversation_id=?
      AND m.seen=1 AND json_extract(m.payload,'$.direction')='incoming'
      AND (m.sort_at_ms,m.local_order)>(?,?))";
const UNSEEN_EFFECTIVE_SQL: &str = "SELECT EXISTS(SELECT 1 FROM messages m WHERE m.effective_conversation_id=? AND m.seen=0 AND NOT EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id=m.id))";
const NEWEST_CHAT_MESSAGE_SQL: &str = "SELECT m.id FROM messages m WHERE m.conversation_id=?1
    AND (EXISTS(SELECT 1 FROM rcs_message_identities i
      WHERE i.message_id=m.id AND i.google_conversation_id=?2
        AND i.conversation_id=?1 AND i.ownership_generation=?3) OR EXISTS(
      SELECT 1 FROM commands c JOIN rcs_send_ledger l ON l.command_id=c.command_id
      WHERE c.message_id=m.id AND l.google_conversation_id=?2))
    AND NOT EXISTS(SELECT 1 FROM send_cancellations x WHERE x.message_id=m.id AND x.state='confirmed')
    AND NOT EXISTS(SELECT 1 FROM commands c JOIN send_status s ON s.command_id=c.command_id
      WHERE c.message_id=m.id AND s.state IN ('failed_before_submission','failed_confirmed'))
    ORDER BY m.sort_at_ms DESC,m.local_order DESC LIMIT 1";
const ACCEPTED_LATEST_IDS_SQL: &str = "SELECT i.google_message_id FROM rcs_message_identities i
    WHERE i.google_conversation_id=?1 AND i.message_id=?2
      AND i.conversation_id=?3 AND i.ownership_generation=?4
      AND NOT EXISTS(SELECT 1 FROM rcs_mirror_ids c
        WHERE c.mirror_id=i.google_message_id AND c.conversation_id=i.conversation_id AND c.conflicted=1)
    UNION
    SELECT i.mirror_id FROM rcs_mirror_ids i
    WHERE i.conversation_id=?3 AND i.source='link' AND i.message_id=?2
      AND EXISTS(SELECT 1 FROM rcs_message_identities identity
        WHERE identity.message_id=i.message_id AND identity.google_conversation_id=?1
          AND identity.conversation_id=?3 AND identity.ownership_generation=?4)
      AND NOT EXISTS(SELECT 1 FROM rcs_mirror_ids c
        WHERE c.mirror_id=i.mirror_id AND c.conversation_id=i.conversation_id AND c.conflicted=1)
    ORDER BY 1 LIMIT 64";
const INBOUND_SWEEP_SQL: &str = "SELECT m.id FROM messages m WHERE m.conversation_id=?1
    AND m.actual_sent_at_ms<=?2 AND m.seen=0
    AND json_extract(m.payload,'$.direction')='incoming' AND json_extract(m.payload,'$.transport')='rcs'
    AND EXISTS(SELECT 1 FROM rcs_message_identities i WHERE i.message_id=m.id
      AND i.google_conversation_id=?3 AND i.conversation_id=?1 AND i.ownership_generation=?4)
    ORDER BY m.local_order LIMIT ?5";
const MARK_INGESTED_COVERED_SQL: &str =
    "SELECT EXISTS(SELECT 1 FROM rcs_read_watermarks w JOIN messages m ON m.id=?1 AND m.seen=0
    WHERE w.google_conversation_id=?2 AND w.read_through_ms>=?3
      AND w.lane_conversation_id=?4 AND w.ownership_generation=?5
      AND EXISTS(SELECT 1 FROM rcs_message_identities i
        WHERE i.message_id=m.id AND i.google_conversation_id=w.google_conversation_id
          AND i.conversation_id=?4 AND i.ownership_generation=?5))";

fn pending_effects_sql() -> String {
    format!(
        "SELECT e.google_conversation_id FROM rcs_read_effects e
         WHERE e.in_flight_token IS NULL AND e.created_at_ms>? AND e.attempts<?
         AND EXISTS(SELECT 1 FROM ({0}) current_lane
           WHERE current_lane.google_conversation_id=e.google_conversation_id
             AND current_lane.conversation_id=e.lane_conversation_id
             AND current_lane.ownership_generation=e.ownership_generation)
         AND NOT EXISTS(SELECT 1 FROM rcs_message_identities i JOIN messages m ON m.id=i.message_id
           WHERE i.google_conversation_id=e.google_conversation_id
             AND i.conversation_id=e.lane_conversation_id
             AND i.ownership_generation=e.ownership_generation
             AND json_extract(m.payload,'$.direction')='incoming'
             AND (m.sort_at_ms,m.local_order)>(e.read_sort_at_ms,e.read_local_order))
         AND NOT EXISTS(
           SELECT 1 FROM ({0}) lane
           JOIN messages u ON u.effective_conversation_id=COALESCE(
             (SELECT target_id FROM conversation_merges WHERE source_id=lane.conversation_id),
             lane.conversation_id) AND u.seen=0
             AND NOT EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id=u.id)
           WHERE lane.google_conversation_id=e.google_conversation_id)
         ORDER BY e.deferred_at_ms,e.created_at_ms,e.google_conversation_id LIMIT ?",
        rcs_receive::LINK_OWNED_LANES
    )
}

/// Remote read state from a phone that can make non-user reads (a gateway, or a phone with rules)
/// is a rule. Anything else is a user read that may queue a phone-side effect.
pub(crate) fn remote_read_origin(
    conn: &Connection,
    producer: DeviceId,
) -> Result<ReadOrigin, Error> {
    let rules_phone: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM phone_rules_capabilities WHERE device_id=?)",
        [producer.to_string()],
        |row| row.get(0),
    )?;
    if rules_phone || rcs_receive::local_gateway(conn, producer)? {
        Ok(ReadOrigin::Rule)
    } else {
        Ok(ReadOrigin::User)
    }
}

/// The next value of the local counter that orders re-arms and attempt reservations.
fn next_token(conn: &Connection) -> Result<i64, Error> {
    let token = crate::get_meta(conn, "rcs_read_attempt_token")?
        .map(|value| value.parse::<i64>().map_err(|_| Error::Database))
        .transpose()?
        .unwrap_or(0)
        .checked_add(1)
        .ok_or(Error::Database)?;
    crate::set_meta(conn, "rcs_read_attempt_token", &token.to_string())?;
    Ok(token)
}

pub(crate) fn enqueue_effect(
    conn: &Connection,
    message_id: MessageId,
    now_ms: i64,
) -> Result<(), Error> {
    let sql = format!(
        "SELECT lane.conversation_id,lane.google_conversation_id,lane.ownership_generation,m.sort_at_ms,m.local_order FROM messages m
         JOIN rcs_message_identities i ON i.message_id=m.id
         JOIN ({}) lane ON lane.conversation_id=m.conversation_id
           AND lane.conversation_id=i.conversation_id
           AND lane.google_conversation_id=i.google_conversation_id
           AND lane.ownership_generation=i.ownership_generation
         WHERE m.id=?
         AND json_extract(m.payload,'$.direction')='incoming'
         AND json_extract(m.payload,'$.transport')='rcs'
         AND COALESCE(json_extract(m.payload,'$.imported'),0)=0",
        rcs_receive::LINK_OWNED_LANES
    );
    let mut statement = conn.prepare(&sql)?;
    let lanes = statement
        .query_map([message_id.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let epoch = active_epoch(conn)?;
    for (conversation, google, generation, sort_at_ms, local_order) in lanes {
        let token = next_token(conn)?;
        conn.execute(
            "INSERT INTO rcs_read_effects(google_conversation_id,lane_conversation_id,created_at_ms,attempts,ownership_generation,read_sort_at_ms,read_local_order,rearm_seq,key_epoch)
             VALUES(?,?,?,0,?,?,?,?,?) ON CONFLICT(google_conversation_id) DO UPDATE SET
             created_at_ms=MAX(excluded.created_at_ms,rcs_read_effects.created_at_ms+1),attempts=0,
             read_sort_at_ms=CASE WHEN excluded.ownership_generation!=rcs_read_effects.ownership_generation OR excluded.lane_conversation_id!=rcs_read_effects.lane_conversation_id OR (excluded.read_sort_at_ms,excluded.read_local_order)>(rcs_read_effects.read_sort_at_ms,rcs_read_effects.read_local_order) THEN excluded.read_sort_at_ms ELSE rcs_read_effects.read_sort_at_ms END,
             read_local_order=CASE WHEN excluded.ownership_generation!=rcs_read_effects.ownership_generation OR excluded.lane_conversation_id!=rcs_read_effects.lane_conversation_id OR (excluded.read_sort_at_ms,excluded.read_local_order)>(rcs_read_effects.read_sort_at_ms,rcs_read_effects.read_local_order) THEN excluded.read_local_order ELSE rcs_read_effects.read_local_order END,
             lane_conversation_id=excluded.lane_conversation_id,ownership_generation=excluded.ownership_generation,rearm_seq=excluded.rearm_seq,deferred_at_ms=0,key_epoch=excluded.key_epoch",
            params![google, conversation, now_ms, generation, sort_at_ms, local_order, token, epoch],
        )?;
    }
    Ok(())
}

fn gate(conn: &Connection, ctx: &crate::Ctx<'_>) -> Result<bool, Error> {
    phone_read::capture_read_ingest_eligible(conn, ctx, phone_read::PhoneReadTransport::Sms)
}

fn lane_held_elsewhere(conn: &Connection, conversation: ConversationId) -> Result<bool, Error> {
    let holder = crate::rcs_group::group_mapping(conn, conversation)?
        .map(|mapping| mapping.gateway_device_id);
    crate::group_metadata::link_held_elsewhere(conn, conversation, holder)
}

fn inbound_lane(conn: &Connection, google: &str) -> Result<Option<(String, String, i64)>, Error> {
    let Some(lane) = rcs_receive::read_lane_by_google(conn, google)? else {
        return Ok(None);
    };
    let conversation: ConversationId = crate::parse(&lane.0)?;
    if lane_held_elsewhere(conn, conversation)? {
        return Ok(None);
    }
    Ok(Some(lane))
}

pub(crate) fn mark_ingested(
    conn: &Connection,
    ctx: &crate::Ctx<'_>,
    google_conversation_id: &str,
    message_id: MessageId,
    sent_at_ms: Option<i64>,
) -> Result<(), Error> {
    let Some(sent_at_ms) = sent_at_ms.filter(|sent_at_ms| *sent_at_ms > 0) else {
        return Ok(());
    };
    if !gate(conn, ctx)? {
        return Ok(());
    }
    drop_expired_parked(conn, google_conversation_id, crate::notifications::now_ms())?;
    let Some((conversation, _, generation)) = inbound_lane(conn, google_conversation_id)? else {
        return Ok(());
    };
    adopt_unclaimed(conn, google_conversation_id, &conversation, generation)?;
    let covered: bool = conn.query_row(
        MARK_INGESTED_COVERED_SQL,
        params![
            message_id.to_string(),
            google_conversation_id,
            sent_at_ms,
            conversation,
            generation
        ],
        |row| row.get(0),
    )?;
    if covered {
        crate::record_seen(conn, message_id)?;
        crate::enqueue(
            conn,
            ctx,
            crate::EnvelopePurpose::Event,
            None,
            None,
            &crate::PrivatePayload::ReadState { message_id },
        )?;
    }
    Ok(())
}

fn unseen(conn: &Connection, conversation: ConversationId) -> Result<bool, Error> {
    let survivor = crate::conversation_merge::survivor(conn, conversation)?;
    Ok(
        conn.query_row(UNSEEN_EFFECTIVE_SQL, [survivor.to_string()], |row| {
            row.get(0)
        })?,
    )
}

fn defer_effect(conn: &mut Connection, google: &str, now_ms: i64) -> Result<(), Error> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE rcs_read_effects SET deferred_at_ms=MAX(deferred_at_ms+1,?) WHERE google_conversation_id=?",
        params![now_ms, google],
    )?;
    tx.commit()?;
    Ok(())
}

const RCS_READ_SWEEP_WATERMARKS_MAX: usize = 100;
const RCS_READ_SWEEP_PARKED_MAX: usize = 20;
const RCS_READ_UNCLAIMED_MAX: usize = 256;
/// Watermark sweep states: clean, queued for a sweep, or parked until its lane is usable again.
const SWEEP_CLEAN: i64 = 0;
const SWEEP_QUEUED: i64 = 1;
const SWEEP_PARKED: i64 = 2;
/// The lane and generation stored for a Google chat that has no usable lane yet. Such a row is
/// parked, never obsolete, and adopts the lane when one becomes usable.
const UNCLAIMED_LANE: &str = "";
const UNCLAIMED_GENERATION: i64 = 0;
const QUEUED_WATERMARKS_SQL: &str = "SELECT google_conversation_id,read_through_ms,lane_conversation_id,ownership_generation
    FROM rcs_read_watermarks WHERE sweep_state=?1 ORDER BY queued_seq,google_conversation_id LIMIT ?2";
const PARKED_WATERMARKS_SQL: &str = "SELECT google_conversation_id,read_through_ms,lane_conversation_id,ownership_generation
    FROM rcs_read_watermarks WHERE sweep_state=?1 ORDER BY checked_at_ms,google_conversation_id LIMIT ?2";
const PENDING_SWEEP_SQL: &str =
    "SELECT EXISTS(SELECT 1 FROM rcs_read_watermarks WHERE sweep_state IN (?1,?2))";
const STORE_MARKER_SQL: &str = "INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,queued_seq,ownership_generation,key_epoch)
    VALUES(?1,?2,?3,?4,?5,?6,?7,?10) ON CONFLICT(google_conversation_id) DO UPDATE SET
    sweep_state=CASE WHEN excluded.lane_conversation_id!=rcs_read_watermarks.lane_conversation_id
        OR excluded.ownership_generation!=rcs_read_watermarks.ownership_generation
        OR rcs_read_watermarks.sweep_state=?8 THEN excluded.sweep_state ELSE rcs_read_watermarks.sweep_state END,
    queued_seq=CASE WHEN excluded.lane_conversation_id!=rcs_read_watermarks.lane_conversation_id
        OR excluded.ownership_generation!=rcs_read_watermarks.ownership_generation
        OR rcs_read_watermarks.sweep_state=?8 THEN excluded.queued_seq ELSE rcs_read_watermarks.queued_seq END,
    read_through_ms=CASE WHEN rcs_read_watermarks.lane_conversation_id=?9
        THEN MAX(rcs_read_watermarks.read_through_ms,excluded.read_through_ms) ELSE excluded.read_through_ms END,
    lane_conversation_id=excluded.lane_conversation_id,
    updated_at_ms=excluded.updated_at_ms,ownership_generation=excluded.ownership_generation,key_epoch=excluded.key_epoch
    WHERE excluded.lane_conversation_id!=rcs_read_watermarks.lane_conversation_id
       OR excluded.ownership_generation!=rcs_read_watermarks.ownership_generation
       OR excluded.read_through_ms>rcs_read_watermarks.read_through_ms";
const UNCLAIMED_INSERT_SQL: &str = "INSERT INTO rcs_read_watermarks(google_conversation_id,lane_conversation_id,read_through_ms,updated_at_ms,sweep_state,queued_seq,checked_at_ms,ownership_generation,key_epoch)
    VALUES(?1,?2,?3,?4,?5,0,0,?6,?7)";
const UNCLAIMED_EXISTS_SQL: &str = "SELECT EXISTS(SELECT 1 FROM rcs_read_watermarks WHERE google_conversation_id=?1 AND lane_conversation_id=?2)";
const UNCLAIMED_READ_SQL: &str =
    "SELECT read_through_ms FROM rcs_read_watermarks WHERE google_conversation_id=?1";
const ADOPT_UNCLAIMED_SQL: &str = "UPDATE rcs_read_watermarks SET lane_conversation_id=?1,ownership_generation=?2,sweep_state=?3,queued_seq=?4
    WHERE google_conversation_id=?5 AND lane_conversation_id=?6";
/// Whether more unclaimed rows exist than `RCS_READ_UNCLAIMED_MAX`, without counting them.
const OVER_UNCLAIMED_SQL: &str =
    "SELECT EXISTS(SELECT 1 FROM rcs_read_watermarks WHERE lane_conversation_id=?1
    ORDER BY updated_at_ms,google_conversation_id LIMIT 1 OFFSET ?2)";
const EVICT_OLDEST_UNCLAIMED_SQL: &str =
    "DELETE FROM rcs_read_watermarks WHERE google_conversation_id=(
    SELECT google_conversation_id FROM rcs_read_watermarks WHERE lane_conversation_id=?1
    ORDER BY updated_at_ms,google_conversation_id LIMIT 1)";

struct WatermarkRow {
    google: String,
    through: i64,
    conversation: String,
    generation: i64,
}

#[derive(PartialEq, Eq)]
enum SweepLane {
    Obsolete,
    Usable,
    Blocked,
    /// An unclaimed row whose chat now has a usable lane.
    Adopt {
        conversation: String,
        generation: i64,
    },
}

fn is_unclaimed(lane_conversation_id: &str) -> bool {
    lane_conversation_id == UNCLAIMED_LANE
}

fn query_watermarks(
    conn: &Connection,
    sql: &str,
    state: i64,
    limit: usize,
) -> Result<Vec<WatermarkRow>, Error> {
    Ok(conn
        .prepare(sql)?
        .query_map(params![state, limit as i64], |row| {
            Ok(WatermarkRow {
                google: row.get(0)?,
                through: row.get(1)?,
                conversation: row.get(2)?,
                generation: row.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?)
}

/// Classifies a stored watermark against the current lane of its Google chat.
fn sweep_lane(conn: &Connection, row: &WatermarkRow) -> Result<SweepLane, Error> {
    if is_unclaimed(&row.conversation) {
        return Ok(match inbound_lane(conn, &row.google)? {
            Some((conversation, _, generation)) => SweepLane::Adopt {
                conversation,
                generation,
            },
            None => SweepLane::Blocked,
        });
    }
    let lane = rcs_receive::read_lane_by_google(conn, &row.google)?;
    if lane
        .as_ref()
        .is_some_and(|lane| lane.0 != row.conversation || lane.2 != row.generation)
    {
        return Ok(SweepLane::Obsolete);
    }
    match lane {
        Some((conversation, _, _)) if !lane_held_elsewhere(conn, crate::parse(&conversation)?)? => {
            Ok(SweepLane::Usable)
        }
        _ => Ok(SweepLane::Blocked),
    }
}

fn delete_watermark(conn: &Connection, google: &str) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM rcs_read_watermarks WHERE google_conversation_id=?",
        [google],
    )?;
    Ok(())
}

/// Parks a watermark (or rotates a parked one) so that other rows are rechecked first.
fn park_watermark(conn: &Connection, google: &str, now: i64) -> Result<(), Error> {
    conn.execute(
        "UPDATE rcs_read_watermarks SET sweep_state=?1,checked_at_ms=MAX(checked_at_ms+1,?2) WHERE google_conversation_id=?3",
        params![SWEEP_PARKED, now, google],
    )?;
    Ok(())
}

/// Gives an unclaimed row its lane and queues it, so that the messages it covers are swept.
fn adopt_unclaimed(
    conn: &Connection,
    google: &str,
    conversation: &str,
    generation: i64,
) -> Result<(), Error> {
    if !conn.query_row(
        UNCLAIMED_EXISTS_SQL,
        params![google, UNCLAIMED_LANE],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    conn.execute(
        ADOPT_UNCLAIMED_SQL,
        params![
            conversation,
            generation,
            SWEEP_QUEUED,
            next_token(conn)?,
            google,
            UNCLAIMED_LANE
        ],
    )?;
    Ok(())
}

const LIVE_WATERMARK_SQL: &str =
    "SELECT read_through_ms,lane_conversation_id,ownership_generation FROM rcs_read_watermarks
    WHERE google_conversation_id=?1 AND NOT (sweep_state=?2 AND updated_at_ms<=?3)";
const DROP_EXPIRED_PARKED_SQL: &str = "DELETE FROM rcs_read_watermarks
    WHERE google_conversation_id=?1 AND sweep_state=?2 AND updated_at_ms<=?3";
const RETAIN_ADVANCE_SQL: &str =
    "UPDATE rcs_read_watermarks SET read_through_ms=?1,updated_at_ms=?2,
    sweep_state=CASE WHEN sweep_state=?4 THEN ?3 ELSE sweep_state END
    WHERE google_conversation_id=?5";

/// The stored watermark a decision may use: none, or an expired parked row, is absent.
fn live_watermark(
    conn: &Connection,
    google: &str,
    now: i64,
) -> Result<Option<(i64, String, i64)>, Error> {
    Ok(conn
        .query_row(
            LIVE_WATERMARK_SQL,
            params![
                google,
                SWEEP_PARKED,
                now.saturating_sub(RCS_READ_EFFECT_TTL_MS)
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?)
}

/// Deletes a parked row, claimed or unclaimed, that is older than the TTL. Such a row never serves
/// a decision again. Returns whether a row was deleted.
fn drop_expired_parked(conn: &Connection, google: &str, now: i64) -> Result<bool, Error> {
    Ok(conn.execute(
        DROP_EXPIRED_PARKED_SQL,
        params![
            google,
            SWEEP_PARKED,
            now.saturating_sub(RCS_READ_EFFECT_TTL_MS)
        ],
    )? > 0)
}

/// Drops all retained read state. Run when the link ends, so nothing retained can be adopted by a
/// later link.
pub(crate) fn clear_read_state(conn: &Connection) -> Result<(), Error> {
    conn.execute("DELETE FROM rcs_read_effects", [])?;
    conn.execute("DELETE FROM rcs_read_watermarks", [])?;
    Ok(())
}

/// Stores a marker for a chat with no usable lane. An expired parked row is dropped first. A stored
/// row advances; a clean row also becomes parked, so the messages it now covers are swept once the
/// chat is usable again. A new row is unclaimed, and the oldest unclaimed row is evicted beyond
/// `RCS_READ_UNCLAIMED_MAX`.
fn retain_unclaimed_marker(
    conn: &Connection,
    marker: &RcsReadMarker,
    now: i64,
    epoch: i64,
) -> Result<(), Error> {
    drop_expired_parked(conn, &marker.google_conversation_id, now)?;
    let stored: Option<i64> = conn
        .query_row(
            UNCLAIMED_READ_SQL,
            [&marker.google_conversation_id],
            |row| row.get(0),
        )
        .optional()?;
    match stored {
        Some(stored) => {
            if marker.read_through_ms > stored {
                conn.execute(
                    RETAIN_ADVANCE_SQL,
                    params![
                        marker.read_through_ms,
                        now,
                        SWEEP_PARKED,
                        SWEEP_CLEAN,
                        marker.google_conversation_id
                    ],
                )?;
            }
        }
        None => {
            conn.execute(
                UNCLAIMED_INSERT_SQL,
                params![
                    marker.google_conversation_id,
                    UNCLAIMED_LANE,
                    marker.read_through_ms,
                    now,
                    SWEEP_PARKED,
                    UNCLAIMED_GENERATION,
                    epoch
                ],
            )?;
            if conn.query_row(
                OVER_UNCLAIMED_SQL,
                params![UNCLAIMED_LANE, RCS_READ_UNCLAIMED_MAX as i64],
                |row| row.get::<_, bool>(0),
            )? {
                conn.execute(EVICT_OLDEST_UNCLAIMED_SQL, [UNCLAIMED_LANE])?;
            }
        }
    }
    Ok(())
}

/// Phase A: rechecks at most `RCS_READ_SWEEP_PARKED_MAX` parked rows. An expired row is deleted
/// before anything else, even when its chat is usable now. A usable row is queued behind the rows
/// queued before this call, and is swept by this call's queued phase.
fn recheck_parked(conn: &Connection, now: i64) -> Result<(), Error> {
    for row in query_watermarks(
        conn,
        PARKED_WATERMARKS_SQL,
        SWEEP_PARKED,
        RCS_READ_SWEEP_PARKED_MAX,
    )? {
        if drop_expired_parked(conn, &row.google, now)? {
            continue;
        }
        match sweep_lane(conn, &row)? {
            SweepLane::Obsolete => delete_watermark(conn, &row.google)?,
            SweepLane::Usable => {
                conn.execute(
                    "UPDATE rcs_read_watermarks SET sweep_state=?1,queued_seq=? WHERE google_conversation_id=?",
                    params![SWEEP_QUEUED, next_token(conn)?, row.google],
                )?;
            }
            SweepLane::Adopt {
                conversation,
                generation,
            } => adopt_unclaimed(conn, &row.google, &conversation, generation)?,
            SweepLane::Blocked => park_watermark(conn, &row.google, now)?,
        }
    }
    Ok(())
}

/// Sweeps one valid queued row within the message budget. Returns `false` when the budget ran out
/// first; the row then stays queued with its position.
fn sweep_row(
    conn: &Connection,
    ctx: &crate::Ctx<'_>,
    row: &WatermarkRow,
    marked: &mut usize,
) -> Result<bool, Error> {
    let remaining = RCS_READ_MARK_BATCH_MAX - *marked;
    let messages = conn
        .prepare(INBOUND_SWEEP_SQL)?
        .query_map(
            params![
                row.conversation,
                row.through,
                row.google,
                row.generation,
                (remaining + 1) as i64
            ],
            |result| result.get::<_, String>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    for id in messages.iter().take(remaining) {
        let message_id: MessageId = crate::parse(id)?;
        crate::record_seen(conn, message_id)?;
        crate::enqueue_without_sealing(
            conn,
            ctx,
            crate::EnvelopePurpose::Event,
            None,
            None,
            &crate::PrivatePayload::ReadState { message_id },
        )?;
        *marked += 1;
    }
    if messages.len() > remaining {
        return Ok(false);
    }
    conn.execute(
        "UPDATE rcs_read_watermarks SET sweep_state=?1 WHERE google_conversation_id=?2",
        params![SWEEP_CLEAN, row.google],
    )?;
    Ok(true)
}

/// Phase B: examines at most `RCS_READ_SWEEP_WATERMARKS_MAX` queued rows in queue order. Returns
/// whether work remains that this call did not get to: the message budget ran out, or a queued row
/// beyond the examined rows exists. Parked rows never count.
fn sweep_queued(
    conn: &Connection,
    ctx: &crate::Ctx<'_>,
    now: i64,
    marked: &mut usize,
) -> Result<bool, Error> {
    let rows = query_watermarks(
        conn,
        QUEUED_WATERMARKS_SQL,
        SWEEP_QUEUED,
        RCS_READ_SWEEP_WATERMARKS_MAX + 1,
    )?;
    let more_after = rows.len() > RCS_READ_SWEEP_WATERMARKS_MAX;
    for row in rows.iter().take(RCS_READ_SWEEP_WATERMARKS_MAX) {
        if *marked == RCS_READ_MARK_BATCH_MAX {
            return Ok(true);
        }
        match sweep_lane(conn, row)? {
            SweepLane::Obsolete => delete_watermark(conn, &row.google)?,
            // Queued rows always carry a lane, so an unclaimed row never reaches this phase.
            SweepLane::Blocked | SweepLane::Adopt { .. } => park_watermark(conn, &row.google, now)?,
            SweepLane::Usable => {
                if !sweep_row(conn, ctx, row, marked)? {
                    return Ok(true);
                }
            }
        }
    }
    Ok(more_after)
}

fn meta_value(conn: &Connection, key: &str) -> Result<Option<String>, Error> {
    if !table_exists(conn, "metadata")? {
        return Ok(None);
    }
    crate::get_meta(conn, key)
}

/// The epoch stored rows belong to; 0 until one is active.
fn active_epoch(conn: &Connection) -> Result<i64, Error> {
    match meta_value(conn, "active_epoch")? {
        Some(value) => value.parse::<i64>().map_err(|_| Error::Database),
        None => Ok(0),
    }
}

impl Client {
    pub fn apply_rcs_read_markers(
        &self,
        markers: &[RcsReadMarker],
    ) -> Result<RcsReadMarkerReport, Error> {
        if markers.len() > RCS_READ_MARKERS_MAX {
            return Err(Error::InvalidRequest("too many RCS read markers"));
        }
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        if !gate(conn, &ctx)? || crate::rcs_mapping::current_link_state(conn)? != Some(true) {
            return Ok(RcsReadMarkerReport {
                marked: 0,
                more: false,
                accepted: false,
            });
        }
        let now = crate::notifications::now_ms();
        let mut advancing = Vec::new();
        let mut unclaimed = Vec::new();
        for marker in markers {
            if marker.read_through_ms <= 0 {
                continue;
            }
            let Some((conversation, _, generation)) =
                inbound_lane(conn, &marker.google_conversation_id)?
            else {
                unclaimed.push(marker);
                continue;
            };
            let old = live_watermark(conn, &marker.google_conversation_id, now)?;
            if old.is_none_or(|(old, old_conversation, old_generation)| {
                old_conversation != conversation
                    || old_generation != generation
                    || marker.read_through_ms > old
            }) {
                advancing.push((marker, conversation, generation));
            }
        }
        let pending: bool = conn.query_row(
            PENDING_SWEEP_SQL,
            params![SWEEP_QUEUED, SWEEP_PARKED],
            |row| row.get(0),
        )?;
        if advancing.is_empty() && unclaimed.is_empty() && !pending {
            return Ok(RcsReadMarkerReport {
                marked: 0,
                more: false,
                accepted: true,
            });
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let epoch = active_epoch(&tx)?;
        for marker in unclaimed {
            retain_unclaimed_marker(&tx, marker, now, epoch)?;
        }
        for (marker, conversation, generation) in advancing {
            drop_expired_parked(&tx, &marker.google_conversation_id, now)?;
            let seq = next_token(&tx)?;
            tx.execute(
                STORE_MARKER_SQL,
                params![
                    marker.google_conversation_id,
                    conversation,
                    marker.read_through_ms,
                    now,
                    SWEEP_QUEUED,
                    seq,
                    generation,
                    SWEEP_CLEAN,
                    UNCLAIMED_LANE,
                    epoch
                ],
            )?;
        }
        recheck_parked(&tx, now)?;
        let mut marked = 0usize;
        let more = sweep_queued(&tx, &ctx, now, &mut marked)?;
        if marked > 0 {
            crate::seal_pending(&tx, &ctx, crate::MAX_SEAL_BATCH)?;
        }
        tx.commit()?;
        Ok(RcsReadMarkerReport {
            marked: marked as u32,
            more,
            accepted: true,
        })
    }

    pub fn pending_rcs_read_effects(
        &self,
        now_ms: i64,
        limit: u32,
    ) -> Result<Vec<RcsReadEffect>, Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        if !gate(conn, &ctx)? {
            return Ok(Vec::new());
        }
        let cutoff = now_ms.saturating_sub(RCS_READ_EFFECT_TTL_MS);
        let expired: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM rcs_read_effects WHERE created_at_ms<=? OR (attempts>=? AND in_flight_token IS NULL))",
            params![cutoff, RCS_READ_MAX_ATTEMPTS],
            |row| row.get(0),
        )?;
        if expired {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "DELETE FROM rcs_read_effects WHERE rowid IN (SELECT rowid FROM rcs_read_effects WHERE created_at_ms<=? ORDER BY created_at_ms LIMIT 100)",
                [cutoff],
            )?;
            tx.execute(
                "DELETE FROM rcs_read_effects WHERE rowid IN (SELECT rowid FROM rcs_read_effects WHERE attempts>=? AND in_flight_token IS NULL LIMIT 100)",
                [RCS_READ_MAX_ATTEMPTS],
            )?;
            tx.commit()?;
        }
        let sql = pending_effects_sql();
        let mut statement = conn.prepare(&sql)?;
        let rows = statement
            .query_map(
                params![
                    cutoff,
                    RCS_READ_MAX_ATTEMPTS,
                    limit.min(RCS_READ_PENDING_MAX)
                ],
                |row| {
                    Ok(RcsReadEffect {
                        google_conversation_id: row.get(0)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn begin_rcs_read_attempt(
        &self,
        google_conversation_id: &str,
        now_ms: i64,
    ) -> Result<RcsReadAttemptDecision, Error> {
        let mut store = self.lock()?;
        let (conn, ctx) = store.parts();
        if !gate(conn, &ctx)? {
            return Ok(RcsReadAttemptDecision::Wait);
        }
        let Some(effect) = effect_row(conn, google_conversation_id)? else {
            return Ok(RcsReadAttemptDecision::Dropped);
        };
        if effect.in_flight && effect.created_at_ms > now_ms.saturating_sub(RCS_READ_EFFECT_TTL_MS)
        {
            return Ok(RcsReadAttemptDecision::Wait);
        }
        let newer = newer_incoming_seen_exists(conn, google_conversation_id, &effect)?;
        let lane = rcs_receive::read_lane_by_google(conn, google_conversation_id)?.filter(|lane| {
            effect.is_usable(now_ms)
                && lane.0 == effect.lane_conversation_id
                && lane.2 == effect.generation
                && !newer
        });
        let Some((conversation, _, generation)) = lane else {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "DELETE FROM rcs_read_effects WHERE google_conversation_id=?",
                [google_conversation_id],
            )?;
            tx.commit()?;
            return Ok(RcsReadAttemptDecision::Dropped);
        };
        let conversation: ConversationId = crate::parse(&conversation)?;
        if !link_ready(conn, conversation)? {
            defer_effect(conn, google_conversation_id, now_ms)?;
            return Ok(RcsReadAttemptDecision::Wait);
        }
        if unseen(conn, conversation)? {
            return Ok(RcsReadAttemptDecision::Wait);
        }
        let Some(newest) =
            newest_chat_message(conn, conversation, google_conversation_id, generation)?
        else {
            defer_effect(conn, google_conversation_id, now_ms)?;
            return Ok(RcsReadAttemptDecision::Wait);
        };
        let ids = accepted_latest_ids(
            conn,
            conversation,
            google_conversation_id,
            generation,
            &newest,
        )?;
        if ids.is_empty() {
            defer_effect(conn, google_conversation_id, now_ms)?;
            return Ok(RcsReadAttemptDecision::Wait);
        }
        let attempt_token = reserve_attempt(conn, google_conversation_id)?;
        Ok(RcsReadAttemptDecision::Permit {
            google_conversation_id: google_conversation_id.to_owned(),
            accepted_latest_ids: ids,
            attempt_token,
        })
    }

    pub fn finish_rcs_read_attempt(
        &self,
        google_conversation_id: &str,
        attempt_token: i64,
        outcome: RcsReadOutcome,
    ) -> Result<(), Error> {
        let mut store = self.lock()?;
        let conn = &mut store.conn;
        let row: Option<(i64, i64)> = conn
            .query_row(
                ATTEMPT_RESERVATION_SQL,
                params![google_conversation_id, attempt_token],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((rearm_seq, reserved_rearm_seq)) = row else {
            return Ok(());
        };
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if rearm_seq != reserved_rearm_seq {
            // Re-armed during the attempt: the newer read is a new authorization, so this one only
            // gives its reservation back.
            tx.execute(
                "UPDATE rcs_read_effects SET in_flight_token=NULL,reserved_rearm_seq=NULL WHERE google_conversation_id=? AND in_flight_token=?",
                params![google_conversation_id, attempt_token],
            )?;
        } else {
            match outcome {
                RcsReadOutcome::Busy | RcsReadOutcome::Unavailable => {
                    tx.execute(
                        "UPDATE rcs_read_effects SET attempts=MAX(attempts-1,0),deferred_at_ms=MAX(deferred_at_ms+1,?),in_flight_token=NULL,reserved_rearm_seq=NULL
                         WHERE google_conversation_id=? AND in_flight_token=?",
                        params![crate::notifications::now_ms(), google_conversation_id, attempt_token],
                    )?;
                }
                RcsReadOutcome::NotLatestFromMe => {
                    tx.execute(
                        "UPDATE rcs_read_effects SET in_flight_token=NULL,reserved_rearm_seq=NULL WHERE google_conversation_id=? AND in_flight_token=?",
                        params![google_conversation_id, attempt_token],
                    )?;
                }
                // Every other outcome ends the read. An unknown outcome may already have reached
                // Google, so the same read is never sent again.
                _ => {
                    tx.execute(
                        "DELETE FROM rcs_read_effects WHERE google_conversation_id=? AND in_flight_token=?",
                        params![google_conversation_id, attempt_token],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}

/// The local read position of one effect and whether a reservation is held.
struct EffectRow {
    created_at_ms: i64,
    attempts: i64,
    generation: i64,
    read_sort_at_ms: i64,
    read_local_order: i64,
    lane_conversation_id: String,
    in_flight: bool,
}

impl EffectRow {
    fn is_usable(&self, now_ms: i64) -> bool {
        self.created_at_ms > now_ms.saturating_sub(RCS_READ_EFFECT_TTL_MS)
            && self.attempts < RCS_READ_MAX_ATTEMPTS
    }
}

fn effect_row(conn: &Connection, google: &str) -> Result<Option<EffectRow>, Error> {
    Ok(conn
        .query_row(
            "SELECT created_at_ms,attempts,ownership_generation,read_sort_at_ms,read_local_order,lane_conversation_id,in_flight_token
             FROM rcs_read_effects WHERE google_conversation_id=?",
            [google],
            |row| {
                let reserved: Option<i64> = row.get(6)?;
                Ok(EffectRow {
                    created_at_ms: row.get(0)?,
                    attempts: row.get(1)?,
                    generation: row.get(2)?,
                    read_sort_at_ms: row.get(3)?,
                    read_local_order: row.get(4)?,
                    lane_conversation_id: row.get(5)?,
                    in_flight: reserved.is_some(),
                })
            },
        )
        .optional()?)
}

fn newer_incoming_seen_exists(
    conn: &Connection,
    google: &str,
    effect: &EffectRow,
) -> Result<bool, Error> {
    Ok(conn.query_row(
        NEWER_INCOMING_SEEN_SQL,
        params![
            google,
            effect.generation,
            effect.lane_conversation_id,
            effect.read_sort_at_ms,
            effect.read_local_order
        ],
        |row| row.get(0),
    )?)
}

fn link_ready(conn: &Connection, conversation: ConversationId) -> Result<bool, Error> {
    if crate::rcs_mapping::current_link_state(conn)? != Some(true) {
        return Ok(false);
    }
    Ok(!lane_held_elsewhere(conn, conversation)?)
}

/// The newest chat message that has a current identity or a send-ledger entry in the chat.
fn newest_chat_message(
    conn: &Connection,
    conversation: ConversationId,
    google: &str,
    generation: i64,
) -> Result<Option<String>, Error> {
    Ok(conn
        .query_row(
            NEWEST_CHAT_MESSAGE_SQL,
            params![conversation.to_string(), google, generation],
            |row| row.get(0),
        )
        .optional()?)
}

fn accepted_latest_ids(
    conn: &Connection,
    conversation: ConversationId,
    google: &str,
    generation: i64,
    newest: &str,
) -> Result<Vec<String>, Error> {
    let mut statement = conn.prepare(ACCEPTED_LATEST_IDS_SQL)?;
    let mut ids = statement
        .query_map(
            params![google, newest, conversation.to_string(), generation],
            |row| row.get::<_, String>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    drop(statement);
    ids.retain(|id| {
        id.len() <= RCS_READ_ACCEPTED_ID_MAX_BYTES && rcs_receive::valid_google_message_id(id)
    });
    ids.dedup();
    ids.truncate(RCS_READ_ACCEPTED_IDS_MAX);
    Ok(ids)
}

/// Reserves the effect for one attempt and returns the reservation token, which is new for every
/// reservation so that an old finish cannot settle a later one.
fn reserve_attempt(conn: &mut Connection, google: &str) -> Result<i64, Error> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let token = next_token(&tx)?;
    tx.execute(
        "UPDATE rcs_read_effects SET attempts=attempts+1,in_flight_token=?,reserved_rearm_seq=rearm_seq WHERE google_conversation_id=?",
        params![token, google],
    )?;
    tx.commit()?;
    Ok(token)
}

const ATTEMPT_RESERVATION_SQL: &str = "SELECT rearm_seq,reserved_rearm_seq FROM rcs_read_effects WHERE google_conversation_id=?1 AND in_flight_token=?2";
/// An older build that turns the read setting off with a plain update must still retire the read
/// state, because it does not know these tables.
const RETIRE_ON_DISABLE_TRIGGER_SQL: &str =
    "CREATE TRIGGER IF NOT EXISTS rcs_read_retire_on_disable
    AFTER UPDATE OF phone_read_enabled ON gateway_settings WHEN NEW.phone_read_enabled=0
    BEGIN DELETE FROM rcs_read_effects; DELETE FROM rcs_read_watermarks; END;";

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS rcs_read_effects(
            google_conversation_id TEXT PRIMARY KEY,
            lane_conversation_id TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0,
            ownership_generation INTEGER NOT NULL,
            read_sort_at_ms INTEGER NOT NULL,
            read_local_order INTEGER NOT NULL,
            rearm_seq INTEGER NOT NULL,
            in_flight_token INTEGER,
            reserved_rearm_seq INTEGER,
            deferred_at_ms INTEGER NOT NULL DEFAULT 0,
            key_epoch INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS rcs_read_watermarks(
            google_conversation_id TEXT PRIMARY KEY,
            lane_conversation_id TEXT NOT NULL,
            read_through_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            sweep_state INTEGER NOT NULL DEFAULT 0 CHECK(sweep_state IN (0,1,2)),
            queued_seq INTEGER NOT NULL DEFAULT 0,
            checked_at_ms INTEGER NOT NULL DEFAULT 0,
            ownership_generation INTEGER NOT NULL,
            key_epoch INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS rcs_read_watermarks_queued ON rcs_read_watermarks(sweep_state,queued_seq,google_conversation_id);
         CREATE INDEX IF NOT EXISTS rcs_read_watermarks_parked ON rcs_read_watermarks(sweep_state,checked_at_ms,google_conversation_id);
         CREATE INDEX IF NOT EXISTS rcs_read_watermarks_unclaimed ON rcs_read_watermarks(lane_conversation_id,updated_at_ms,google_conversation_id);
         CREATE INDEX IF NOT EXISTS rcs_read_effects_created ON rcs_read_effects(created_at_ms);
         CREATE INDEX IF NOT EXISTS rcs_read_effects_attempts ON rcs_read_effects(attempts,in_flight_token);",
    )?;
    // A reservation still held at open belongs to an attempt that was interrupted, so its outcome
    // is unknown and the read is dropped. A re-armed read is a newer authorization and survives.
    conn.execute(
        "DELETE FROM rcs_read_effects WHERE in_flight_token IS NOT NULL AND rearm_seq=reserved_rearm_seq",
        [],
    )?;
    conn.execute(
        "UPDATE rcs_read_effects SET in_flight_token=NULL,reserved_rearm_seq=NULL WHERE in_flight_token IS NOT NULL",
        [],
    )?;
    let epoch = active_epoch(conn)?;
    conn.execute("DELETE FROM rcs_read_effects WHERE key_epoch!=?1", [epoch])?;
    conn.execute(
        "DELETE FROM rcs_read_watermarks WHERE key_epoch!=?1",
        [epoch],
    )?;
    if meta_value(conn, "restore_guard")?.is_some() {
        conn.execute_batch("DELETE FROM rcs_read_effects; DELETE FROM rcs_read_watermarks;")?;
    }
    if has_phone_read_column(conn)? {
        conn.execute_batch(RETIRE_ON_DISABLE_TRIGGER_SQL)?;
    }
    if phone_read_enabled_stored(conn)? {
        ensure_indexes(conn)?;
    }
    Ok(())
}

/// The indexes only the gateway's read sync queries use. They are built while the read setting is
/// on (on open and when it is saved); other devices never pay for them. Queries stay correct
/// without them, only slower.
pub(crate) fn ensure_indexes(conn: &Connection) -> Result<(), Error> {
    // Older builds created the unseen-effective index without `id`. Replace it so upgraded DBs
    // match fresh ones; when it is already current this only reads and writes nothing.
    let outdated_unseen_effective: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='messages_rcs_read_unseen_effective'
           AND instr(COALESCE(sql,''),'effective_conversation_id, id')=0
           AND instr(COALESCE(sql,''),'effective_conversation_id,id')=0)",
        [],
        |row| row.get(0),
    )?;
    if outdated_unseen_effective {
        conn.execute_batch("DROP INDEX IF EXISTS messages_rcs_read_unseen_effective;")?;
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS rcs_message_identities_google_conversation ON rcs_message_identities(google_conversation_id);
         CREATE INDEX IF NOT EXISTS rcs_message_identities_membership ON rcs_message_identities(message_id, google_conversation_id, conversation_id, ownership_generation);
         CREATE INDEX IF NOT EXISTS messages_rcs_read_unseen_lane ON messages(conversation_id,local_order,actual_sent_at_ms) WHERE seen=0;
         CREATE INDEX IF NOT EXISTS messages_rcs_read_unseen_effective ON messages(effective_conversation_id, id) WHERE seen=0;",
    )?;
    Ok(())
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        [name],
        |row| row.get(0),
    )?)
}

fn has_phone_read_column(conn: &Connection) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('gateway_settings') WHERE name='phone_read_enabled')",
        [],
        |row| row.get(0),
    )?)
}

/// Whether the stored read setting is on. A missing table, column or row reads as off.
fn phone_read_enabled_stored(conn: &Connection) -> Result<bool, Error> {
    if !has_phone_read_column(conn)? {
        return Ok(false);
    }
    Ok(conn
        .query_row(
            "SELECT phone_read_enabled FROM gateway_settings WHERE id=1",
            [],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}
