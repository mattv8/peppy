package dev.peppy.mobile.diagnostics

import dev.peppy.mobile.BuildConfig
import java.io.File
import java.util.concurrent.atomic.AtomicLong
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowLog

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class GoogleMessagesLinkDiagnosticsTest {
    @Test fun `receive and index diagnostic codes are appended`() {
        val pairs = listOf(
            "receive" to "live_dropped_conversation_missing", "receive" to "live_dropped_unsupported_type",
            "receive" to "live_dropped_verification_unavailable", "receive" to "live_dropped_index_incomplete",
            "receive" to "live_dropped_pending_events", "conversation_scan" to "identified",
            "conversation_scan" to "unidentified", "sweep" to "owned_indexed", "sweep" to "owned_unindexed",
            "bootstrap" to "no_candidates", "bootstrap" to "stopped", "bootstrap" to "all_owned",
            "receive" to "live_dropped_conversation_id_empty",
        )
        assertEquals((406L..418L).toList(), pairs.map { GoogleMessagesLinkDiagnosticReason.codes[it] })
        val values = GoogleMessagesLinkDiagnosticReason.codes.values
        assertEquals(values.size, values.toSet().size)
    }

    @Test fun `group member change diagnostic codes are appended in attempt order`() {
        val pairs = listOf(
            "pending_failed", "begin_failed", "refused", "owner_not_current", "prepare_failed", "prepare_busy",
            "prepare_members_changed", "prepare_already_member", "prepare_not_member", "prepare_refused", "owner_changed",
            "commit_failed", "done", "commit_not_done", "commit_rejected", "commit_expired", "outcome_unknown",
            "attempt_failed", "record_failed", "refresh_marker_failed", "release_failed", "fences_released", "capability_failed",
            "commit_not_entered",
        ).map { "group_member" to it }
        assertEquals((419L..442L).toList(), pairs.map { GoogleMessagesLinkDiagnosticReason.codes[it] })
    }

    @Test fun `group name change diagnostic codes are appended in attempt order`() {
        val pairs = listOf(
            "pending_failed", "begin_failed", "refused", "owner_not_current", "prepare_failed", "prepare_busy",
            "prepare_refused", "owner_changed", "commit_failed", "done", "commit_rejected", "commit_expired",
            "outcome_unknown", "attempt_failed", "record_failed", "settle_failed", "capability_failed", "commit_not_entered",
        ).map { "group_name" to it }
        assertEquals((443L..460L).toList(), pairs.map { GoogleMessagesLinkDiagnosticReason.codes[it] })
    }

    @Test fun `rcs read diagnostic codes are pinned and leave 461 to 463 unused`() {
        val pairs = listOf(
            "marked", "already_read", "not_latest", "not_latest_from_me", "busy", "unavailable",
            "rejected", "outcome_unknown", "dropped", "markers", "markers_taken", "markers_applied",
        ).map { "read" to it }
        assertEquals((466L..477L).toList(), pairs.map { GoogleMessagesLinkDiagnosticReason.codes[it] })
        assertFalse(GoogleMessagesLinkDiagnosticReason.codes.values.any { it in 461L..463L })
        val values = GoogleMessagesLinkDiagnosticReason.codes.values
        assertEquals(values.size, values.toSet().size)
    }

    @Test fun `group carrier route diagnostic codes are appended`() {
        val pairs = listOf(
            "group_send" to "carrier_route",
            "send_pending" to "group_unproven",
            "group_send" to "carrier_route_budget",
        )
        assertEquals((403L..405L).toList(), pairs.map { GoogleMessagesLinkDiagnosticReason.codes[it] })
    }

    @Test fun missingIdAndUnidentifiedDiagnosticsAppendStableCodes() {
        val pairs = listOf(
            "conversation_refresh" to "missing_id_empty_proto",
            "conversation_refresh" to "missing_id_sms",
            "conversation_refresh" to "missing_id_inactive",
            "conversation_refresh" to "missing_id_non_phone",
            "conversation_refresh" to "missing_id_unknown_sender",
            "conversation_refresh" to "missing_id_group_id_present",
            "conversation_refresh" to "missing_id_active_rcs",
            "target" to "unidentified_record",
            "target" to "unidentified_match",
        )
        assertEquals((372L..380L).toList(), pairs.map { GoogleMessagesLinkDiagnosticReason.codes[it] })
        val values = GoogleMessagesLinkDiagnosticReason.codes.values
        assertEquals(values.size, values.toSet().size)
    }
    @Test fun `target and readiness diagnostics retain assigned codes`() {
        val pairs = listOf(
            "target" to "route_unavailable", "target" to "snapshot_malformed",
            "target" to "snapshot_binding", "target" to "region_unavailable",
            "target" to "recipient_invalid", "target" to "recipient_not_indexed",
            "target" to "record_invalid", "target" to "record_unknown",
            "target" to "record_target_capable_unknown", "target" to "ambiguous",
            "target" to "unsupported_short_code", "target" to "unsupported_own_number",
            "target_record" to "facts_inconsistent", "target_record" to "go_unknown",
            "target_record" to "type_unknown", "target_record" to "status_unknown",
            "target_record" to "self_unconfirmed", "target_record" to "peer_count_mismatch",
            "target_record" to "eligible_not_phone", "target" to "go_refused",
            "target" to "classifier_failed", "readiness" to "retry_timer",
            "index" to "absence_blocked", "index" to "absence_clear",
        )
        pairs.forEachIndexed { index, pair ->
            assertEquals(342L + index, GoogleMessagesLinkDiagnosticReason.codes[pair])
        }
        val values = GoogleMessagesLinkDiagnosticReason.codes.values
        assertEquals(values.size, values.toSet().size)
    }

    @Test fun `typing diagnostic reasons retain their assigned codes`() {
        val pairs = listOf(
            "typing" to "projection_ignored", "typing" to "conversation_unknown",
            "typing" to "burst_started", "typing" to "burst_stopped",
            "typing" to "indicators_off", "typing" to "indicators_on",
            "typing" to "inbound_fenced", "typing" to "inbound_no_sink",
            "typing" to "inbound_no_client", "typing" to "inbound_malformed",
            "typing" to "inbound_not_owned", "typing" to "inbound_seal_refused",
            "typing" to "inbound_seal_failed", "typing" to "inbound_not_current",
            "live" to "send_refused", "typing" to "enable_no_client",
            "typing" to "enable_failed", "typing" to "enable_sharing_failed",
            "typing" to "handshake", "typing" to "open_failed",
            "typing" to "reply_not_current", "typing" to "refused_unavailable",
            "typing" to "refused_stale", "typing" to "refused_expired",
            "typing" to "refused_failed", "typing" to "refused_invalid",
            "typing" to "refused_conversation", "live" to "restart_after_fuse",
            "typing" to "enable_retry",
        )
        pairs.forEachIndexed { index, pair ->
            assertEquals((307 + index).toLong(), GoogleMessagesLinkDiagnosticReason.codes[pair])
        }
        assertEquals(336L, GoogleMessagesLinkDiagnosticReason.codes["typing" to "frame_ignored"])
        assertEquals(337L, GoogleMessagesLinkDiagnosticReason.codes["typing" to "outcome_not_current"])
        assertEquals(338L, GoogleMessagesLinkDiagnosticReason.codes["typing" to "replayed"])
    }

    private val stablePairs = listOf(
        "link" to "pair_ok", "link" to "pair_failed", "link" to "pair_no_phone", "link" to "cookie_refused",
        "link" to "pair_multiple_phones", "link" to "pair_wrong_emoji", "link" to "pair_cancelled",
        "link" to "pair_timeout", "link" to "account_mismatch", "link" to "relink_needed",
        "link" to "relink_ok", "link" to "relink_failed", "link" to "signed_out",
        "link" to "unlinked", "link" to "unlink_remote_failed", "link" to "persist_failed",
        "link" to "reset_local", "link" to "event_overflow", "link" to "stale_webview_wiped",
        "link" to "stale_webview_wipe_failed", "link" to "signin_cancelled", "link" to "signin_blocked",
        "link" to "signin_incomplete", "link" to "pair_declined",
        "conn" to "ready", "conn" to "temporary_error", "conn" to "recovered",
        "conn" to "phone_not_responding", "conn" to "phone_responding", "conn" to "no_data",
        "browser" to "active", "browser" to "inactive", "session" to "active_session_set",
        "health" to "ok", "health" to "failed", "conversation" to "updated", "link" to "rcs_cutover_ambiguous",
        "link" to "rcs_eligibility_failed", "link" to "rcs_cutover_sweep_failed", "link" to "rcs_receive_sweep_failed", "link" to "rcs_callback_failed", "link" to "rcs_bootstrap_failed", "link" to "explicit_unlink_completion_failed",
        "link" to "rcs_recovery_aborted", "link" to "rcs_recovery_incomplete", "link" to "rcs_drain_evicted", "link" to "rcs_sweep_skipped_idle",
			"index" to "stale",
            "live" to "auth_refused", "live" to "protocol_fatal", "live" to "reconnect_scheduled",
            "live" to "enabled", "live" to "disabled",
            "typing" to "enabled", "typing" to "disabled", "typing" to "inbound_sealed",
            "typing" to "outbound_effect", "typing" to "suppressed", "typing" to "dropped_stale",
        "create" to "begin_failed", "create" to "commit_failed", "create" to "link_unavailable",
        "create" to "unknown", "create" to "not_rcs",
        "reconcile" to "snapshot_unavailable", "reconcile" to "ingest_failed", "reconcile" to "after_create_failed",
        "group_send" to "submitted", "group_send" to "members_changed", "group_send" to "outcome_unknown",
        "group_send" to "refused", "group_send" to "route_not_current", "group_send" to "target_refused",
        "group_send" to "proof_refused", "group_send" to "begin_refused", "group_send" to "commit_rejected",
        "group_send" to "lease_refused", "create" to "settle_failed",
        "direct_send" to "submitted", "direct_send" to "carrier_only", "direct_send" to "route_not_current",
        "direct_send" to "target_refused", "direct_send" to "proof_refused", "direct_send" to "begin_refused",
        "direct_send" to "commit_rejected", "direct_send" to "outcome_unknown", "direct_send" to "refused",
        "direct_send" to "proof_window_missed",
        "direct_send" to "route_unavailable", "direct_send" to "owner_not_current",
        "direct_send" to "prepare_invalid", "direct_send" to "lease_refused",
        "direct_send" to "target_mapping_refused", "direct_send" to "facts_refused",
        "direct_send" to "route_recheck_refused", "direct_send" to "prepare_failed",
        "direct_send" to "target_binding_failed", "direct_send" to "facts_failed",
        "direct_send" to "group_context_failed", "direct_send" to "lease_failed",
        "direct_send" to "context_failed", "direct_send" to "route_binding_failed",
        "direct_send" to "classification_failed", "direct_send" to "mapping_failed",
        "direct_send" to "route_recheck_failed",
        "group_send" to "group_not_proved", "group_send" to "prepare_invalid",
        "group_send" to "facts_refused", "group_send" to "route_recheck_refused",
        "group_send" to "prepare_failed", "group_send" to "target_binding_failed",
        "group_send" to "facts_failed", "group_send" to "lease_failed",
        "group_send" to "context_failed", "group_send" to "route_binding_failed",
        "group_send" to "classification_failed", "group_send" to "mapping_failed",
        "group_send" to "route_recheck_failed",
        "native_prepare" to "invalid_request", "native_prepare" to "busy",
        "native_prepare" to "link_unavailable", "native_prepare" to "send_unverified",
        "native_prepare" to "run_stale", "native_prepare" to "index_incomplete",
        "native_prepare" to "index_generation", "native_prepare" to "index_epoch",
        "native_prepare" to "pending_events", "native_prepare" to "settings_missing",
        "native_prepare" to "settings_stale", "native_prepare" to "run_evidence_invalid",
        "native_prepare" to "pairing_evidence_invalid", "native_prepare" to "sim_unavailable",
        "native_prepare" to "candidate_too_large", "native_prepare" to "result_too_large",
        "native_prepare" to "prepared",
        "prepare_reply" to "busy", "prepare_reply" to "invalid_request",
        "prepare_reply" to "rejected", "prepare_reply" to "members_changed",
        "prepare_reply" to "prepared", "prepare_reply" to "decode_failed",
        "prepare_reply" to "bridge_failed",
        "readiness" to "requested", "readiness" to "bootstrap_unavailable",
        "readiness" to "refresh_ok", "readiness" to "refresh_pending",
        "readiness" to "refresh_other", "readiness" to "lifecycle_refused",
        "conversation_refresh" to "verification_unavailable", "conversation_refresh" to "runtime_unavailable",
        "conversation_refresh" to "pending_events", "conversation_refresh" to "rpc_inbox",
        "conversation_refresh" to "rpc_archive", "conversation_refresh" to "rpc_spam",
        "conversation_refresh" to "missing_id", "conversation_refresh" to "conflicting_duplicate",
        "conversation_refresh" to "cursor_invalid", "conversation_refresh" to "cursor_repeated",
        "conversation_refresh" to "page_limit", "conversation_refresh" to "item_limit",
        "conversation_refresh" to "publication_stale", "conversation_refresh" to "refreshed",
        "conversation_refresh" to "cancelled",
        "link_lifecycle" to "database_failed", "link_lifecycle" to "keys_unavailable",
        "link_lifecycle" to "invalid_request", "link_lifecycle" to "other_failed",
        "conversation_scan" to "inbox_start", "conversation_scan" to "archive_start", "conversation_scan" to "spam_start",
        "conversation_scan" to "inbox_ok", "conversation_scan" to "archive_ok", "conversation_scan" to "spam_ok",
        "conversation_scan" to "inbox_error", "conversation_scan" to "archive_error", "conversation_scan" to "spam_error",
        "conversation_rpc" to "list_annotation", "conversation_rpc" to "list_normal",
        "conversation_rpc" to "list_http_accepted", "conversation_rpc" to "list_http_failed",
        "conversation_rpc" to "list_unencrypted_ignored", "conversation_rpc" to "list_waiter_matched",
        "conversation_rpc" to "list_waiter_unmatched", "conversation_rpc" to "list_session_missing",
        "conversation_rpc" to "rpc_decrypt_failed",
        "bootstrap" to "snapshot_unavailable", "bootstrap" to "lifecycle_failed", "bootstrap" to "owned_failed",
        "bootstrap" to "resolve_failed", "bootstrap" to "unresolved", "bootstrap" to "tuple_failed",
        "bootstrap" to "revision_failed", "bootstrap" to "route_unavailable", "bootstrap" to "observe_failed",
        "bootstrap" to "verify_failed", "bootstrap" to "not_mapped", "bootstrap" to "claim_failed",
        "bootstrap" to "not_claimed", "session" to "refresh_requested",
        "send_work" to "wake", "send_work" to "busy", "send_work" to "candidates",
        "send_work" to "no_candidates", "send_work" to "pending_without_candidates",
        "send_work" to "lease_unavailable",
        "send_pending" to "attachments", "send_pending" to "not_sms", "send_pending" to "recipients",
        "send_pending" to "single_sms_text",
        "mapping_refusal" to "stale_observation",
        "mapping_refusal" to "google_conversation_ambiguous",
        "mapping_refusal" to "link_unavailable",
        "mapping_refusal" to "ineligible_conversation",
        "mapping_refusal" to "invalid_identity",
        "mapping_refusal" to "participant_ambiguous",
        "mapping_refusal" to "self_chat_mismatch",
        "mapping_refusal" to "peppy_conversation_missing",
        "mapping_refusal" to "peppy_conversation_ambiguous",
        "mapping_refusal" to "mapping_conflict",
        "mapping_refusal" to "nonmonotonic_revision",
        "mapping_refusal" to "retired_context",
        "mapping_refusal" to "peppy_conversation_uncertain",
        "mapping_refusal" to "self_chat_unsupported",
        "mapping_refusal" to "recipient_mismatch",
        "provider_route" to "alert", "provider_route" to "left_to_link", "provider_route" to "pre_proof",
        "provider_route" to "guard_band", "provider_route" to "not_link_owned",
        "provider_route" to "deferred", "provider_route" to "link_late", "provider_route" to "unidentified",
        "provider_route" to "media",
        "bootstrap" to "unresolved_missing", "bootstrap" to "unresolved_ambiguous",
        "bootstrap" to "unresolved_uncertain", "bootstrap" to "unresolved_invalid_identity",
        "bootstrap" to "unresolved_mapped_elsewhere", "bootstrap" to "claimed",
        "bootstrap_refusal" to "stale_observation", "bootstrap_refusal" to "google_conversation_ambiguous",
        "bootstrap_refusal" to "link_unavailable", "bootstrap_refusal" to "ineligible_conversation",
        "bootstrap_refusal" to "invalid_identity", "bootstrap_refusal" to "participant_ambiguous",
        "bootstrap_refusal" to "self_chat_mismatch", "bootstrap_refusal" to "peppy_conversation_missing",
        "bootstrap_refusal" to "peppy_conversation_ambiguous", "bootstrap_refusal" to "mapping_conflict",
        "bootstrap_refusal" to "nonmonotonic_revision", "bootstrap_refusal" to "retired_context",
        "bootstrap_refusal" to "peppy_conversation_uncertain", "bootstrap_refusal" to "self_chat_unsupported",
        "bootstrap_refusal" to "recipient_mismatch",
        "recovery" to "stale_signal_skipped", "recovery_abort" to "signal_invalidated",
        "recovery_abort" to "context_missing", "recovery_abort" to "cancelled",
        "recovery_abort" to "ingest_refused", "recovery_abort" to "signal_failed",
        "recovery_abort" to "progress_failed", "recovery_abort" to "context_reload_missing",
        "recovery_abort" to "finish_failed", "recovery_abort" to "clear_hint_failed",
        "recovery" to "live_switch_invalidated",
        "recovery_signal_age" to "absent", "recovery_signal_age" to "future",
        "recovery_signal_age" to "under_2m", "recovery_signal_age" to "under_15m",
        "recovery_signal_age" to "under_1h", "recovery_signal_age" to "under_24h",
        "recovery_signal_age" to "older", "recovery_skipped_age" to "absent",
        "recovery_skipped_age" to "future", "recovery_skipped_age" to "under_2m",
        "recovery_skipped_age" to "under_15m", "recovery_skipped_age" to "under_1h",
        "recovery_skipped_age" to "under_24h", "recovery_skipped_age" to "older",
        "typing" to "outbound_not_owned", "typing" to "outbound_refused",
        "conversation_refresh" to "probe_adopted", "conversation_refresh" to "probe_missed",
        "recovery_incomplete" to "page_cap", "recovery_incomplete" to "page_failed",
        "recovery_incomplete" to "cursor_invalid",
    )

    @Test fun everyPairRecordsOnlyItsStableNumericReason() {
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { error("CPU unused") }, records::add) {
            stablePairs.forEach { (kind, code) -> recordGoogleMessagesLinkEvent(kind, code, Long.MAX_VALUE) }
        }
        assertEquals(286, records.size)
        records.forEachIndexed { index, record ->
            assertEquals("event=27 session=1 timestamp_ms=10 trace=0 29=${index + 1}", record)
        }
        assertEquals(27L, SyncTraceEvent.GM_LINK.code)
        assertEquals(SyncTraceEvent.entries.size, SyncTraceEvent.entries.map { it.code }.toSet().size)
    }

    @Test fun `bootstrap diagnostic additions append stable codes`() {
        assertEquals(233L, GoogleMessagesLinkDiagnosticReason.codes["provider_route" to "media"])
        assertEquals(234L, GoogleMessagesLinkDiagnosticReason.codes["bootstrap" to "unresolved_missing"])
        assertEquals(235L, GoogleMessagesLinkDiagnosticReason.codes["bootstrap" to "unresolved_ambiguous"])
        assertEquals(236L, GoogleMessagesLinkDiagnosticReason.codes["bootstrap" to "unresolved_uncertain"])
        assertEquals(237L, GoogleMessagesLinkDiagnosticReason.codes["bootstrap" to "unresolved_invalid_identity"])
        assertEquals(238L, GoogleMessagesLinkDiagnosticReason.codes["bootstrap" to "unresolved_mapped_elsewhere"])
        assertEquals(239L, GoogleMessagesLinkDiagnosticReason.codes["bootstrap" to "claimed"])
        val refusals = listOf(
            "stale_observation", "google_conversation_ambiguous", "link_unavailable", "ineligible_conversation",
            "invalid_identity", "participant_ambiguous", "self_chat_mismatch", "peppy_conversation_missing",
            "peppy_conversation_ambiguous", "mapping_conflict", "nonmonotonic_revision", "retired_context",
            "peppy_conversation_uncertain", "self_chat_unsupported", "recipient_mismatch",
        )
        refusals.forEachIndexed { index, code ->
            assertEquals((240 + index).toLong(), GoogleMessagesLinkDiagnosticReason.codes["bootstrap_refusal" to code])
        }
        val recovery = listOf(
            "recovery" to "stale_signal_skipped", "recovery_abort" to "signal_invalidated",
            "recovery_abort" to "context_missing", "recovery_abort" to "cancelled",
            "recovery_abort" to "ingest_refused", "recovery_abort" to "signal_failed",
            "recovery_abort" to "progress_failed", "recovery_abort" to "context_reload_missing",
            "recovery_abort" to "finish_failed", "recovery_abort" to "clear_hint_failed",
            "recovery" to "live_switch_invalidated",
        )
        recovery.forEachIndexed { index, pair ->
            assertEquals((255 + index).toLong(), GoogleMessagesLinkDiagnosticReason.codes[pair])
        }
        val ages = listOf("absent", "future", "under_2m", "under_15m", "under_1h", "under_24h", "older")
        ages.forEachIndexed { index, code ->
            assertEquals((266 + index).toLong(), GoogleMessagesLinkDiagnosticReason.codes["recovery_signal_age" to code])
            assertEquals((273 + index).toLong(), GoogleMessagesLinkDiagnosticReason.codes["recovery_skipped_age" to code])
        }
        assertEquals(282L, GoogleMessagesLinkDiagnosticReason.codes["conversation_refresh" to "probe_adopted"])
        assertEquals(283L, GoogleMessagesLinkDiagnosticReason.codes["conversation_refresh" to "probe_missed"])
        assertEquals(284L, GoogleMessagesLinkDiagnosticReason.codes["recovery_incomplete" to "page_cap"])
        assertEquals(285L, GoogleMessagesLinkDiagnosticReason.codes["recovery_incomplete" to "page_failed"])
        assertEquals(286L, GoogleMessagesLinkDiagnosticReason.codes["recovery_incomplete" to "cursor_invalid"])
        assertEquals(GoogleMessagesLinkDiagnosticReason.codes.size, GoogleMessagesLinkDiagnosticReason.codes.values.toSet().size)
    }

    @Test fun `bootstrap unresolved unanchored diagnostic code is appended`() {
        assertEquals(478L, GoogleMessagesLinkDiagnosticReason.codes["bootstrap" to "unresolved_unanchored"])
        assertEquals(479L, GoogleMessagesLinkDiagnosticReason.codes["receive" to "upgrade_tombstone_ignored"])
        val values = GoogleMessagesLinkDiagnosticReason.codes.values
        assertEquals(values.size, values.toSet().size)
    }

    @Test fun bootstrap_creation_diagnostic_codes_are_appended() {
        assertEquals(480L, GoogleMessagesLinkDiagnosticReason.codes["bootstrap" to "unresolved_deferred"])
        assertEquals(481L, GoogleMessagesLinkDiagnosticReason.codes["bootstrap" to "unresolved_dormant"])
        assertEquals(482L, GoogleMessagesLinkDiagnosticReason.codes["bootstrap" to "create_no_recent_records"])
        assertEquals(483L, GoogleMessagesLinkDiagnosticReason.codes["bootstrap" to "created"])
    }

    @Test fun `reply diagnostics append stable codes`() {
        assertEquals(339L, GoogleMessagesLinkDiagnosticReason.codes["receive" to "reply_unresolved"])
        assertEquals(340L, GoogleMessagesLinkDiagnosticReason.codes["reply" to "native_target_unresolved"])
        assertEquals(341L, GoogleMessagesLinkDiagnosticReason.codes["receive" to "reply_id_invalid"])
        assertEquals(GoogleMessagesLinkDiagnosticReason.codes.size, GoogleMessagesLinkDiagnosticReason.codes.values.toSet().size)
    }

    @Test fun `signin diagnostics append stable codes`() {
        assertEquals(366L, GoogleMessagesLinkDiagnosticReason.codes["signin" to "navigation_blocked"])
        assertEquals(367L, GoogleMessagesLinkDiagnosticReason.codes["signin" to "subframe_blocked"])
        assertEquals(368L, GoogleMessagesLinkDiagnosticReason.codes["signin" to "load_error"])
        assertEquals(369L, GoogleMessagesLinkDiagnosticReason.codes["signin" to "http_error"])
        assertEquals(370L, GoogleMessagesLinkDiagnosticReason.codes["signin" to "render_process_gone"])
        assertEquals(371L, GoogleMessagesLinkDiagnosticReason.codes["signin" to "cookies_missing"])
        assertEquals(GoogleMessagesLinkDiagnosticReason.codes.size, GoogleMessagesLinkDiagnosticReason.codes.values.toSet().size)
    }

    @Test fun goEventVocabularyIsCoveredByTheClosedMapping() {
        val root = generateSequence(File(requireNotNull(System.getProperty("user.dir")))) { it.parentFile }
            .first { File(it, "apps/android/googlemessages/gmlink/events.go").isFile }
        val goSource = File(root, "apps/android/googlemessages/gmlink/events.go").readText()
        val goPairs = Regex("""\{"([^"]+)",\s*"([^"]+)"}""").findAll(goSource)
            .map { it.groupValues[1] to it.groupValues[2] }.toSet()
        assertTrue(goPairs.isNotEmpty())
        assertTrue(GoogleMessagesLinkDiagnosticReason.codes.keys.containsAll(goPairs))
    }

    @Test fun unknownMalformedAndMismatchedPairsRecordOnlyUnknown() {
        val records = mutableListOf<String>()
        val unknownPairs = listOf(
            "link" to "unknown", "link" to "new_code", "conn" to "pair_ok", "unknown" to "pair_ok",
            "link" to "", "link" to "bad-code", "link" to "pair_ok\n", "link" to "UPPER",
            "link" to "a".repeat(41), "link\n" to "pair_ok", "stop_code" to "bad code",
        )
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            unknownPairs.forEach { (kind, code) -> recordGoogleMessagesLinkEvent(kind, code, Long.MIN_VALUE) }
        }
        assertEquals(List(unknownPairs.size) { "event=27 session=1 timestamp_ms=10 trace=0 29=0" }, records)
    }

    @Test fun disabledRecordingDoesNotReadClockOrCallSink() {
        val calls = AtomicLong()
        SyncDiagnostics.withTestConfiguration(false, { calls.incrementAndGet() }, { calls.incrementAndGet() }, { calls.incrementAndGet() }) {
            recordGoogleMessagesLinkEvent("link", "pair_ok", 1L)
        }
        assertEquals(0L, calls.get())
    }

    @Test fun enabledLogcatMirrorContainsOnlyTheFixedNumericReason() {
        ShadowLog.clear()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, {}) {
            recordGoogleMessagesLinkEvent("direct_send", "prepare_failed", Long.MAX_VALUE)
            recordGoogleMessagesLinkEvent("private-recipient", "private-error", Long.MIN_VALUE)
        }
        val expected = if (BuildConfig.DEBUG) listOf("reason=96", "reason=0") else emptyList()
        assertEquals(expected, ShadowLog.getLogsForTag("PeppyRcsDiagnostics").map { it.msg })
    }

    @Test fun disabledDiagnosticsNeverMirrorToLogcat() {
        ShadowLog.clear()
        val calls = AtomicLong()
        SyncDiagnostics.withTestConfiguration(false, { calls.incrementAndGet() }, { 0L }, {}) {
            recordGoogleMessagesLinkEvent("direct_send", "prepare_failed", 1L)
        }
        assertEquals(0L, calls.get())
        assertTrue(ShadowLog.getLogsForTag("PeppyRcsDiagnostics").isEmpty())
    }

    @Test fun throwingSinkCannotEscapeTheRecorder() {
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, { error("sink failure") }) {
            recordGoogleMessagesLinkEvent("link", "pair_ok", 1L)
        }
    }

    @Test fun `probe and sweep refusal reasons append stable codes`() {
        val probeMisses = listOf(
            "probe_miss_load_failed", "probe_miss_empty_page", "probe_miss_identified_missing",
            "probe_miss_identified_last_message", "probe_miss_identified_participants", "probe_miss_identified_other",
            "probe_miss_unidentified_missing", "probe_miss_unidentified_multiplicity", "probe_miss_ceiling_expired",
            "probe_dedup_would_match", "superseded_retry",
        )
        probeMisses.forEachIndexed { index, code ->
            assertEquals(381L + index, GoogleMessagesLinkDiagnosticReason.codes["conversation_refresh" to code])
        }
        val refusals = listOf(
            "runtime_unavailable", "rpc_busy", "verification_unavailable", "index_incomplete", "pending_events",
            "conversation_missing", "conversation_unsupported_type", "token_invalid", "rpc_failed", "bridge_failed", "other",
        )
        refusals.forEachIndexed { index, code ->
            assertEquals(392L + index, GoogleMessagesLinkDiagnosticReason.codes["sweep_refusal" to code])
        }
        assertEquals(GoogleMessagesLinkDiagnosticReason.codes.size, GoogleMessagesLinkDiagnosticReason.codes.values.toSet().size)
    }

    @Test fun countRecordsReasonAndCountOnly() {
        val records = mutableListOf<String>()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, records::add) {
            recordGoogleMessagesLinkCount("sweep_refusal", "rpc_busy", 3L)
            recordGoogleMessagesLinkCount("private-kind", "private-code", 2L)
        }
        assertEquals(
            listOf(
                "event=27 session=1 timestamp_ms=10 trace=0 29=393 19=3",
                "event=27 session=1 timestamp_ms=10 trace=0 29=0 19=2",
            ),
            records,
        )
    }

    @Test fun countMirrorsOnlyTheNumericReasonAndCountToLogcat() {
        ShadowLog.clear()
        SyncDiagnostics.withTestConfiguration(true, { 10L }, { 0L }, {}) {
            recordGoogleMessagesLinkCount("sweep_refusal", "token_invalid", 4L)
            recordGoogleMessagesLinkCount("private-kind", "private-code", 5L)
        }
        val expected = if (BuildConfig.DEBUG) listOf("reason=399 count=4", "reason=0 count=5") else emptyList()
        assertEquals(expected, ShadowLog.getLogsForTag("PeppyRcsDiagnostics").map { it.msg })
    }

    @Test fun disabledCountDoesNotReadClockSinkOrLogcat() {
        ShadowLog.clear()
        val calls = AtomicLong()
        SyncDiagnostics.withTestConfiguration(false, { calls.incrementAndGet() }, { calls.incrementAndGet() }, { calls.incrementAndGet() }) {
            recordGoogleMessagesLinkCount("sweep_refusal", "rpc_busy", 1L)
        }
        assertEquals(0L, calls.get())
        assertTrue(ShadowLog.getLogsForTag("PeppyRcsDiagnostics").isEmpty())
    }
}
