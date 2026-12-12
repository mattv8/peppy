#[test]
fn main_acknowledgement_keeps_refusals_and_panel_acknowledgement_clears_them() {
    let mut failures = SendFailures::default();
    failures.refuse("chat");
    failures.acknowledge_main("chat", Some("message"));
    assert!(failures.displayed("chat", Some("message")));
    failures.accept("chat");
    assert!(!failures.displayed("chat", Some("message")));
    failures.refuse("chat");
    failures.acknowledge("chat", Some("message"));
    assert!(!failures.displayed("chat", Some("message")));
}

#[test]
fn collapse_pending_is_not_a_viewed_panel() {
    let mut failures = SendFailures::default();
    failures.refuse("chat");
    let scope = viewing_scope(true, true, false);
    assert_eq!(scope, None);
    if let Some(scope) = scope {
        failures.acknowledge_for_scope("chat", None, scope);
    }
    assert!(failures.displayed("chat", None));
    assert_eq!(
        viewing_scope(true, true, true),
        Some(ViewingScope::MainWindow)
    );
    assert_eq!(viewing_scope(true, false, true), Some(ViewingScope::Panel));
    assert_eq!(viewing_scope(false, false, false), None);
}

#[test]
fn persisted_acknowledgement_does_not_override_memory() {
    let mut failures = SendFailures::default();
    failures.seed("chat", Some("first"));
    failures.seed("chat", Some("second"));
    assert!(!failures.displayed("chat", Some("first")));
    assert!(failures.displayed("chat", Some("second")));
}

#[test]
fn originating_session_identity_fences_late_results() {
    let original = Arc::new(());
    let same = original.clone();
    let replacement = Arc::new(());
    assert!(same_session(&original, &same));
    assert!(!same_session(&original, &replacement));
    let mut failures = SendFailures::default();
    assert!(!failures.settle("chat", false, false, true, true));
    assert!(!failures.displayed("chat", None));
    assert!(!failures.settle("chat", true, false, true, false));
    assert!(!failures.settle("chat", true, false, false, true));
    assert!(!failures.displayed("chat", None));
    failures.refuse("chat");
    assert!(!failures.settle("chat", false, true, false, true));
    assert!(failures.displayed("chat", None));
    assert!(failures.settle("chat", true, true, false, true));
    assert!(!failures.displayed("chat", None));
}

#[test]
fn send_failures_acknowledge_and_track_new_messages() {
    let mut failures = super::SendFailures::default();
    assert!(failures.refuse("chat"));
    assert!(failures.displayed("chat", None));
    failures.acknowledge("chat", Some("first"));
    assert!(!failures.displayed("chat", Some("first")));
    assert!(failures.displayed("chat", Some("second")));
    failures.refuse("chat");
    failures.accept("chat");
    assert!(failures.displayed("chat", Some("second")));
    failures.remap("chat", "other");
    assert!(!failures.displayed("other", Some("first")));
    failures.forget("other");
    assert!(failures.displayed("other", Some("first")));
    failures.refuse("chat");
    failures.clear();
    assert!(!failures.displayed("chat", None));
}

#[test]
fn only_outgoing_failed_states_mark_the_latest_message() {
    use peppy_client_core::{Direction, SendState};
    for state in [
        SendState::FailedBeforeSubmission,
        SendState::FailedConfirmed,
        SendState::OutcomeUnknown,
    ] {
        assert!(super::is_failed_send(Direction::Outgoing, Some(state)));
        assert!(!super::is_failed_send(Direction::Incoming, Some(state)));
    }
    assert!(!super::is_failed_send(Direction::Outgoing, None));
    assert!(!super::is_failed_send(
        Direction::Outgoing,
        Some(SendState::Sent)
    ));
}
use super::*;

#[test]
fn failed_send_takes_priority_over_failed_reaction() {
    let reaction = || Ok(Some("reaction".to_owned()));
    assert_eq!(
        select_head_failure(Some("send".into()), || panic!("not looked up")).unwrap(),
        Some("send".into())
    );
    assert_eq!(
        select_head_failure(None, reaction).unwrap(),
        Some("reaction".into())
    );
    assert_eq!(select_head_failure(None, || Ok(None)).unwrap(), None);
}

#[test]
fn host_redirect_lookup_failure_protects_only_failed_id() {
    let failed = ConversationId::new();
    let source = ConversationId::new();
    let target = ConversationId::new();
    let (redirects, protected) = collect_redirects(
        [failed.to_string(), source.to_string()]
            .into_iter()
            .collect(),
        |id| {
            if id == failed {
                Err(BridgeError::host_state())
            } else {
                Ok(Some(target))
            }
        },
    );
    assert_eq!(redirects, vec![(source.to_string(), target.to_string())]);
    assert_eq!(protected, [failed.to_string()].into_iter().collect());
}
use crate::heads::{GenerationFence, PanelLayout};
use crate::tests::{fixture_at, input, open};
use peppy_client_core::IncomingSms;
use std::sync::atomic::Ordering;

fn locally_saved_draft_without_sync_unlock() -> (
    crate::tests::Fixture,
    Arc<crate::session::Session>,
    ConversationId,
) {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let draft = session
        .save_draft(&input(
            "draft-new",
            "",
            "offline draft",
            &["+15555550100"],
            "0",
        ))
        .unwrap();
    let conversation = ConversationId::from_str(&draft.conversation_id).unwrap();
    (fixture, session, conversation)
}

fn photo_cache() -> PhotoCache {
    Arc::new(Mutex::new(PhotoCacheEntries {
        entries: HashMap::new(),
        epoch: 0,
    }))
}

#[test]
fn recent_entries_preserve_newest_order_and_disambiguate_labels() {
    let ids = vec!["newest".into(), "missing".into(), "older".into()];
    let names = HashMap::from([
        ("newest".into(), "Ada".into()),
        ("older".into(), "Ada".into()),
    ]);

    assert_eq!(
        recent_tray_entries(&ids, &names),
        vec![
            ("newest".into(), "Ada".into()),
            ("older".into(), "Ada 2".into()),
        ]
    );
}

#[test]
fn recent_labels_reserve_real_names_before_disambiguation() {
    let ids = vec!["a".into(), "b".into(), "c".into()];
    let names = HashMap::from([
        ("a".into(), "Alice".into()),
        ("b".into(), "Alice".into()),
        ("c".into(), "Alice 2".into()),
    ]);
    assert_eq!(
        recent_tray_entries(&ids, &names),
        vec![
            ("a".into(), "Alice".into()),
            ("b".into(), "Alice 3".into()),
            ("c".into(), "Alice 2".into()),
        ]
    );
}

#[test]
fn recent_labels_are_normalized_and_budgeted_before_disambiguation() {
    let ids = vec!["a".into(), "b".into()];
    let names = HashMap::from([
        ("a".into(), format!("{} first", "X".repeat(72))),
        ("b".into(), format!("{} second", "X".repeat(72))),
    ]);
    let entries = recent_tray_entries(&ids, &names);
    assert_eq!(entries[0].1, format!("{}…", "X".repeat(71)));
    assert_eq!(entries[1].1, format!("{}… 2", "X".repeat(71)));
}

#[test]
fn tray_roster_prefers_even_one_core_member_and_falls_back_for_empty_roster() {
    let fallback = vec!["old-a".into(), "old-b".into()];
    assert_eq!(
        tray_roster(Some(&["current".into()]), &fallback),
        vec!["current"]
    );
    assert_eq!(tray_roster(Some(&[]), &fallback), fallback);
}

#[test]
fn core_group_source_overrides_unrelated_fallback_roster_and_name() {
    let head = RawHead {
        id: "id".into(),
        name: "legacy".into(),
        participants: Some(vec!["old-a".into(), "old-b".into()]),
        stored: true,
        draft_recipients: None,
        draft_name: None,
        recipientless: false,
        unread: 0,
        failed_message: None,
        nickname: None,
    };
    let view = peppy_client_core::GroupView {
        name: None,
        members: vec!["current".into()],
        state: peppy_client_core::GroupLinkState::Live,
        member_revision: 1,
        can_create: false,
        create_needs_confirmation: false,
        can_change_members: false,
        member_changes: vec![],
        member_change_settling: false,
        can_change_name: false,
        name_change_fenced: false,
        name_change: None,
    };
    let group = tray_group_source(Some(view.clone()), &head).unwrap();
    assert_eq!(group.members, vec!["current"]);
    let group = tray_group_source(
        Some(peppy_client_core::GroupView {
            name: Some("Named group".into()),
            ..view
        }),
        &head,
    )
    .unwrap();
    assert_eq!(group.name.as_deref(), Some("Named group"));
    assert!(group.members.is_empty());
}

#[test]
fn fallback_with_one_distinct_address_keeps_direct_label() {
    let head = RawHead {
        id: "id".into(),
        name: "+12025550100".into(),
        participants: Some(vec!["+12025550100".into(), "(202) 555-0100".into()]),
        stored: false,
        draft_recipients: None,
        draft_name: None,
        recipientless: false,
        unread: 0,
        failed_message: None,
        nickname: None,
    };
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open(&fixture, &fixture.binding, &[]);
    let group = tray_group(&session, &head).unwrap();
    assert_eq!(group.members, vec!["+12025550100"]);
    assert!(group.name.is_none());
}

#[test]
fn draft_group_keeps_window_label_and_uses_tray_format_in_both_paths() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let draft = session
        .save_draft(&input(
            "tray-group-draft",
            "",
            "draft",
            &["+15555550103", "+15555550102", "+15555550101"],
            "0",
        ))
        .unwrap();
    let conversation = ConversationId::from_str(&draft.conversation_id).unwrap();
    let single = resolve_one(&session, conversation, &photo_cache()).unwrap();
    let batch = resolve_heads(
        &session,
        &HashSet::from([conversation.to_string()]),
        &photo_cache(),
    )
    .unwrap()
    .unwrap()
    .pop()
    .unwrap();
    assert_eq!(single.label, "+15555550103, +15555550102, +15555550101");
    assert_eq!(single.name, "+15555550101, +15555550102 (and 1 other)");
    assert_eq!(batch.name, single.name);
    assert_eq!(batch.label, single.label);
}

#[test]
fn gb_draft_aliases_resolve_as_one_person_without_changing_window() {
    let display_name = "Alexandria Catherine Rose";
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    session
        .client
        .set_server_compaction_state(true, true)
        .unwrap();
    session
        .client
        .capture_contact_book(
            &serde_json::json!({
                "schema_version": 1,
                "book": {"id":"gb-book", "owner_device_id": fixture.binding.device_id,
                    "generation":"1", "state":"active", "region":"GB",
                    "capabilities":{"read":true}},
                "contacts":[{"id":"gb-contact", "book_id":"gb-book", "display_name":display_name,
                    "phones":[{"id":"p1","value":"+442079460018"}]}]
            })
            .to_string(),
        )
        .unwrap();
    let draft = session
        .save_draft(&input(
            "gb-alias",
            "",
            "draft",
            &["02079460018", "+442079460018"],
            "0",
        ))
        .unwrap();
    let conversation = ConversationId::from_str(&draft.conversation_id).unwrap();
    let head = resolve_one(&session, conversation, &photo_cache()).unwrap();
    assert_eq!(head.name, display_name);
    assert_eq!(head.label, format!("{display_name}, {display_name}"));
    assert_eq!(
        tray_entries(vec![("id".into(), head.name.clone())])[0].1,
        display_name
    );
    let batch = resolve_heads(
        &session,
        &HashSet::from([conversation.to_string()]),
        &photo_cache(),
    )
    .unwrap()
    .unwrap()
    .pop()
    .unwrap();
    assert_eq!(batch.name, display_name);
    assert_eq!(batch.label, head.label);
    let draft = session
        .save_draft(&input(
            "gb-two",
            "",
            "draft",
            &["02079460018", "+442079460018", "+442079460019"],
            "0",
        ))
        .unwrap();
    let conversation = ConversationId::from_str(&draft.conversation_id).unwrap();
    let head = resolve_one(&session, conversation, &photo_cache()).unwrap();
    assert_eq!(head.name, "+442079460019, Alexandria Catherine Ro…");
}

#[test]
fn stored_group_refreshes_recent_senders_without_changing_window_face() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    let draft = session
        .save_draft(&input(
            "tray-activity",
            "",
            "draft",
            &["+15555550101", "+15555550102", "+15555550103"],
            "0",
        ))
        .unwrap();
    let conversation = ConversationId::from_str(&draft.conversation_id).unwrap();
    for (index, (sender, provider_id)) in [
        ("+15555550103", "tray-activity-1"),
        ("+15555550102", "tray-activity-2"),
    ]
    .into_iter()
    .enumerate()
    {
        session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: Some(conversation),
                sender_address: sender.into(),
                body: "hello".into(),
                provider_message_id: Some(provider_id.into()),
                imported: false,
            })
            .unwrap();
        if index == 0 {
            assert_eq!(
                resolve_one(&session, conversation, &photo_cache())
                    .unwrap()
                    .name,
                "+15555550103, +15555550101 (and 1 other)"
            );
        }
    }
    let single = resolve_one(&session, conversation, &photo_cache()).unwrap();
    let batch = resolve_heads(
        &session,
        &HashSet::from([conversation.to_string()]),
        &photo_cache(),
    )
    .unwrap()
    .unwrap()
    .pop()
    .unwrap();
    assert_eq!(single.name, "+15555550102, +15555550103 (and 1 other)");
    assert_eq!(batch.name, single.name);
    assert_eq!(batch.label, single.label);
    assert_eq!(single.label, "+15555550102");
}

#[test]
fn personal_nickname_titles_the_head_but_not_its_avatar() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    let draft = session
        .save_draft(&input("nickname-head", "", "draft", &["+15555550111"], "0"))
        .unwrap();
    let conversation = ConversationId::from_str(&draft.conversation_id).unwrap();
    session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: Some(conversation),
            sender_address: "+15555550111".into(),
            body: "hello".into(),
            provider_message_id: Some("nickname-head-1".into()),
            imported: false,
        })
        .unwrap();
    let original = resolve_one(&session, conversation, &photo_cache()).unwrap();
    session
        .set_conversation_nickname(&conversation.to_string(), Some("Mom".into()))
        .unwrap();
    let named = resolve_one(&session, conversation, &photo_cache()).unwrap();
    assert_eq!(named.name, "Mom");
    assert_eq!(named.label, "Mom");
    assert_eq!(named.glyph, original.glyph);
    assert_eq!(named.color, original.color);
    session
        .set_conversation_nickname(&conversation.to_string(), None)
        .unwrap();
    let cleared = resolve_one(&session, conversation, &photo_cache()).unwrap();
    assert_eq!(cleared.name, original.name);
    assert_eq!(cleared.label, original.label);
}

#[test]
fn shared_group_name_titles_named_group_heads_and_nickname_outranks_it() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let mut draft_input = input(
        "named-group-head",
        "",
        "draft",
        &["+15555550121", "+15555550122"],
        "0",
    );
    draft_input.group_name = Some("Family".into());
    let draft = session.save_draft(&draft_input).unwrap();
    let conversation = ConversationId::from_str(&draft.conversation_id).unwrap();
    let named = resolve_one(&session, conversation, &photo_cache()).unwrap();
    assert_eq!(named.name, "Family");
    assert_eq!(named.label, "Family");
    let batch = resolve_heads(
        &session,
        &HashSet::from([conversation.to_string()]),
        &photo_cache(),
    )
    .unwrap()
    .unwrap()
    .pop()
    .unwrap();
    assert_eq!(batch.name, named.name);
    assert_eq!(batch.label, named.label);

    let unnamed = resolve_one_raw_head(
        &session,
        RawHead {
            id: conversation.to_string(),
            name: "+15555550121, +15555550122".into(),
            participants: Some(vec!["+15555550121".into(), "+15555550122".into()]),
            stored: false,
            draft_recipients: None,
            draft_name: None,
            recipientless: false,
            unread: 0,
            failed_message: None,
            nickname: None,
        },
        &photo_cache(),
        &BTreeMap::new(),
    );
    let nicknamed = resolve_one_raw_head(
        &session,
        RawHead {
            id: conversation.to_string(),
            name: "+15555550121, +15555550122".into(),
            participants: Some(vec!["+15555550121".into(), "+15555550122".into()]),
            stored: false,
            draft_recipients: None,
            draft_name: Some("Family".into()),
            recipientless: false,
            unread: 0,
            failed_message: None,
            nickname: Some("Home".into()),
        },
        &photo_cache(),
        &BTreeMap::new(),
    );
    assert_eq!(nicknamed.name, "Home");
    assert_eq!(nicknamed.label, "Home");
    assert_eq!(nicknamed.glyph, unnamed.glyph);
    assert_eq!(nicknamed.color, unnamed.color);
}

#[test]
fn control_characters_are_stripped_from_shared_group_names_in_heads() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let head_with_group_name = |draft_name: Option<&str>| RawHead {
        id: "control-group-head".into(),
        name: "+15555550121, +15555550122".into(),
        participants: Some(vec!["+15555550121".into(), "+15555550122".into()]),
        stored: false,
        draft_recipients: None,
        draft_name: draft_name.map(str::to_owned),
        recipientless: false,
        unread: 0,
        failed_message: None,
        nickname: None,
    };
    let unnamed = resolve_one_raw_head(
        &session,
        head_with_group_name(None),
        &photo_cache(),
        &BTreeMap::new(),
    );
    let named = resolve_one_raw_head(
        &session,
        head_with_group_name(Some("Family\0\u{7}")),
        &photo_cache(),
        &BTreeMap::new(),
    );
    assert_eq!(named.name, "Family");
    assert_eq!(named.label, "Family");
    assert!(!named.label.contains('\0'));

    let control_only = resolve_one_raw_head(
        &session,
        head_with_group_name(Some("\0\u{7}")),
        &photo_cache(),
        &BTreeMap::new(),
    );
    assert_eq!(control_only.name, unnamed.name);
    assert_eq!(control_only.label, unnamed.label);
}

#[test]
fn nondisplayable_session_yields_no_authoritative_head_resolution() {
    let (_fixture, session, conversation) = locally_saved_draft_without_sync_unlock();
    let persisted = [conversation.to_string()];
    session.cancel.cancel();

    let resolution = resolve_heads(
        &session,
        &persisted.iter().cloned().collect(),
        &photo_cache(),
    )
    .unwrap();

    assert!(resolution.is_none());
}

#[test]
fn unchanged_recent_menu_does_not_require_a_native_rebuild() {
    let entries = vec![("conversation".into(), "Ada".into())];

    assert!(!recent_menu_changed(Some(&entries), &entries));
    assert!(recent_menu_changed(Some(&entries), &[]));
    assert!(recent_menu_changed(None, &entries));
}

#[test]
fn only_failed_recent_expansion_requires_main_window_fallback() {
    assert!(recent_activation_failed(
        ActivationMode::ExpandOrFocus,
        false
    ));
    assert!(!recent_activation_failed(
        ActivationMode::ExpandOrFocus,
        true
    ));
    assert!(!recent_activation_failed(ActivationMode::Toggle, false));
}

#[test]
fn head_face_reveals_resolved_photo_and_group_names() {
    let photo = HeadPhoto {
        edge: 1,
        rgba: Arc::from([0, 0, 0, 255]),
    };
    assert!(matches!(
        head_face(
            AvatarKind::Person,
            Some(ResolvedFace {
                display_name: "Ada Lovelace".into(),
                photo: Some(photo),
            }),
            Some("+18015551234"),
            &[],
            false,
        ),
        (HeadGlyph::Photo(_), label) if label == "Ada Lovelace"
    ));
    assert_eq!(
        head_face(AvatarKind::Group, None, None, &["Ada".into()], false),
        (HeadGlyph::Group, "Ada".into())
    );
}

#[test]
fn head_face_selects_glyphs_and_labels() {
    let photo = HeadPhoto {
        edge: 1,
        rgba: Arc::from([0, 0, 0, 255]),
    };
    assert!(matches!(
        head_face(
            AvatarKind::Person,
            Some(ResolvedFace {
                display_name: "Ada".into(),
                photo: Some(photo),
            }),
            None,
            &[],
            false,
        ),
        (HeadGlyph::Photo(_), label) if label == "Ada"
    ));
    assert_eq!(
        head_face(
            AvatarKind::Person,
            Some(ResolvedFace {
                display_name: "Ada Lovelace".into(),
                photo: None,
            }),
            None,
            &[],
            false,
        ),
        (HeadGlyph::Initials("AL".into()), "Ada Lovelace".into())
    );
    assert_eq!(
        head_face(
            AvatarKind::Person,
            Some(ResolvedFace {
                display_name: "+18015551234".into(),
                photo: None,
            }),
            None,
            &[],
            false,
        ),
        (HeadGlyph::Person, "+18015551234".into())
    );
    assert_eq!(
        head_face(AvatarKind::Person, None, None, &[], false),
        (HeadGlyph::Person, "Conversation".into())
    );
    assert_eq!(
        head_face(AvatarKind::Person, None, Some("+18015551234"), &[], false,),
        (HeadGlyph::Person, "+18015551234".into())
    );
    assert_eq!(
        head_face(
            AvatarKind::Group,
            None,
            None,
            &["Ada".into(), "+18015551234".into()],
            false,
        ),
        (HeadGlyph::Group, "Ada, +18015551234".into())
    );
}

#[test]
fn recipientless_drafts_and_duplicate_labels_are_safe_in_the_tray() {
    assert_eq!(
        head_face(AvatarKind::Person, None, None, &[], true),
        (HeadGlyph::Person, "New message".into())
    );
    assert_eq!(
        tray_entries(vec![
            ("b".into(), "Conversation".into()),
            ("a".into(), "Conversation".into()),
            ("draft".into(), "New message".into()),
        ]),
        vec![
            ("a".into(), "Conversation".into()),
            ("b".into(), "Conversation 2".into()),
            ("draft".into(), "New message".into()),
        ]
    );
}

#[test]
fn programmatic_geometry_guard_tolerates_two_physical_pixels() {
    let written = PhysicalRect {
        x: 10,
        y: 20,
        width: 680,
        height: 880,
    };
    assert!(same_geometry(
        written,
        PhysicalRect {
            x: 12,
            y: 18,
            width: 682,
            height: 878
        }
    ));
    assert!(!same_geometry(written, PhysicalRect { x: 13, ..written }));
}

#[test]
fn matching_recorded_geometry_skips_persist() {
    let rect = PhysicalRect {
        x: 10,
        y: 20,
        width: 340,
        height: 440,
    };
    assert!(skip_panel_persist(Some(rect), rect));
    assert!(!skip_panel_persist(None, rect));
}

#[test]
fn windowed_panel_without_topmost_restores_it() {
    assert!(should_restore_panel_topmost(Some(false), Some(false)));
    assert!(!should_restore_panel_topmost(Some(true), Some(false)));
    assert!(!should_restore_panel_topmost(Some(false), Some(true)));
    assert!(!should_restore_panel_topmost(None, Some(false)));
    assert!(!should_restore_panel_topmost(Some(false), None));
}

#[test]
fn panel_geometry_is_persisted_in_logical_points_relative_to_head() {
    let frame = HeadFrame {
        x: 200.0,
        y: 100.0,
        width: 112.0,
        height: 112.0,
        work_x: 0.0,
        work_y: 0.0,
        work_width: 2000.0,
        work_height: 1600.0,
        scale_factor: 2.0,
    };
    let layout = panel_layout_from_physical(
        &frame,
        PhysicalRect {
            x: 240,
            y: 228,
            width: 680,
            height: 880,
        },
    );
    assert_eq!(
        (
            layout.width,
            layout.height,
            layout.offset_x,
            layout.offset_y
        ),
        (340.0, 440.0, 20.0, 64.0)
    );
}

#[test]
fn resolved_heads_clear_unread_after_scoped_mark_seen() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    let draft = session
        .save_draft(&input("head-unread-draft", "", "", &["+15555550101"], "0"))
        .unwrap();
    let conversation = ConversationId::from_str(&draft.conversation_id).unwrap();
    let captured = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: Some(conversation),
            sender_address: "+15555550101".into(),
            body: "new incoming message".into(),
            provider_message_id: Some("head-unread-clear".into()),
            imported: false,
        })
        .unwrap();
    assert_eq!(captured.conversation_id, conversation);
    let id = conversation.to_string();
    let wanted = HashSet::from([id.clone()]);
    assert!(
        resolve_heads(&session, &wanted, &photo_cache())
            .unwrap()
            .unwrap()[0]
            .unread
            >= 1
    );
    let message = session.client.messages(conversation).unwrap()[0]
        .payload
        .record
        .message_id
        .to_string();
    session
        .mark_seen_scoped(&[message], Some(conversation))
        .unwrap();
    assert_eq!(
        resolve_heads(&session, &wanted, &photo_cache())
            .unwrap()
            .unwrap()[0]
            .unread,
        0
    );
}

#[test]
fn locally_saved_draft_resolves_without_an_active_sync_epoch() {
    let (_fixture, session, conversation) = locally_saved_draft_without_sync_unlock();
    assert_eq!(session.client.key_status().unwrap().active_epoch, None);

    let head = resolve_one(&session, conversation, &photo_cache()).unwrap();

    assert_eq!(head.id, conversation.to_string());
    assert_eq!(head.name, "+15555550100");
    let restored = resolve_heads(
        &session,
        &HashSet::from([conversation.to_string()]),
        &photo_cache(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].id, conversation.to_string());
}

#[test]
fn locally_saved_draft_resolves_with_a_locked_active_sync_epoch() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let conversation = {
        let session = open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        let draft = session
            .save_draft(&input(
                "draft-new",
                "",
                "offline draft",
                &["+15555550100"],
                "0",
            ))
            .unwrap();
        let conversation = ConversationId::from_str(&draft.conversation_id).unwrap();
        let avatar = conversation_avatar(
            &conversation.to_string(),
            "+15555550100",
            Some(&["+15555550100".into()]),
            false,
        );
        let automatic_index = palette_index(&avatar.seed);
        let override_index = (automatic_index + 1) % 120;
        session
            .client
            .set_conversation_tone(&avatar.seed, Some(override_index as u8))
            .unwrap();
        conversation
    };
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let keys = session.client.key_status().unwrap();
    assert_eq!(keys.active_epoch, Some(1));
    assert!(!keys.unlocked_epochs.contains(&1));
    session.status.lock().unwrap().vault = Some(crate::session::VaultSummary {
        epoch: 2,
        fingerprint: "newer-sync-epoch".into(),
    });

    let automatic_color = crate::head_palette::head_color(palette_index(
        &conversation_avatar(
            &conversation.to_string(),
            "+15555550100",
            Some(&["+15555550100".into()]),
            false,
        )
        .seed,
    ));
    let head = resolve_one(&session, conversation, &photo_cache()).unwrap();
    assert_eq!(head.id, conversation.to_string());
    assert_eq!(head.color, automatic_color);
    let restored = resolve_heads(
        &session,
        &HashSet::from([conversation.to_string()]),
        &photo_cache(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].id, conversation.to_string());
}

#[test]
fn locally_saved_draft_remains_available_after_sync_passphrase_mismatch() {
    let (_fixture, session, conversation) = locally_saved_draft_without_sync_unlock();
    session.mismatch.store(true, Ordering::Release);
    assert_eq!(
        resolve_one(&session, conversation, &photo_cache())
            .unwrap()
            .id,
        conversation.to_string()
    );
    let restored = resolve_heads(
        &session,
        &HashSet::from([conversation.to_string()]),
        &photo_cache(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].id, conversation.to_string());
}

#[test]
fn local_head_resolution_rejects_cancelled_session() {
    let (_fixture, session, conversation) = locally_saved_draft_without_sync_unlock();
    session.cancel.cancel();
    assert!(!session_displayable(&session).unwrap());
    assert_eq!(
        resolve_one(&session, conversation, &photo_cache())
            .err()
            .unwrap()
            .code,
        "session-unavailable"
    );
}

#[test]
fn local_head_resolution_rejects_revoked_session() {
    let (_fixture, session, conversation) = locally_saved_draft_without_sync_unlock();
    session.status.lock().unwrap().revoked = true;
    assert!(!session_displayable(&session).unwrap());
    assert_eq!(
        resolve_one(&session, conversation, &photo_cache())
            .err()
            .unwrap()
            .code,
        "session-unavailable"
    );
}

fn visible_runtime_state(
    binding: Binding,
    session: Arc<crate::session::Session>,
    conversation_id: &str,
    generation: u64,
) -> RuntimeState {
    let mut state = RuntimeState::new(generation);
    state.binding = Some(binding);
    state.session = Some(session);
    state.recent_entries = Some(vec![(conversation_id.into(), "Ada".into())]);
    state.layout_cache.insert(conversation_id.into(), None);
    state.heads.insert(
        conversation_id.into(),
        ActiveHead {
            instance: 1,
            shown: true,
            position: position(),
            frame: None,
            generation,
            panel: true,
            name: "Ada".into(),
            glyph: HeadGlyph::Person,
            color: [1, 2, 3],
            label: "Ada".into(),
            unread: 1,
            failed_message: None,
        },
    );
    state
}

fn persisted_pin_store(binding: &Binding, conversation_id: &str) -> (tempfile::TempDir, PinStore) {
    let root = tempfile::tempdir().unwrap();
    let pins = PinStore::new(root.path());
    pins.upsert(
        binding,
        Pin {
            conversation_id: conversation_id.into(),
            acknowledged_failure: None,
            position: position(),
        },
    )
    .unwrap();
    (root, pins)
}

fn pin_ids(pins: &PinStore, binding: &Binding) -> Vec<String> {
    pins.pins(binding)
        .unwrap()
        .into_iter()
        .map(|pin| pin.conversation_id)
        .collect()
}

fn invalidate_generation(previous: u64) -> u64 {
    let mut fence = GenerationFence::default();
    for _ in 0..previous {
        fence.invalidate();
    }
    let cleared = fence.invalidate();
    assert!(!fence.accepts(previous));
    cleared
}

#[test]
fn initial_revocation_clears_visible_runtime_and_hides_panel_without_unpinning() {
    let (fixture, session, _) = locally_saved_draft_without_sync_unlock();
    let conversation_id = uuid::Uuid::new_v4().to_string();
    let (_root, pins) = persisted_pin_store(&fixture.binding, &conversation_id);
    let original_pins = pin_ids(&pins, &fixture.binding);
    let mut state = visible_runtime_state(fixture.binding.clone(), session, &conversation_id, 4);

    let outcome = admitted_refresh_session(
        &fixture.binding,
        Err(BridgeError::new("revoked", "The device was revoked.")),
    );

    assert!(matches!(outcome, RefreshVisibility::Clear));
    let labels = clear_visible_state(&mut state, invalidate_generation(4));
    let mut hidden_panels = Vec::new();
    hide_visible_panels(&labels, |label| hidden_panels.push(label.to_owned()));
    assert_eq!(
        hidden_panels,
        vec![format!("{}{}", tray::COMPOSER_PREFIX, conversation_id)]
    );
    assert_eq!(state.generation, 5);
    assert!(state.heads.is_empty());
    assert!(state.session.is_none());
    assert_eq!(pin_ids(&pins, &fixture.binding), original_pins);
}

#[test]
fn transient_admission_error_preserves_last_good_visible_runtime_and_pins() {
    let (fixture, session, _) = locally_saved_draft_without_sync_unlock();
    let conversation_id = uuid::Uuid::new_v4().to_string();
    let (_root, pins) = persisted_pin_store(&fixture.binding, &conversation_id);
    let original_pins = pin_ids(&pins, &fixture.binding);
    let state = visible_runtime_state(fixture.binding.clone(), session, &conversation_id, 4);

    let outcome = admitted_refresh_session(
        &fixture.binding,
        Err(BridgeError::new(
            "network",
            "The server is temporarily unavailable.",
        )),
    );

    assert!(matches!(
        outcome,
        RefreshVisibility::Preserve {
            clear_recents: false
        }
    ));
    assert!(state.heads.contains_key(&conversation_id));
    assert!(state.heads[&conversation_id].panel);
    assert_eq!(state.generation, 4);
    assert_eq!(pin_ids(&pins, &fixture.binding), original_pins);
}

#[test]
fn revocation_during_resolution_clears_visible_runtime_and_hides_panel_without_unpinning() {
    let (fixture, session, _) = locally_saved_draft_without_sync_unlock();
    let conversation_id = uuid::Uuid::new_v4().to_string();
    let (_root, pins) = persisted_pin_store(&fixture.binding, &conversation_id);
    let original_pins = pin_ids(&pins, &fixture.binding);
    let mut state = visible_runtime_state(
        fixture.binding.clone(),
        session.clone(),
        &conversation_id,
        4,
    );
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let resolution_entered = entered.clone();
    let resolution_release = release.clone();
    let revoked_session = session.clone();
    let outcome = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async move {
            tokio::join!(
                resolved_refresh_visibility(
                    &session,
                    async move {
                        resolution_entered.notify_one();
                        resolution_release.notified().await;
                        Ok::<_, BridgeError>(Some(()))
                    },
                    async { RefreshRevalidation::Stale },
                ),
                async move {
                    entered.notified().await;
                    revoked_session.status.lock().unwrap().revoked = true;
                    release.notify_one();
                },
            )
            .0
        });

    assert!(matches!(outcome, RefreshVisibility::Clear));
    let labels = clear_visible_state(&mut state, invalidate_generation(4));
    let mut hidden_panels = Vec::new();
    hide_visible_panels(&labels, |label| hidden_panels.push(label.to_owned()));
    assert_eq!(
        hidden_panels,
        vec![format!("{}{}", tray::COMPOSER_PREFIX, conversation_id)]
    );
    assert_eq!(state.generation, 5);
    assert!(state.heads.is_empty());
    assert_eq!(pin_ids(&pins, &fixture.binding), original_pins);
}

#[test]
fn definitive_revocation_clears_runtime_heads_without_touching_persisted_state() {
    let (_fixture, session, _) = locally_saved_draft_without_sync_unlock();
    let mut state = RuntimeState::new(4);
    state.session = Some(session);
    state.recent_entries = Some(vec![("conversation".into(), "Ada".into())]);
    state.layout_cache.insert("conversation".into(), None);
    state.heads.insert(
        "conversation".into(),
        ActiveHead {
            instance: 1,
            shown: true,
            position: position(),
            frame: None,
            generation: 4,
            panel: true,
            name: "Ada".into(),
            glyph: HeadGlyph::Person,
            color: [1, 2, 3],
            label: "Ada".into(),
            unread: 1,
            failed_message: None,
        },
    );

    let labels = clear_visible_state(&mut state, 5);

    assert_eq!(
        labels,
        vec![format!("{}conversation", tray::COMPOSER_PREFIX)]
    );
    assert_eq!(state.generation, 5);
    assert!(state.heads.is_empty());
    assert!(state.session.is_none());
    assert!(state.recent_entries.is_none());
    assert!(state.layout_cache.is_empty());
}

#[test]
fn local_head_resolution_rejects_unknown_conversation() {
    let (_fixture, session, _) = locally_saved_draft_without_sync_unlock();
    assert_eq!(
        resolve_one(&session, ConversationId::new(), &photo_cache())
            .err()
            .unwrap()
            .code,
        "not-found"
    );
}

fn position() -> HeadPosition {
    HeadPosition {
        monitor: None,
        x: 10.0,
        y: 20.0,
    }
}

#[test]
fn same_binding_adoption_preserves_panel_and_authoritative_frame() {
    let frame = HeadFrame {
        x: 1.0,
        y: 2.0,
        width: 56.0,
        height: 56.0,
        work_x: 0.0,
        work_y: 0.0,
        work_width: 1000.0,
        work_height: 800.0,
        scale_factor: 2.0,
    };
    let existing = ActiveHead {
        instance: 1,
        shown: true,
        position: position(),
        frame: Some(frame.clone()),
        generation: 4,
        panel: true,
        name: "Old".into(),
        glyph: HeadGlyph::Person,
        color: [1, 2, 3],
        label: "Old".into(),
        unread: 1,
        failed_message: None,
    };
    let adopted = adopt_active_head(
        Some(&existing),
        position(),
        4,
        2,
        &HeadData {
            id: "conversation".into(),
            name: "New".into(),
            glyph: HeadGlyph::Initials("N".into()),
            color: [4, 5, 6],
            label: "New".into(),
            unread: 2,
            failed_message: None,
        },
    );
    assert!(adopted.panel);
    assert_eq!(adopted.frame.unwrap().x, frame.x);
    assert_eq!(adopted.name, "New");
}

fn refresh_test_inputs<'a>(
    epoch: u64,
    wanted: HashMap<String, (Pin, HeadData)>,
) -> RefreshInputs<'a> {
    RefreshInputs {
        generation: 4,
        pin_epoch: epoch,
        wanted,
        protected: &EMPTY_IDS,
        visible: &EMPTY_IDS,
        collapsing: &EMPTY_IDS,
        viewed: None,
    }
}

static EMPTY_IDS: std::sync::LazyLock<HashSet<String>> = std::sync::LazyLock::new(HashSet::new);

fn refresh_test_wanted() -> HashMap<String, (Pin, HeadData)> {
    let id = "conversation".to_owned();
    HashMap::from([(
        id.clone(),
        (
            Pin {
                conversation_id: id.clone(),
                position: position(),
                acknowledged_failure: None,
            },
            HeadData {
                id,
                name: "Ada".into(),
                color: [1, 2, 3],
                glyph: HeadGlyph::Person,
                label: "Ada".into(),
                unread: 0,
                failed_message: None,
            },
        ),
    )])
}

#[test]
fn refresh_keeps_pending_popout_head_and_its_panel() {
    let mut state = RuntimeState::new(4);
    let mut head = test_head(4, 0);
    head.panel = true;
    head.frame = Some(HeadFrame {
        x: 1.0,
        y: 2.0,
        width: 56.0,
        height: 56.0,
        work_x: 0.0,
        work_y: 0.0,
        work_width: 1000.0,
        work_height: 800.0,
        scale_factor: 2.0,
    });
    state.heads.insert("conversation".into(), head);
    state.begin_pending_popout("conversation", 4);
    let epoch = state.pin_epoch;
    let result = reconcile_refresh_state(&mut state, refresh_test_inputs(epoch, HashMap::new()));
    assert!(matches!(result, RefreshReconcile::Applied { to_hide, .. } if to_hide.is_empty()));
    let head = &state.heads["conversation"];
    assert!(head.panel);
    assert_eq!(head.frame.as_ref().unwrap().x, 1.0);
}

#[test]
fn refresh_requeues_when_pins_changed_after_it_read_them() {
    let mut state = RuntimeState::new(4);
    let epoch = state.pin_epoch;
    let mut head = test_head(4, 0);
    head.panel = true;
    state.heads.insert("conversation".into(), head);
    state.begin_pending_popout("conversation", 4);
    state.bump_pin_epoch();
    state.end_pending_popout("conversation", 4);
    assert!(matches!(
        reconcile_refresh_state(&mut state, refresh_test_inputs(epoch, HashMap::new())),
        RefreshReconcile::StalePinEpoch
    ));
    assert!(state.queued && state.heads["conversation"].panel);
    state.queued = false;
    let epoch = state.pin_epoch;
    let visible = HashSet::from(["conversation".to_owned()]);
    let mut inputs = refresh_test_inputs(epoch, refresh_test_wanted());
    inputs.visible = &visible;
    assert!(matches!(
        reconcile_refresh_state(&mut state, inputs),
        RefreshReconcile::Applied { .. }
    ));
    assert!(state.heads["conversation"].panel);
}

#[test]
fn pending_popouts_are_refcounted_per_generation() {
    let mut state = RuntimeState::new(4);
    state.begin_pending_popout("conversation", 4);
    state.begin_pending_popout("conversation", 4);
    assert!(!state.is_pending_popout("conversation", 5));
    state.end_pending_popout("conversation", 4);
    assert!(state.is_pending_popout("conversation", 4));
    state.end_pending_popout("conversation", 4);
    state.end_pending_popout("conversation", 4);
    assert!(!state.is_pending_popout("conversation", 4));
}

#[test]
fn refresh_after_pin_removal_does_not_resurrect_head() {
    let mut state = RuntimeState::new(4);
    let epoch = state.pin_epoch;
    state.bump_pin_epoch();
    assert!(matches!(
        reconcile_refresh_state(
            &mut state,
            refresh_test_inputs(epoch, refresh_test_wanted())
        ),
        RefreshReconcile::StalePinEpoch
    ));
    assert!(state.queued && !state.heads.contains_key("conversation"));
}

#[test]
fn refresh_prunes_heads_without_pins_when_not_pending() {
    let mut state = RuntimeState::new(4);
    state.heads.insert("conversation".into(), test_head(4, 0));
    let epoch = state.pin_epoch;
    let result = reconcile_refresh_state(&mut state, refresh_test_inputs(epoch, HashMap::new()));
    assert!(
        matches!(result, RefreshReconcile::Applied { to_hide, .. } if to_hide == ["conversation"])
    );
    assert!(!state.heads.contains_key("conversation"));
}

#[test]
fn display_is_skipped_and_refresh_queued_after_pin_change() {
    let mut state = RuntimeState::new(4);
    let mut head = test_head(4, 0);
    head.instance = 7;
    state.heads.insert("conversation".into(), head);
    let epoch = state.pin_epoch;
    state.bump_pin_epoch();
    assert_eq!(
        current_display_flags(&mut state, "conversation", 7, epoch),
        None
    );
    assert!(state.queued);
}

#[test]
fn display_is_skipped_for_removed_or_replaced_head() {
    let mut state = RuntimeState::new(4);
    assert_eq!(
        current_display_flags(&mut state, "conversation", 7, 0),
        None
    );
    let mut head = test_head(4, 0);
    head.instance = 8;
    state.heads.insert("conversation".into(), head);
    assert_eq!(
        current_display_flags(&mut state, "conversation", 7, 0),
        None
    );
    assert_eq!(
        current_display_flags(&mut state, "conversation", 8, 0),
        Some((false, false))
    );
}

#[test]
fn mark_display_shown_ignores_a_replacement_entry() {
    let mut state = RuntimeState::new(4);
    let mut head = test_head(4, 0);
    head.instance = 8;
    state.heads.insert("conversation".into(), head);
    mark_display_shown(&mut state, "conversation", 7);
    assert!(!state.heads["conversation"].shown);
    mark_display_shown(&mut state, "conversation", 8);
    assert!(state.heads["conversation"].shown);
}

#[test]
fn hide_is_skipped_for_a_recreated_head() {
    let mut state = RuntimeState::new(4);
    state.heads.insert("conversation".into(), test_head(4, 0));
    let result = reconcile_refresh_state(&mut state, refresh_test_inputs(0, HashMap::new()));
    assert!(
        matches!(result, RefreshReconcile::Applied { to_hide, .. } if to_hide == ["conversation"])
    );
    assert!(!hide_superseded(&state, "conversation"));
    state.heads.insert("conversation".into(), test_head(4, 0));
    assert!(hide_superseded(&state, "conversation"));
}

#[test]
fn popout_commit_rejects_a_pin_moved_after_it_was_read() {
    let (fixture, _, _) = locally_saved_draft_without_sync_unlock();
    let id = "00000000-0000-0000-0000-000000000001";
    let other = "00000000-0000-0000-0000-000000000002";
    let (_root, pins) = persisted_pin_store(&fixture.binding, id);
    let pin = pins.pins(&fixture.binding).unwrap().pop().unwrap();
    pins.remap(&fixture.binding, id, other).unwrap();
    assert!(pin_at_commit(&pins, &fixture.binding, id, Some(pin.clone()), 0, 1).is_err());
    assert!(pin_at_commit(&pins, &fixture.binding, id, Some(pin), 0, 0)
        .unwrap()
        .is_some());
    assert!(pin_at_commit(&pins, &fixture.binding, other, None, 0, 1)
        .unwrap()
        .is_some());
}

#[test]
fn paired_pin_read_fences_dismissals() {
    let (fixture, _, _) = locally_saved_draft_without_sync_unlock();
    let id = "00000000-0000-0000-0000-000000000001";
    let (_root, pins) = persisted_pin_store(&fixture.binding, id);
    let state_lock = Mutex::new(RuntimeState::new(1));
    read_pins_at_epoch(&state_lock, || {
        assert!(state_lock.try_lock().is_err());
        pins.pins(&fixture.binding)
    })
    .unwrap();
    let (read_epoch, saved) = saved_pins_at_epoch(&state_lock, &pins, &fixture.binding).unwrap();
    change_pins_in(&state_lock, &pins, |pins| pins.remove(&fixture.binding, id)).unwrap();
    let current_epoch = state_lock.lock().unwrap().pin_epoch;
    assert!(pin_at_commit(
        &pins,
        &fixture.binding,
        id,
        saved.into_iter().next(),
        read_epoch,
        current_epoch,
    )
    .is_err());
    let (epoch, saved) = saved_pins_at_epoch(&state_lock, &pins, &fixture.binding).unwrap();
    assert_eq!(epoch, current_epoch);
    assert!(pin_at_commit(
        &pins,
        &fixture.binding,
        id,
        saved.into_iter().next(),
        epoch,
        epoch
    )
    .unwrap()
    .is_none());
}

#[test]
fn reconcile_assigns_fresh_instances_and_keeps_existing_ones() {
    let mut state = RuntimeState::new(4);
    assert!(matches!(
        reconcile_refresh_state(&mut state, refresh_test_inputs(0, refresh_test_wanted())),
        RefreshReconcile::Applied { .. }
    ));
    let instance = state.heads["conversation"].instance;
    assert_ne!(instance, 0);
    assert!(matches!(
        reconcile_refresh_state(&mut state, refresh_test_inputs(0, refresh_test_wanted())),
        RefreshReconcile::Applied { .. }
    ));
    assert_eq!(state.heads["conversation"].instance, instance);
}

#[test]
fn skipped_first_show_keeps_entry_and_panel_for_retry() {
    let mut state = RuntimeState::new(4);
    let epoch = state.pin_epoch;
    let RefreshReconcile::Applied { specs, .. } = reconcile_refresh_state(
        &mut state,
        refresh_test_inputs(epoch, refresh_test_wanted()),
    ) else {
        panic!("expected applied refresh");
    };
    assert_eq!(specs.len(), 1);
    assert!(!specs[0].shown);
    let instance = specs[0].instance;
    state.bump_pin_epoch();
    assert_eq!(
        current_display_flags(&mut state, "conversation", instance, epoch),
        None
    );
    assert!(state.queued);
    state.heads.get_mut("conversation").unwrap().panel = true;
    let epoch = state.pin_epoch;
    let RefreshReconcile::Applied { specs, .. } = reconcile_refresh_state(
        &mut state,
        refresh_test_inputs(epoch, refresh_test_wanted()),
    ) else {
        panic!("expected applied refresh");
    };
    assert_eq!(specs.len(), 1);
    assert!(!specs[0].shown);
    assert_eq!(specs[0].instance, instance);
    assert!(state.heads["conversation"].panel);
    mark_display_shown(&mut state, "conversation", instance);
    assert!(state.heads["conversation"].shown);
    let RefreshReconcile::Applied { specs, .. } = reconcile_refresh_state(
        &mut state,
        refresh_test_inputs(epoch, refresh_test_wanted()),
    ) else {
        panic!("expected applied refresh");
    };
    assert!(specs.is_empty());
}

#[test]
fn pin_move_waits_for_an_opening_panel() {
    let (fixture, _, _) = locally_saved_draft_without_sync_unlock();
    let from = "00000000-0000-0000-0000-000000000001";
    let to = "00000000-0000-0000-0000-000000000002";
    let (_root, pins) = persisted_pin_store(&fixture.binding, from);
    let mut state = RuntimeState::new(4);
    state.begin_pending_popout(from, 4);
    assert!(!remap_pin_unless_opening(&mut state, &pins, &fixture.binding, from, to, 4).unwrap());
    assert_eq!(pin_ids(&pins, &fixture.binding), vec![from]);
    assert_eq!(state.pin_epoch, 0);
    assert!(state.deferred_refresh);
    assert!(finish_pending_popout(&mut state, from, 4));
    assert!(!state.deferred_refresh);
    assert!(remap_pin_unless_opening(&mut state, &pins, &fixture.binding, from, to, 4).unwrap());
    assert_eq!(pin_ids(&pins, &fixture.binding), vec![to]);
    assert_eq!(state.pin_epoch, 1);
}

#[test]
fn stale_pin_prune_skips_opening_panel_and_advances_epoch() {
    let (fixture, _, _) = locally_saved_draft_without_sync_unlock();
    let a = "00000000-0000-0000-0000-000000000001";
    let b = "00000000-0000-0000-0000-000000000002";
    let (_root, pins) = persisted_pin_store(&fixture.binding, a);
    let pin_b = Pin {
        conversation_id: b.into(),
        position: position(),
        acknowledged_failure: None,
    };
    pins.upsert(&fixture.binding, pin_b.clone()).unwrap();
    let mut state = RuntimeState::new(4);
    state.begin_pending_popout(a, 4);
    prune_stale_pins(
        &mut state,
        &pins,
        &fixture.binding,
        &[a.into(), b.into()],
        4,
    )
    .unwrap();
    assert_eq!(pin_ids(&pins, &fixture.binding), vec![a]);
    assert!(state.deferred_refresh);
    assert_eq!(state.pin_epoch, 1);
    assert!(pin_at_commit(&pins, &fixture.binding, b, Some(pin_b), 0, state.pin_epoch).is_err());
}

fn typing_at(base: Instant, millis: u64) -> Instant {
    base + Duration::from_millis(millis)
}

fn test_head(generation: u64, unread: u64) -> ActiveHead {
    ActiveHead {
        instance: 1,
        shown: false,
        position: position(),
        frame: None,
        generation,
        panel: false,
        name: "Ada".into(),
        glyph: HeadGlyph::Person,
        color: [1, 2, 3],
        label: "Ada".into(),
        unread,
        failed_message: None,
    }
}

#[test]
fn typing_hide_delay_honors_minimum_visible_and_linger() {
    let base = Instant::now();
    // A 100 ms blip is held to the 600 ms minimum, then nothing more.
    assert_eq!(
        typing_hide_delay(base, typing_at(base, 100), typing_at(base, 100)),
        Duration::from_millis(500)
    );
    // A long burst only lingers 300 ms after the stop.
    assert_eq!(
        typing_hide_delay(base, typing_at(base, 5_000), typing_at(base, 5_000)),
        Duration::from_millis(300)
    );
    // Once both windows have passed the delay is zero.
    assert_eq!(
        typing_hide_delay(base, typing_at(base, 100), typing_at(base, 900)),
        Duration::ZERO
    );
}

#[test]
fn typing_show_stop_expire_removes_entry() {
    let base = Instant::now();
    let mut map = TypingDisplays::default();
    assert_eq!(
        map.apply_raw("conversation", true, base),
        TypingTransition::Shown
    );
    let TypingTransition::HideAfter { delay, epoch } =
        map.apply_raw("conversation", false, typing_at(base, 2_000))
    else {
        panic!("raw false after a shown pill must schedule a hide");
    };
    assert_eq!(delay, TYPING_LINGER);
    assert!(!map.expire("conversation", epoch, typing_at(base, 2_299)));
    assert!(map.expire("conversation", epoch, typing_at(base, 2_300)));
    assert!(map.entries.is_empty());
}

#[test]
fn stop_delays_for_a_blip_and_for_a_stop_at_the_minimum_visible_time() {
    let base = Instant::now();
    let mut map = TypingDisplays::default();
    map.apply_raw("blip", true, base);
    assert!(matches!(
        map.apply_raw("blip", false, typing_at(base, 100)),
        TypingTransition::HideAfter { delay, .. } if delay == Duration::from_millis(500)
    ));
    map.apply_raw("exact", true, base);
    assert!(matches!(
        map.apply_raw("exact", false, typing_at(base, 600)),
        TypingTransition::HideAfter { delay, .. } if delay == Duration::from_millis(300)
    ));
}

#[test]
fn typing_resume_during_linger_cancels_the_pending_hide() {
    let base = Instant::now();
    let mut map = TypingDisplays::default();
    map.apply_raw("conversation", true, base);
    let TypingTransition::HideAfter { epoch: stale, .. } =
        map.apply_raw("conversation", false, typing_at(base, 2_000))
    else {
        panic!("expected a hide");
    };
    assert_eq!(
        map.apply_raw("conversation", true, typing_at(base, 2_100)),
        TypingTransition::Unchanged
    );
    // The old timer fires after the original linger but is a no-op: raw is true again.
    assert!(!map.expire("conversation", stale, typing_at(base, 2_400)));
    assert!(map.displayed("conversation"));
    // A later stop schedules a fresh hide with a new epoch that does expire.
    let TypingTransition::HideAfter { epoch, .. } =
        map.apply_raw("conversation", false, typing_at(base, 3_000))
    else {
        panic!("expected a second hide");
    };
    assert_ne!(epoch, stale);
    assert!(!map.expire("conversation", stale, typing_at(base, 3_300)));
    assert!(map.expire("conversation", epoch, typing_at(base, 3_300)));
}

#[test]
fn stale_epoch_never_matches_a_newer_entry() {
    let base = Instant::now();
    let mut map = TypingDisplays::default();
    map.apply_raw("conversation", true, base);
    let TypingTransition::HideAfter { epoch: first, .. } =
        map.apply_raw("conversation", false, typing_at(base, 1_000))
    else {
        panic!("expected a hide");
    };
    // The entry goes away through an unread change, then a new one starts and stops.
    assert!(map.end_linger_on_unread_change("conversation", 1, 2));
    map.apply_raw("conversation", true, typing_at(base, 5_000));
    let TypingTransition::HideAfter { epoch: second, .. } =
        map.apply_raw("conversation", false, typing_at(base, 6_000))
    else {
        panic!("expected a hide");
    };
    assert_ne!(first, second);
    // Even once the newer entry is due, the first timer cannot expire it.
    assert!(!map.expire("conversation", first, typing_at(base, 9_000)));
    assert!(map.displayed("conversation"));
    assert!(map.expire("conversation", second, typing_at(base, 9_000)));
}

#[test]
fn expire_is_a_no_op_while_raw_is_true_or_epoch_is_wrong() {
    let base = Instant::now();
    let mut map = TypingDisplays::default();
    map.apply_raw("conversation", true, base);
    assert!(!map.expire("conversation", 0, typing_at(base, 10_000)));
    let TypingTransition::HideAfter { epoch, .. } =
        map.apply_raw("conversation", false, typing_at(base, 10_000))
    else {
        panic!("expected a hide");
    };
    assert!(!map.expire("conversation", epoch + 1, typing_at(base, 20_000)));
    assert!(map.displayed("conversation"));
    assert!(!map.expire("missing", epoch, typing_at(base, 20_000)));
}

#[test]
fn entry_without_head_shows_in_the_spec_a_later_refresh_or_popout_builds() {
    let base = Instant::now();
    let mut typing = TypingDisplays::default();
    assert_eq!(
        typing.apply_raw("conversation", true, base),
        TypingTransition::Shown
    );
    // refresh and popout both build their spec through head_spec, from the head they insert.
    let head = test_head(4, 0);
    assert!(head_spec(&typing, &SendFailures::default(), "conversation", &head).typing);
    assert!(!head_spec(&typing, &SendFailures::default(), "other", &head).typing);
}

#[test]
fn unread_change_during_linger_ends_it_and_the_spec_carries_the_new_count() {
    let base = Instant::now();
    let mut map = TypingDisplays::default();
    map.apply_raw("conversation", true, base);
    // Raw true: an unread change keeps the pill.
    assert!(!map.end_linger_on_unread_change("conversation", 1, 2));
    assert!(map.displayed("conversation"));
    map.apply_raw("conversation", false, typing_at(base, 1_000));
    // Same unread during the linger keeps it until the timer runs out.
    assert!(!map.end_linger_on_unread_change("conversation", 2, 2));
    assert!(map.displayed("conversation"));
    // A changed unread during the linger ends it at once, and the spec for that update
    // carries typing = false with the new count.
    assert!(map.end_linger_on_unread_change("conversation", 2, 3));
    assert!(map.entries.is_empty());
    let updated = test_head(4, 3);
    let spec = head_spec(&map, &SendFailures::default(), "conversation", &updated);
    assert!(!spec.typing);
    assert_eq!(spec.unread, 3);
    assert!(!map.end_linger_on_unread_change("conversation", 3, 4));
}

#[test]
fn locked_app_hides_typing_and_nothing_reappears_after_unlock() {
    let base = Instant::now();
    let mut map = TypingDisplays::default();
    map.apply_raw("conversation", true, base);
    // Locking removes the shown pill: the caller must push a native clear for it.
    assert_eq!(
        map.apply_report(true, "conversation", true, typing_at(base, 100)),
        TypingTransition::Hidden
    );
    assert!(map.entries.is_empty());
    // Typing reported while locked creates nothing, and a second locked report is quiet.
    assert_eq!(
        map.apply_report(true, "other", true, typing_at(base, 200)),
        TypingTransition::Unchanged
    );
    assert!(!map.displayed("other"));
    // After unlock a stale stop does not show anything, and only fresh raw true does.
    assert_eq!(
        map.apply_report(false, "conversation", false, typing_at(base, 300)),
        TypingTransition::Unchanged
    );
    assert!(map.entries.is_empty());
    assert_eq!(
        map.apply_report(false, "conversation", true, typing_at(base, 400)),
        TypingTransition::Shown
    );
}

#[test]
fn session_replacement_drops_pending_typing_and_returns_the_pills_to_clear() {
    let base = Instant::now();
    let mut map = TypingDisplays::default();
    map.apply_raw("linger", true, base);
    let TypingTransition::HideAfter { epoch, .. } =
        map.apply_raw("linger", false, typing_at(base, 1_000))
    else {
        panic!("expected a hide");
    };
    map.apply_raw("live", true, base);
    // A session change with the same binding keeps the entries (the same-session case).
    assert!(map.reset_for_replacement(false).is_empty());
    assert!(map.displayed("linger") && map.displayed("live"));
    // A replaced session drops them and reports the conversations whose pill was showing.
    let mut cleared = map.reset_for_replacement(true);
    cleared.sort();
    assert_eq!(cleared, vec!["linger".to_owned(), "live".to_owned()]);
    assert!(map.entries.is_empty());
    // The old session's linger timer is now a no-op, and the new session starts fresh.
    assert!(!map.expire("linger", epoch, typing_at(base, 2_000)));
    assert_eq!(
        map.apply_raw("linger", false, typing_at(base, 2_000)),
        TypingTransition::Unchanged
    );
    assert_eq!(
        map.apply_raw("live", true, typing_at(base, 2_000)),
        TypingTransition::Shown
    );
}

#[test]
fn head_removed_during_linger_expires_normally_without_a_head() {
    let (fixture, session, _) = locally_saved_draft_without_sync_unlock();
    let mut state = RuntimeState::new(4);
    state.binding = Some(fixture.binding);
    state.session = Some(session);
    state.heads.insert("conversation".into(), test_head(4, 0));
    let base = Instant::now();
    state.typing.apply_raw("conversation", true, base);
    let TypingTransition::HideAfter { delay, epoch } =
        state
            .typing
            .apply_raw("conversation", false, typing_at(base, 1_000))
    else {
        panic!("expected a hide");
    };
    assert_eq!(delay, TYPING_LINGER);
    state.heads.remove("conversation");
    // The timer still expires the entry on schedule; with no head the caller pushes nothing.
    assert!(state
        .typing
        .expire("conversation", epoch, typing_at(base, 1_300)));
    assert!(!state.typing.displayed("conversation"));
    assert!(!state.heads.contains_key("conversation"));
}

#[test]
fn clear_visible_state_empties_typing_entries() {
    let (fixture, session, _) = locally_saved_draft_without_sync_unlock();
    let mut state = visible_runtime_state(fixture.binding, session, "conversation", 4);
    state.typing.apply_raw("conversation", true, Instant::now());
    state.typing.apply_raw("other", true, Instant::now());
    clear_visible_state(&mut state, 5);
    assert!(state.heads.is_empty());
    assert!(state.typing.entries.is_empty());
}

#[test]
fn failed_collapse_keeps_panel_but_failed_expansion_clears_it() {
    let error = || BridgeError::new("window", "failed");
    assert!(!expansion_failed(&Ok(Some(ActivationUi::Collapse(Err(
        error()
    ))))));
    assert!(expansion_failed(&Ok(Some(ActivationUi::Expand(Err(
        error()
    ))))));
}

#[test]
fn pin_limit_counts_both_persisted_and_active_heads() {
    assert!(pin_limit_reached(MAX_HEADS, 1, false));
    assert!(pin_limit_reached(1, MAX_HEADS, false));
    assert!(!pin_limit_reached(MAX_HEADS, MAX_HEADS, true));
}

#[test]
fn restored_layout_cache_rejects_stale_generations_bindings_and_writes() {
    let root = tempfile::tempdir().unwrap();
    let binding = Binding {
        origin: "https://example.test".into(),
        vault_id: "vault".into(),
        device_id: "device".into(),
    };
    let id = uuid::Uuid::new_v4().to_string();
    let store = HeadLayoutStore::new(root.path());
    let saved = store
        .save_panel(
            &binding,
            &id,
            position(),
            PanelLayout {
                monitor: None,
                width: 620.0,
                height: 500.0,
                offset_x: -20.0,
                offset_y: 64.0,
            },
        )
        .unwrap();
    drop(store);
    let restored = HeadLayoutStore::new(root.path())
        .layout(&binding, &id)
        .unwrap();
    let mut state = RuntimeState::new(1);
    state.binding = Some(binding.clone());
    cache_layout(&mut state, &binding, 1, &id, restored);
    let mut old = saved;
    old.updated -= 1;
    old.panel.as_mut().unwrap().width = 340.0;
    cache_layout(&mut state, &binding, 1, &id, Some(old.clone()));
    cache_layout(&mut state, &binding, 1, &id, None);
    assert_eq!(
        state.layout_cache[&id]
            .as_ref()
            .unwrap()
            .panel
            .as_ref()
            .unwrap()
            .width,
        620.0
    );
    state.layout_cache.clear();
    state.generation = 2;
    cache_layout(&mut state, &binding, 1, &id, Some(old.clone()));
    assert!(state.layout_cache.is_empty());
    let other = Binding {
        device_id: "other".into(),
        ..binding
    };
    cache_layout(&mut state, &other, 2, &id, Some(old));
    assert!(state.layout_cache.is_empty());
}

#[test]
fn resolve_one_matches_resolve_heads_for_carrier_and_draft_conversations() {
    use crate::tests::{fixture_at, input, open, PHRASE};
    use peppy_client_core::IncomingSms;

    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();

    let conv_incoming = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+14155553001".into(),
            body: "incoming".into(),
            provider_message_id: Some("p-head-1".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    session
        .save_draft(&input(
            "",
            &conv_incoming.to_string(),
            "reply draft",
            &[],
            "0",
        ))
        .unwrap();

    let draft_only = session
        .save_draft(&input("", "", "new draft", &["+14155553002"], "0"))
        .unwrap();
    let draft_conv: ConversationId = draft_only.conversation_id.parse().unwrap();

    let wanted: HashSet<String> = [conv_incoming.to_string(), draft_conv.to_string()]
        .into_iter()
        .collect();
    let batch = resolve_heads(&session, &wanted, &photo_cache())
        .unwrap()
        .unwrap();
    assert_eq!(batch.len(), 2);

    for target in [conv_incoming, draft_conv] {
        let single = resolve_one(&session, target, &photo_cache()).unwrap();
        let expected = batch
            .iter()
            .find(|item| item.id == target.to_string())
            .unwrap();
        assert_eq!(single.id, expected.id);
        assert_eq!(single.name, expected.name);
        assert_eq!(single.color, expected.color);
        assert_eq!(single.label, expected.label);
        assert_eq!(single.unread, expected.unread);
        assert_eq!(single.failed_message, expected.failed_message);
    }
}

#[test]
fn change_pins_holds_state_lock_and_increments_pin_epoch_monotonically_by_one() {
    let root = tempfile::tempdir().unwrap();
    let pins = PinStore::new(root.path());
    let state_lock = Mutex::new(RuntimeState::new(1));
    let binding = Binding {
        origin: "https://example.test".into(),
        vault_id: "vault".into(),
        device_id: "device".into(),
    };
    let id = "00000000-0000-0000-0000-000000000001";
    let pin = Pin {
        conversation_id: id.into(),
        position: position(),
        acknowledged_failure: None,
    };

    assert_eq!(state_lock.lock().unwrap().pin_epoch, 0);

    change_pins_in(&state_lock, &pins, |store| {
        assert!(
            state_lock.try_lock().is_err(),
            "rt.state lock must remain held across PinStore mutation"
        );
        store.upsert(&binding, pin.clone())
    })
    .unwrap();
    assert_eq!(state_lock.lock().unwrap().pin_epoch, 1);

    let removed = change_pins_in(&state_lock, &pins, |store| {
        assert!(
            state_lock.try_lock().is_err(),
            "rt.state lock must remain held across PinStore removal"
        );
        store.remove(&binding, id)
    })
    .unwrap();
    assert!(removed.is_some());
    assert_eq!(state_lock.lock().unwrap().pin_epoch, 2);

    let err = change_pins_in::<()>(&state_lock, &pins, |_| {
        assert!(state_lock.try_lock().is_err());
        Err("simulated io error".into())
    })
    .unwrap_err();
    assert_eq!(err.code, "heads");
    assert_eq!(state_lock.lock().unwrap().pin_epoch, 3);
}
