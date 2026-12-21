package gmlink

import (
	"context"
	"encoding/json"
	"errors"
	"time"

	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

// RefreshConversationIndex refreshes the bounded local conversation index.
// It requires runtime-minted index verification for the current stream.
func (link *Link) RefreshConversationIndex() string {
	link.mu.Lock()
	link.clearConversationProbeBasisLocked()
	link.mu.Unlock()
	return refreshConversationIndexResultJSON(link.withConversationIndexRefresh(func(runCtx context.Context, generation, streamEpoch uint64, load conversationPageLoader) string {
		return link.refreshConversationIndexWith(runCtx, generation, streamEpoch, load)
	}), "scanned")
}

func (link *Link) withConversationIndexRefresh(refresh func(context.Context, uint64, uint64, conversationPageLoader) string) string {
	if !link.hasM2Verification() {
		link.emit("conversation_refresh", "verification_unavailable", 0)
		return "m2_verification_required"
	}
	link.rpcMu.Lock()
	defer link.rpcMu.Unlock()
	client, runCtx, generation, streamEpoch, ok := link.activeRuntime()
	if !ok {
		link.emit("conversation_refresh", "runtime_unavailable", 0)
		return "link_unavailable"
	}
	if !link.hasM2Verification() {
		link.emit("conversation_refresh", "verification_unavailable", 0)
		return "m2_verification_required"
	}
	if !link.awaitConversationEventsApplied(runCtx) {
		link.emit("conversation_refresh", "pending_events", 0)
		return "pending_conversation_events"
	}
	load := func(ctx context.Context, request *gmproto.ListConversationsRequest) (*gmproto.ListConversationsResponse, error) {
		return link.loadConversationPageWithDiagnostics(ctx, generation, request, client.ListConversations)
	}
	return refresh(runCtx, generation, streamEpoch, load)
}

// EnsureConversationIndex reports ok when the published index is still usable and revalidates it otherwise.
func (link *Link) EnsureConversationIndex() string {
	if link.hasM2Verification() && link.conversationIndexUsable() {
		return refreshConversationIndexResultJSON("", "reused")
	}
	var result conversationIndexEnsureResult
	refusal := link.withConversationIndexRefresh(func(runCtx context.Context, generation, streamEpoch uint64, load conversationPageLoader) string {
		result = link.ensureConversationIndexWithResult(runCtx, generation, streamEpoch, load)
		return result.code
	})
	return refreshConversationIndexResultJSON(refusal, result.index)
}

func (link *Link) conversationIndexUsable() bool {
	link.mu.Lock()
	defer link.mu.Unlock()
	now := link.nowForTicketLocked()
	age := elapsedSince(link.conversationIndexScannedAt, now)
	return !link.closed && link.running && link.runGeneration == link.generation &&
		link.conversationIndexComplete && link.conversationIndexGeneration == link.generation &&
		link.conversationIndexStreamEpoch == link.streamEpoch && link.pendingConversationEvents == 0 &&
		link.hasIndexVerificationLocked() && age >= 0 && age < conversationIndexMaxAge &&
		fullScanWithinCeiling(link.conversationFullScanAt, now)
}

// refreshConversationIndexWith publishes one complete index. The caller holds rpcMu.
// A conversation update that lands mid-scan supersedes that scan, so the scan is repeated a
// bounded number of times. When every scan is superseded, the host is asked to refresh again.
func (link *Link) refreshConversationIndexWith(runCtx context.Context, generation, streamEpoch uint64, load conversationPageLoader) string {
	for attempt := 1; ; attempt++ {
		code, superseded := link.scanConversationIndexOnce(runCtx, generation, streamEpoch, load)
		if !superseded {
			return code
		}
		if attempt == conversationRefreshAttempts || !link.awaitConversationEventsApplied(runCtx) {
			link.emitFor(generation, "conversation_refresh", "superseded_retry", 0)
			link.emitFor(generation, "index", "stale", 0)
			return code
		}
	}
}

type conversationIndexEnsureResult struct {
	code  string
	index string
}

func (link *Link) ensureConversationIndexWith(runCtx context.Context, generation, streamEpoch uint64, load conversationPageLoader) string {
	return link.ensureConversationIndexWithResult(runCtx, generation, streamEpoch, load).code
}

// ensureConversationIndexWithResult revalidates a retained basis with one inbox page and falls back to a full scan.
// A complete index that has aged out of reuse is retained as a basis first, before it is invalidated.
func (link *Link) ensureConversationIndexWithResult(runCtx context.Context, generation, streamEpoch uint64, load conversationPageLoader) conversationIndexEnsureResult {
	link.mu.Lock()
	link.retainAgedConversationProbeBasisLocked()
	link.mu.Unlock()
	indexRevision, started := link.beginConversationIndexRefreshFor(generation, streamEpoch)
	if !started {
		link.emit("conversation_refresh", "publication_stale", 0)
		return conversationIndexEnsureResult{code: "conversation_lookup_stale"}
	}
	link.mu.Lock()
	basis := link.conversationProbeBasis
	usable := link.conversationProbeBasisUsableLocked()
	link.mu.Unlock()
	if usable {
		ctx, cancel := context.WithTimeout(runCtx, conversationPageTimeout)
		response, err := load(ctx, &gmproto.ListConversationsRequest{Count: conversationPageSize, Folder: gmproto.ListConversationsRequest_INBOX})
		expired := false
		if err == nil && response != nil && link.conversationProbeMatches(basis, response) {
			outcome := link.replaceProbedConversationIndexForContext(ctx, generation, streamEpoch, indexRevision, basis, link.probeConversations(basis, response))
			cancel()
			switch outcome {
			case probeAdopted:
				link.emit("conversation_refresh", "probe_adopted", 0)
				return conversationIndexEnsureResult{code: "ok", index: "adopted"}
			case probeSuperseded:
				link.emit("conversation_refresh", "publication_stale", 0)
				return conversationIndexEnsureResult{code: "conversation_lookup_stale"}
			}
			// probeExpired: the page matched, but the ceiling passed before publication.
			expired = true
			link.emitProbeMissReason(probeMissCeilingExpired)
		} else {
			cancel()
			link.emitProbeMiss(basis, response, err)
		}
		link.emit("conversation_refresh", "probe_missed", 0)
		if expired {
			return conversationIndexEnsureResult{code: link.refreshConversationIndexWith(runCtx, generation, streamEpoch, load), index: "scanned"}
		}
		poisonOnlyMiss := err == nil && response != nil && probeMissedOnlyOnPostFullScanBlocked(basis, response)
		link.mu.Lock()
		current := !link.closed && generation == link.generation && link.runGeneration == generation &&
			streamEpoch == link.streamEpoch && indexRevision == link.indexRevision &&
			link.pendingConversationEvents == 0 && link.conversationProbeBasis == basis
		if !current {
			link.mu.Unlock()
			link.emit("conversation_refresh", "publication_stale", 0)
			return conversationIndexEnsureResult{code: "conversation_lookup_stale"}
		}
		now := link.nowForTicketLocked()
		deferScan := poisonOnlyMiss && fullScanWithinCeiling(link.conversationFullScanAt, now) && !link.liveAbsenceRescanAllowedLocked(now)
		link.postFullScanPoisonDeferred = deferScan
		link.poisonDeferredRetiredAt = time.Time{}
		if poisonOnlyMiss && !deferScan {
			link.lastLiveAbsenceRescanAt = now
		}
		link.mu.Unlock()
		if deferScan {
			return conversationIndexEnsureResult{code: "conversation_lookup_incomplete"}
		}
	} else {
		link.mu.Lock()
		current := !link.closed && generation == link.generation && link.runGeneration == generation &&
			streamEpoch == link.streamEpoch && indexRevision == link.indexRevision
		if !current {
			link.mu.Unlock()
			link.emit("conversation_refresh", "publication_stale", 0)
			return conversationIndexEnsureResult{code: "conversation_lookup_stale"}
		}
		now := link.nowForTicketLocked()
		deferScan := link.postFullScanPoisonDeferred &&
			fullScanWithinCeiling(link.conversationFullScanAt, now) &&
			!link.liveAbsenceRescanAllowedLocked(now)
		if link.postFullScanPoisonDeferred && !deferScan {
			link.postFullScanPoisonDeferred = false
			link.poisonDeferredRetiredAt = time.Time{}
			link.lastLiveAbsenceRescanAt = now
		}
		link.mu.Unlock()
		if deferScan {
			return conversationIndexEnsureResult{code: "conversation_lookup_incomplete"}
		}
	}
	// The full scan drops any basis in the critical section that begins it.
	return conversationIndexEnsureResult{code: link.refreshConversationIndexWith(runCtx, generation, streamEpoch, load), index: "scanned"}
}

// retainAgedConversationProbeBasisLocked keeps a complete index that has aged out of reuse as a basis. It
// captures nothing once the full-scan ceiling has passed, so an expired index cannot become a usable basis.
func (link *Link) retainAgedConversationProbeBasisLocked() {
	now := link.nowForTicketLocked()
	if !link.conversationIndexCurrentLocked() || elapsedSince(link.conversationIndexScannedAt, now) < conversationIndexMaxAge || !fullScanWithinCeiling(link.conversationFullScanAt, now) {
		return
	}
	if basis := link.captureConversationProbeBasisLocked(false); basis != nil {
		link.conversationProbeBasis = basis
	}
}

func (link *Link) invalidateEvidencePreservingConversationProbeBasisLocked() {
	basis := link.captureConversationProbeBasisLocked(false)
	if basis == nil {
		basis = link.conversationProbeBasis
	}
	link.invalidateEvidenceLocked()
	link.conversationProbeBasis = basis
}

// scanConversationIndexOnce reports superseded when a finished scan could not be published.
func (link *Link) scanConversationIndexOnce(runCtx context.Context, generation, streamEpoch uint64, load conversationPageLoader) (code string, superseded bool) {
	indexRevision, started := link.beginConversationScanFor(generation, streamEpoch)
	if !started {
		link.emit("conversation_refresh", "publication_stale", 0)
		return "conversation_lookup_stale", false
	}
	ctx, cancel := context.WithTimeout(runCtx, conversationScanTimeout)
	defer cancel()
	// A scan that can no longer publish stops at its next page instead of running to the end.
	abandoned := false
	conversations, code, diagnostic, shapes := scanConversationPagesWithShapeDiagnostics(ctx, func(ctx context.Context, request *gmproto.ListConversationsRequest) (*gmproto.ListConversationsResponse, error) {
		if !link.conversationScanCurrent(generation, streamEpoch, indexRevision) {
			abandoned = true
			return nil, errConversationScanSuperseded
		}
		return load(ctx, request)
	})
	if abandoned {
		link.emit("conversation_refresh", "publication_stale", 0)
		return "conversation_lookup_stale", true
	}
	if code != "" {
		link.emit("conversation_refresh", diagnostic, 0)
		if ctx.Err() == context.Canceled {
			return "cancelled", false
		}
		return code, false
	}
	if !link.replaceConversationIndexForContext(ctx, generation, streamEpoch, indexRevision, conversations) {
		link.emit("conversation_refresh", "publication_stale", 0)
		return "conversation_lookup_stale", true
	}
	identified, unidentified := int64(0), int64(0)
	// The scan collapses exact unidentified duplicates before returning its records.
	for _, conversation := range conversations {
		if conversation.GetConversationID() == "" {
			unidentified++
		} else {
			identified++
		}
	}
	link.emit("conversation_scan", "identified", identified)
	link.emit("conversation_scan", "unidentified", unidentified)
	if len(shapes) > 0 {
		link.emitMissingIDDiagnostic("missing_id")
		for _, shape := range shapes {
			link.emitMissingIDDiagnostic(shape)
		}
	}
	link.emit("conversation_refresh", "refreshed", 0)
	return "ok", false
}

// emitProbeMiss reports why a one-page probe missed. A response that failed to load is a load failure. The
// caller holds no lock: emit takes link.mu.
func (link *Link) emitProbeMiss(basis *conversationProbeBasis, response *gmproto.ListConversationsResponse, err error) {
	if err != nil || response == nil {
		link.emitProbeMissReason(probeMissLoadFailed)
		return
	}
	link.emitProbeMissReason(classifyConversationProbeMiss(basis, response))
	deduped := &gmproto.ListConversationsResponse{Conversations: dedupeExactUnidentifiedConversations(response.GetConversations())}
	if link.conversationProbeMatches(basis, deduped) {
		link.emit("conversation_refresh", "probe_dedup_would_match", 0)
	}
}

// emitProbeMissReason emits one probe sub-reason with a literal code per reason.
func (link *Link) emitProbeMissReason(reason string) {
	switch reason {
	case probeMissLoadFailed:
		link.emit("conversation_refresh", "probe_miss_load_failed", 0)
	case probeMissEmptyPage:
		link.emit("conversation_refresh", "probe_miss_empty_page", 0)
	case probeMissIdentifiedMissing:
		link.emit("conversation_refresh", "probe_miss_identified_missing", 0)
	case probeMissIdentifiedLastMessage:
		link.emit("conversation_refresh", "probe_miss_identified_last_message", 0)
	case probeMissIdentifiedParticipants:
		link.emit("conversation_refresh", "probe_miss_identified_participants", 0)
	case probeMissIdentifiedOther:
		link.emit("conversation_refresh", "probe_miss_identified_other", 0)
	case probeMissUnidentifiedMissing:
		link.emit("conversation_refresh", "probe_miss_unidentified_missing", 0)
	case probeMissUnidentifiedMultiplicity:
		link.emit("conversation_refresh", "probe_miss_unidentified_multiplicity", 0)
	case probeMissCeilingExpired:
		link.emit("conversation_refresh", "probe_miss_ceiling_expired", 0)
	}
}

func (link *Link) emitMissingIDDiagnostic(code string) {
	switch code {
	case "missing_id":
		link.emit("conversation_refresh", "missing_id", 0)
	case "missing_id_empty_proto":
		link.emit("conversation_refresh", "missing_id_empty_proto", 0)
	case "missing_id_sms":
		link.emit("conversation_refresh", "missing_id_sms", 0)
	case "missing_id_inactive":
		link.emit("conversation_refresh", "missing_id_inactive", 0)
	case "missing_id_non_phone":
		link.emit("conversation_refresh", "missing_id_non_phone", 0)
	case "missing_id_unknown_sender":
		link.emit("conversation_refresh", "missing_id_unknown_sender", 0)
	case "missing_id_group_id_present":
		link.emit("conversation_refresh", "missing_id_group_id_present", 0)
	case "missing_id_active_rcs":
		link.emit("conversation_refresh", "missing_id_active_rcs", 0)
	}
}

func (link *Link) conversationScanCurrent(generation, streamEpoch, revision uint64) bool {
	link.mu.Lock()
	defer link.mu.Unlock()
	return !link.closed && generation == link.generation && link.runGeneration == generation &&
		streamEpoch == link.streamEpoch && revision == link.indexRevision
}

// sessionEvidenceRequestLocked returns a call that asks the phone to resend its settings, or nil.
// The phone sends settings only for a newly active session, and every stream gap discards the
// stored ones. Connect activates the first session of a run; later ones are requested here, at
// most once per interval. The returned call must run without link.mu held.
func (link *Link) sessionEvidenceRequestLocked() func() {
	now := link.nowForTicketLocked()
	if link.closed || link.state != stateLinked || !link.running || !link.streamOpen || link.runGeneration != link.generation ||
		link.runCtx == nil || link.settings != nil || link.sessionActivatedGeneration != link.generation ||
		now.Sub(link.sessionEvidenceRequestedAt) < sessionEvidenceRequestInterval {
		return nil
	}
	activate := link.activateSession
	if activate == nil {
		if link.client == nil {
			return nil
		}
		activate = link.client.SetActiveSession
	}
	runCtx, generation := link.runCtx, link.generation
	link.sessionEvidenceRequestedAt = now
	return func() {
		ctx, cancel := context.WithTimeout(runCtx, sessionEvidenceRequestTimeout)
		defer cancel()
		link.emitFor(generation, "session", "refresh_requested", 0)
		_ = activate(ctx)
	}
}

// awaitConversationEventsApplied waits briefly for accepted conversation updates to reach the index.
func (link *Link) awaitConversationEventsApplied(ctx context.Context) bool {
	link.mu.Lock()
	if link.pendingConversationEvents == 0 {
		link.mu.Unlock()
		return true
	}
	ctx, cancel := context.WithTimeout(ctx, conversationEventDrainTimeout)
	defer cancel()
	for link.pendingConversationEvents != 0 {
		if link.conversationEventsDrained == nil {
			link.conversationEventsDrained = make(chan struct{})
		}
		waitCh := link.conversationEventsDrained
		link.mu.Unlock()
		select {
		case <-ctx.Done():
			return false
		case <-waitCh:
		}
		link.mu.Lock()
	}
	link.mu.Unlock()
	return true
}

var errConversationScanSuperseded = errors.New("conversation_scan_superseded")

func (link *Link) signalConversationEventsDrainedLocked() {
	if link.pendingConversationEvents == 0 && link.conversationEventsDrained != nil {
		close(link.conversationEventsDrained)
		link.conversationEventsDrained = nil
	}
}

func refreshConversationIndexJSON(refusal string) string {
	return conversationJSON(refreshConversationIndexCode(refusal))
}

func refreshConversationIndexResultJSON(refusal, index string) string {
	code := refreshConversationIndexCode(refusal)
	if code != "ok" {
		index = ""
	}
	return conversationIndexJSON(code, index)
}

func refreshConversationIndexCode(refusal string) string {
	switch refusal {
	case "", "ok":
		return "ok"
	case "pending_conversation_events":
		return "pending"
	case "conversation_lookup_stale", "conversation_lookup_incomplete":
		return "stale"
	case "cancelled":
		return "cancelled"
	default:
		return "unavailable"
	}
}

// GetConversation returns only fixed-code local lookup status. It never exposes
// Google participant data through the gomobile boundary.
func (link *Link) GetConversation(googleConversationID string) string {
	if googleConversationID == "" {
		return conversationJSON("invalid_request")
	}
	if !link.hasM2Verification() {
		return conversationJSON("m2_verification_required")
	}
	link.rpcMu.Lock()
	client, runCtx, generation, streamEpoch, ok := link.activeRuntime()
	if !ok {
		link.rpcMu.Unlock()
		return conversationJSON("link_unavailable")
	}
	if !link.hasM2Verification() {
		link.rpcMu.Unlock()
		return conversationJSON("m2_verification_required")
	}
	conversation, code := link.getConversation(runCtx, client, googleConversationID)
	if code != "" {
		link.rpcMu.Unlock()
		return conversationJSON(code)
	}
	indexed := link.indexConversationsForWithoutDrain(generation, streamEpoch, []*gmproto.Conversation{conversation})
	link.rpcMu.Unlock()
	if !indexed {
		return conversationJSON("link_unavailable")
	}
	link.drainAbsenceEvents()
	return conversationJSON("conversation_found")
}

// ResolveExistingConversation refuses implicit creation. A target is accepted
// only by a future verified local index; it is never sent to a create-capable RPC.
func (link *Link) ResolveExistingConversation(target string) string {
	if target == "" {
		return conversationJSON("invalid_request")
	}
	if !link.hasM2Verification() {
		return conversationJSON("m2_verification_required")
	}
	link.mu.Lock()
	defer link.mu.Unlock()
	if !link.hasReceiveVerificationLocked() {
		return conversationJSON("m2_verification_required")
	}
	if !link.conversationIndexComplete || link.conversationIndexGeneration != link.generation || link.conversationIndexStreamEpoch != link.streamEpoch || link.runGeneration != link.generation || link.pendingConversationEvents != 0 {
		return conversationJSON("conversation_lookup_unknown")
	}
	for _, conversation := range link.conversationRecords {
		if conversationBlocksCompleteAbsence(conversation) {
			return conversationJSON("conversation_lookup_unknown")
		}
	}
	found := make(map[string]struct{})
	for _, summary := range link.conversationCandidates[target] {
		if summary.self {
			return conversationJSON("conversation_unsupported")
		}
		if summary.eligible {
			found[summary.id] = struct{}{}
		}
	}
	if len(found) > 1 {
		return conversationJSON("conversation_ambiguous")
	}
	for rawTarget := range link.conversationCandidates {
		if rawTarget != target {
			return conversationJSON("conversation_lookup_unknown")
		}
	}
	for id := range found {
		return resolvedConversationJSON(id)
	}
	return conversationJSON("conversation_not_found_complete")
}

// DrainConversationEvents returns local, content-free event correlations.
func (link *Link) DrainConversationEvents() string {
	link.mu.Lock()
	events := append([]conversationEvent(nil), link.conversationEvents...)
	if len(link.conversationEvents) != 1 || link.conversationEvents[0].Code != "conversation_resync" {
		link.conversationEvents = nil
	}
	link.mu.Unlock()
	encoded, _ := json.Marshal(events)
	return string(encoded)
}
