package gmlink

import (
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"reflect"
	"slices"
	"sort"
	"strings"
	"time"

	"go.mau.fi/mautrix-gmessages/pkg/libgm"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
	"google.golang.org/protobuf/encoding/protowire"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protoreflect"
)

const (
	conversationPageSize       = 25
	conversationTotalPageLimit = 60
	conversationItemLimit      = 1500
	conversationTimeout        = 30 * time.Second
	conversationPageTimeout    = 30 * time.Second
	conversationScanTimeout    = 5 * time.Minute
	conversationEventLimit     = 128
	// conversationRefreshAttempts bounds the scans one refresh spends on updates that arrive mid-scan.
	conversationRefreshAttempts   = 3
	conversationEventDrainTimeout = 5 * time.Second
	// conversationIndexMaxAge bounds how long a published index is reused without a rescan.
	conversationIndexMaxAge = 10 * time.Minute
	// conversationProbeMaxGap bounds re-adoption after a clean stream reopen.
	conversationProbeMaxGap = 15 * time.Second
	// conversationFullScanMaxAge bounds re-adoption without a complete scan.
	conversationFullScanMaxAge = 2 * time.Hour
	liveUnknownRescanCooldown  = 5 * time.Minute
	// sessionEvidenceRequestInterval bounds how often one run asks the phone to resend its settings.
	sessionEvidenceRequestInterval = 30 * time.Second
	sessionEvidenceRequestTimeout  = 10 * time.Second
)

const (
	conversationClassificationEligible    = "eligible"
	conversationClassificationUnsupported = "unsupported"
	conversationClassificationUnknown     = "unknown"
)

type conversationSummary struct {
	id           string
	eligible     bool
	self         bool
	conversation *gmproto.Conversation
}

type conversationEvent struct {
	Code                 string `json:"code"`
	GoogleConversationID string `json:"google_conversation_id"`
}

type conversationResult struct {
	Code                 string `json:"code"`
	Index                string `json:"index,omitempty"`
	GoogleConversationID string `json:"google_conversation_id,omitempty"`
}

type conversationCandidateParticipant struct {
	ParticipantID           string `json:"participant_id"`
	IdentifierType          int32  `json:"identifier_type"`
	RawNumber               string `json:"raw_number"`
	FormattedNumber         string `json:"formatted_number"`
	ParticipantIDPresent    bool   `json:"participant_id_present"`
	NumberPresent           bool   `json:"number_present"`
	Visible                 bool   `json:"visible"`
	Self                    bool   `json:"self"`
	CanonicalAddress        string `json:"canonical_address"`
	CanonicalAddressPresent bool   `json:"canonical_address_present"`
	DisplayName             string `json:"display_name"`
}

type conversationCandidateRecord struct {
	GoogleConversationID      string                             `json:"google_conversation_id"`
	ConversationType          int32                              `json:"conversation_type"`
	ConversationStatus        int32                              `json:"conversation_status"`
	Classification            string                             `json:"classification"`
	Group                     bool                               `json:"group"`
	VisibleNonSelfCount       int                                `json:"visible_non_self_count"`
	LastMessageMS             int64                              `json:"last_message_ms"`
	Participants              []conversationCandidateParticipant `json:"participants"`
	Name                      string                             `json:"name"`
	IsGroupChat               bool                               `json:"is_group_chat"`
	ReadOnly                  bool                               `json:"read_only"`
	InvisibleParticipantCount int                                `json:"invisible_participant_count"`
	MemberDigest              string                             `json:"member_digest"`
}

type conversationCandidateSnapshot struct {
	Code                      string                        `json:"code"`
	SnapshotToken             string                        `json:"snapshot_token"`
	Generation                uint64                        `json:"generation"`
	StreamEpoch               uint64                        `json:"stream_epoch"`
	Revision                  uint64                        `json:"revision"`
	RunIncarnation            string                        `json:"run_incarnation,omitempty"`
	PairingEvidenceID         string                        `json:"pairing_evidence_id,omitempty"`
	Complete                  bool                          `json:"complete"`
	Conversations             []conversationCandidateRecord `json:"conversations"`
	UnidentifiedConversations []conversationCandidateRecord `json:"unidentified_conversations,omitempty"`
}

type conversationLastActivityResult struct {
	Code          string           `json:"code"`
	Complete      bool             `json:"complete"`
	LastMessageMS map[string]int64 `json:"last_message_ms"`
}

type conversationPageLoader func(context.Context, *gmproto.ListConversationsRequest) (*gmproto.ListConversationsResponse, error)

type conversationProbeBasis struct {
	records                map[string]*gmproto.Conversation
	postFullScanBlockedIDs map[string]struct{}
	unidentified           []*gmproto.Conversation
	generation             uint64
	capturedAt             time.Time
	fullScanAt             time.Time
	retiredAt              bool
}

func conversationJSON(code string) string {
	encoded, _ := json.Marshal(conversationResult{Code: code})
	return string(encoded)
}

func conversationIndexJSON(code, index string) string {
	encoded, _ := json.Marshal(conversationResult{Code: code, Index: index})
	return string(encoded)
}

func resolvedConversationJSON(id string) string {
	encoded, _ := json.Marshal(conversationResult{Code: "conversation_found", GoogleConversationID: id})
	return string(encoded)
}

func unavailableConversationCandidateSnapshotJSON() string {
	encoded, _ := json.Marshal(conversationCandidateSnapshot{
		Code:          "conversation_candidate_snapshot_unavailable",
		Conversations: make([]conversationCandidateRecord, 0),
	})
	return string(encoded)
}

// ConversationCandidateSnapshot is a sensitive, local-only bridge to core. Its
// participant facts must never be logged, persisted, included in diagnostics, or synced.
func (link *Link) ConversationCandidateSnapshot() string {
	link.mu.Lock()
	defer link.mu.Unlock()
	if !link.conversationIndexCurrentLocked() {
		return unavailableConversationCandidateSnapshotJSON()
	}
	return link.conversationCandidateSnapshotLocked()
}

// conversationIndexCurrentLocked reports whether the index is complete for the current owner generation and stream.
func (link *Link) conversationIndexCurrentLocked() bool {
	return link.conversationIndexPublishedLocked() && link.pendingConversationEvents == 0
}

func (link *Link) conversationIndexPublishedLocked() bool {
	return link.hasIndexVerificationLocked() && link.conversationIndexComplete && link.conversationIndexGeneration == link.generation &&
		link.conversationIndexStreamEpoch == link.streamEpoch && link.runGeneration == link.generation
}

// maxLastActivityIDs bounds one ConversationLastActivity request.
const maxLastActivityIDs = 500

// ConversationLastActivity reports last_message_ms for the requested Google conversation IDs
// from the current complete index. It makes no provider call. Unindexed IDs are omitted, and an
// absent provider timestamp reports 0. Conversation IDs are local-only and must not be logged.
func (link *Link) ConversationLastActivity(googleIdsJson string) string {
	var ids []string
	if json.Unmarshal([]byte(googleIdsJson), &ids) != nil || len(ids) > maxLastActivityIDs {
		return lastActivityJSON("invalid_request", false, nil)
	}
	for _, id := range ids {
		if id == "" {
			return lastActivityJSON("invalid_request", false, nil)
		}
	}
	link.mu.Lock()
	defer link.mu.Unlock()
	if !link.conversationIndexCurrentLocked() {
		return lastActivityJSON("conversation_last_activity_unavailable", false, nil)
	}
	values := make(map[string]int64, len(ids))
	for _, id := range ids {
		if conversation := link.conversationRecords[id]; conversation != nil {
			values[id] = lastMessageMillis(conversation)
		}
	}
	return lastActivityJSON("ok", true, values)
}

func lastActivityJSON(code string, complete bool, values map[string]int64) string {
	if values == nil {
		values = map[string]int64{}
	}
	encoded, _ := json.Marshal(conversationLastActivityResult{Code: code, Complete: complete, LastMessageMS: values})
	return string(encoded)
}

// lastMessageMillis converts Google's microsecond LastMessageTimestamp; an absent timestamp is 0.
func lastMessageMillis(conversation *gmproto.Conversation) int64 {
	return time.UnixMicro(conversation.GetLastMessageTimestamp()).UnixMilli()
}

func (link *Link) conversationCandidateSnapshotLocked() string {
	ids := make([]string, 0, len(link.conversationRecords))
	for id := range link.conversationRecords {
		ids = append(ids, id)
	}
	sort.Strings(ids)
	records := make([]conversationCandidateRecord, 0, len(ids))
	for _, id := range ids {
		records = append(records, conversationCandidateRecordFor(id, link.conversationRecords[id]))
	}
	snapshot := conversationCandidateSnapshot{
		Code:              "conversation_candidate_snapshot",
		SnapshotToken:     fmt.Sprintf("%d:%d:%d", link.generation, link.streamEpoch, link.indexRevision),
		Generation:        link.generation,
		StreamEpoch:       link.streamEpoch,
		Revision:          link.indexRevision,
		RunIncarnation:    link.runIncarnationID,
		PairingEvidenceID: link.pairingEvidenceID,
		Complete:          true,
		Conversations:     records,
	}
	for _, conversation := range link.unidentifiedConversationRecords {
		snapshot.UnidentifiedConversations = append(snapshot.UnidentifiedConversations, conversationCandidateRecordFor("", conversation))
	}
	encoded, _ := json.Marshal(snapshot)
	return string(encoded)
}

func conversationCandidateRecordFor(id string, conversation *gmproto.Conversation) conversationCandidateRecord {
	participants := make([]conversationCandidateParticipant, 0, len(conversation.GetParticipants()))
	invisibleParticipantCount := 0
	for _, participant := range conversation.GetParticipants() {
		if participant == nil {
			continue
		}
		identifier := participant.GetID()
		participantID := identifier.GetParticipantID()
		rawNumber := identifier.GetNumber()
		canonicalAddress, canonicalAddressPresent := "", false
		if participant.GetIsVisible() {
			canonicalAddress, canonicalAddressPresent = canonicalGoogleNumber(rawNumber, participant.GetFormattedNumber())
		}
		if !participant.GetIsVisible() {
			invisibleParticipantCount++
		}
		participants = append(participants, conversationCandidateParticipant{
			ParticipantID:           participantID,
			IdentifierType:          int32(identifier.GetType()),
			RawNumber:               rawNumber,
			FormattedNumber:         participant.GetFormattedNumber(),
			ParticipantIDPresent:    participantID != "",
			NumberPresent:           rawNumber != "",
			Visible:                 participant.GetIsVisible(),
			Self:                    participant.GetIsMe(),
			CanonicalAddress:        canonicalAddress,
			CanonicalAddressPresent: canonicalAddressPresent,
			DisplayName:             participantDisplayName(participant),
		})
	}
	visibleNonSelfCount := len(visibleOtherParticipants(conversation))
	return conversationCandidateRecord{
		GoogleConversationID:      id,
		ConversationType:          int32(conversation.GetType()),
		ConversationStatus:        int32(conversation.GetStatus()),
		Classification:            classifyConversation(conversation),
		Group:                     visibleNonSelfCount > 1,
		VisibleNonSelfCount:       visibleNonSelfCount,
		LastMessageMS:             lastMessageMillis(conversation),
		Participants:              participants,
		Name:                      conversation.GetName(),
		IsGroupChat:               conversation.GetIsGroupChat(),
		ReadOnly:                  conversation.GetReadOnly(),
		InvisibleParticipantCount: invisibleParticipantCount,
		MemberDigest:              groupMemberDigest(conversation),
	}
}

func (link *Link) getConversation(ctx context.Context, client *libgm.Client, id string) (*gmproto.Conversation, string) {
	ctx, cancel := context.WithTimeout(ctx, conversationTimeout)
	conversation, err := client.GetConversation(ctx, id)
	cancel()
	if err != nil {
		return nil, "conversation_lookup_failed"
	}
	if conversation == nil || conversation.GetConversationID() == "" {
		return nil, "conversation_missing"
	}
	if conversation.GetConversationID() != id {
		return nil, "conversation_id_mismatch"
	}
	return conversation, ""
}

func scanConversationPages(ctx context.Context, load conversationPageLoader) ([]*gmproto.Conversation, string) {
	conversations, code, _ := scanConversationPagesWithDiagnostic(ctx, load)
	return conversations, code
}

func scanConversationPagesWithDiagnostic(ctx context.Context, load conversationPageLoader) ([]*gmproto.Conversation, string, string) {
	conversations, code, diagnostic, _ := scanConversationPagesWithShapeDiagnostics(ctx, load)
	return conversations, code, diagnostic
}

func scanConversationPagesWithShapeDiagnostics(ctx context.Context, load conversationPageLoader) ([]*gmproto.Conversation, string, string, []string) {
	byID := make(map[string]*gmproto.Conversation)
	var order []string
	var unidentified []*gmproto.Conversation
	unidentifiedByEncoding := make(map[string][]*gmproto.Conversation)
	shapes := make(map[string]bool)
	pages := 0
	folders := []gmproto.ListConversationsRequest_Folder{
		gmproto.ListConversationsRequest_INBOX,
		gmproto.ListConversationsRequest_ARCHIVE,
		gmproto.ListConversationsRequest_SPAM_BLOCKED,
	}
	for _, folder := range folders {
		seenCursors := make(map[string]struct{})
		var cursor *gmproto.Cursor
		for {
			if pages == conversationTotalPageLimit {
				return nil, "conversation_lookup_incomplete", "page_limit", nil
			}
			if ctx.Err() != nil {
				return nil, "conversation_lookup_failed", "cancelled", nil
			}
			pages++
			pageCtx, cancel := context.WithTimeout(ctx, conversationPageTimeout)
			response, err := load(pageCtx, &gmproto.ListConversationsRequest{Count: conversationPageSize, Folder: folder, Cursor: cursor})
			pageErr := pageCtx.Err()
			cancel()
			if ctx.Err() != nil {
				return nil, "conversation_lookup_failed", "cancelled", nil
			}
			if pageErr != nil {
				return nil, "conversation_lookup_failed", conversationRefreshRPCDiagnostic(folder), nil
			}
			if err != nil || response == nil {
				return nil, "conversation_lookup_failed", conversationRefreshRPCDiagnostic(folder), nil
			}
			for _, conversation := range response.GetConversations() {
				cloned := cloneConversation(conversation)
				if cloned == nil || cloned.GetConversationID() == "" {
					if cloned == nil {
						cloned = &gmproto.Conversation{}
					}
					shapes[missingIDShapeDiagnostic(cloned)] = true
					if addUnidentifiedConversation(unidentifiedByEncoding, cloned) {
						continue
					}
					if len(byID)+len(unidentified) >= conversationItemLimit {
						return nil, "conversation_lookup_incomplete", "item_limit", nil
					}
					unidentified = append(unidentified, cloned)
					continue
				}
				id := cloned.GetConversationID()
				if existing, exists := byID[id]; exists {
					if !proto.Equal(existing, cloned) {
						return nil, "conversation_lookup_incomplete", "conflicting_duplicate", nil
					}
					continue
				}
				if len(byID)+len(unidentified) >= conversationItemLimit {
					return nil, "conversation_lookup_incomplete", "item_limit", nil
				}
				order = append(order, id)
				byID[id] = cloned
			}
			next := response.GetCursor()
			if next == nil {
				if len(response.GetCursorBytes()) != 0 {
					return nil, "conversation_lookup_incomplete", "cursor_invalid", nil
				}
				break
			}
			encoded, err := proto.MarshalOptions{Deterministic: true}.Marshal(next)
			if err != nil || len(encoded) == 0 {
				return nil, "conversation_lookup_incomplete", "cursor_invalid", nil
			}
			key := string(encoded)
			if _, repeated := seenCursors[key]; repeated {
				return nil, "conversation_lookup_incomplete", "cursor_repeated", nil
			}
			seenCursors[key] = struct{}{}
			cursor, _ = proto.Clone(next).(*gmproto.Cursor)
			if pages == conversationTotalPageLimit {
				return nil, "conversation_lookup_incomplete", "page_limit", nil
			}
		}
	}
	conversations := make([]*gmproto.Conversation, 0, len(order))
	for _, id := range order {
		conversations = append(conversations, byID[id])
	}
	conversations = append(conversations, unidentified...)
	var diagnostics []string
	for shape := range shapes {
		diagnostics = append(diagnostics, shape)
	}
	sort.Strings(diagnostics)
	return conversations, "", "", diagnostics
}

func missingIDShapeDiagnostic(c *gmproto.Conversation) string {
	if c == nil || c.GetType() == 0 && c.GetStatus() == 0 && len(c.GetParticipants()) == 0 && c.GetSomeKindOfGroupID().GetConversationID() == "" {
		return "missing_id_empty_proto"
	}
	if c.GetSomeKindOfGroupID().GetConversationID() != "" {
		return "missing_id_group_id_present"
	}
	if c.GetType() == gmproto.ConversationType_SMS {
		return "missing_id_sms"
	}
	if c.GetStatus() >= gmproto.ConversationStatus_ARCHIVED && c.GetStatus() <= gmproto.ConversationStatus_TRASH_FOLDER {
		return "missing_id_inactive"
	}
	others := visibleOtherParticipants(c)
	if c.GetType() == gmproto.ConversationType_RCS && c.GetStatus() == gmproto.ConversationStatus_ACTIVE && len(others) == 1 &&
		isNonPhoneIdentifierType(others[0].GetID().GetType()) && !isPhoneShaped(others[0].GetID().GetNumber()) && !isPhoneShaped(others[0].GetFormattedNumber()) {
		return "missing_id_non_phone"
	}
	for _, p := range others {
		if p.GetID().GetType() == gmproto.IdentifierType_UNKNOWN_SENDER || p.GetID().GetNumber() == "" {
			return "missing_id_unknown_sender"
		}
	}
	return "missing_id_active_rcs"
}

func conversationRefreshRPCDiagnostic(folder gmproto.ListConversationsRequest_Folder) string {
	switch folder {
	case gmproto.ListConversationsRequest_ARCHIVE:
		return "rpc_archive"
	case gmproto.ListConversationsRequest_SPAM_BLOCKED:
		return "rpc_spam"
	default:
		return "rpc_inbox"
	}
}

// addUnidentifiedConversation reports whether cloned is an exact protobuf copy of a blank-ID record already in
// buckets. Otherwise it adds cloned to buckets. Copies are compared only within their protobuf bucket.
func addUnidentifiedConversation(buckets map[string][]*gmproto.Conversation, cloned *gmproto.Conversation) bool {
	key := conversationProtoBucketKey(cloned)
	for _, existing := range buckets[key] {
		if proto.Equal(existing, cloned) {
			return true
		}
	}
	buckets[key] = append(buckets[key], cloned)
	return false
}

// dedupeExactUnidentifiedConversations keeps the first exact copy of each blank-ID record, with the scan's own
// comparison, and every identified record in page order.
func dedupeExactUnidentifiedConversations(conversations []*gmproto.Conversation) []*gmproto.Conversation {
	buckets := make(map[string][]*gmproto.Conversation)
	kept := make([]*gmproto.Conversation, 0, len(conversations))
	for _, conversation := range conversations {
		if conversation.GetConversationID() != "" {
			kept = append(kept, conversation)
			continue
		}
		cloned := cloneConversation(conversation)
		if cloned == nil {
			cloned = &gmproto.Conversation{}
		}
		if !addUnidentifiedConversation(buckets, cloned) {
			kept = append(kept, conversation)
		}
	}
	return kept
}

func cloneConversation(conversation *gmproto.Conversation) *gmproto.Conversation {
	if conversation == nil {
		return nil
	}
	cloned, _ := proto.Clone(conversation).(*gmproto.Conversation)
	return cloned
}

func conversationProtoBucketKey(conversation *gmproto.Conversation) string {
	cloned := cloneConversation(conversation)
	if cloned == nil {
		cloned = &gmproto.Conversation{}
	}
	canonicalizeConversationUnknownFields(cloned.ProtoReflect())
	encoded, _ := proto.MarshalOptions{Deterministic: true}.Marshal(cloned)
	digest := sha256.Sum256(encoded)
	return string(digest[:])
}

func canonicalizeConversationUnknownFields(message protoreflect.Message) {
	if !message.IsValid() {
		return
	}
	raw := message.GetUnknown()
	type unknownField struct {
		number protowire.Number
		raw    []byte
	}
	var fields []unknownField
	remaining := raw
	for len(remaining) > 0 {
		number, _, n := protowire.ConsumeField(remaining)
		if n < 0 {
			break
		}
		fields = append(fields, unknownField{number, remaining[:n]})
		remaining = remaining[n:]
	}
	if len(raw) > 0 {
		slices.SortStableFunc(fields, func(a, b unknownField) int {
			return cmp.Compare(a.number, b.number)
		})
		sorted := make([]byte, 0, len(raw))
		for _, field := range fields {
			sorted = append(sorted, field.raw...)
		}
		sorted = append(sorted, remaining...)
		message.SetUnknown(sorted)
	}
	message.Range(func(field protoreflect.FieldDescriptor, value protoreflect.Value) bool {
		switch {
		case field.IsMap() && field.MapValue().Message() != nil:
			value.Map().Range(func(_ protoreflect.MapKey, entry protoreflect.Value) bool {
				canonicalizeConversationUnknownFields(entry.Message())
				return true
			})
		case field.IsList() && field.Message() != nil:
			list := value.List()
			for i := 0; i < list.Len(); i++ {
				canonicalizeConversationUnknownFields(list.Get(i).Message())
			}
		case !field.IsList() && !field.IsMap() && field.Message() != nil:
			canonicalizeConversationUnknownFields(value.Message())
		}
		return true
	})
}

// beginConversationIndexRefreshFor starts a probe or scan without dropping a retained probe basis.
func (link *Link) beginConversationIndexRefreshFor(generation, streamEpoch uint64) (uint64, bool) {
	link.mu.Lock()
	defer link.mu.Unlock()
	return link.beginConversationIndexRefreshLocked(generation, streamEpoch)
}

// beginConversationScanFor starts a full scan. It drops any retained probe basis in the same critical
// section, so no basis survives into a scan that can fail. A capture during the scan finds no complete index.
func (link *Link) beginConversationScanFor(generation, streamEpoch uint64) (uint64, bool) {
	link.mu.Lock()
	defer link.mu.Unlock()
	link.clearConversationProbeBasisLocked()
	return link.beginConversationIndexRefreshLocked(generation, streamEpoch)
}

func (link *Link) beginConversationIndexRefreshLocked(generation, streamEpoch uint64) (uint64, bool) {
	if link.closed || generation != link.generation || link.runGeneration != generation || streamEpoch != link.streamEpoch || !link.hasIndexVerificationLocked() {
		return 0, false
	}
	link.invalidateConversationCompletenessLocked()
	link.indexRevision++
	return link.indexRevision, true
}

func (link *Link) indexConversationsFor(generation, streamEpoch uint64, conversations []*gmproto.Conversation) bool {
	ok := link.indexConversationsForWithoutDrain(generation, streamEpoch, conversations)
	if ok {
		link.drainAbsenceEvents()
	}
	return ok
}

func (link *Link) indexConversationsForWithoutDrain(generation, streamEpoch uint64, conversations []*gmproto.Conversation) bool {
	link.mu.Lock()
	if link.closed || generation != link.generation || link.runGeneration != generation || streamEpoch != link.streamEpoch {
		link.mu.Unlock()
		return false
	}
	link.applyConversationsLocked(conversations)
	link.transitionAbsenceBlockedLocked()
	link.mu.Unlock()
	return true
}

func (link *Link) indexConversations(conversations []*gmproto.Conversation) {
	link.mu.Lock()
	defer link.mu.Unlock()
	link.applyConversationsLocked(conversations)
}

func (link *Link) applyConversationsLocked(conversations []*gmproto.Conversation) {
	link.clearPreparedTicketLocked()
	link.indexConversationsLocked(conversations)
	link.indexRevision++
}

func (link *Link) indexConversationsLocked(conversations []*gmproto.Conversation) {
	for _, source := range conversations {
		conversation := cloneConversation(source)
		if conversation == nil || conversation.GetConversationID() == "" {
			continue
		}
		link.captureReadMarkerLocked(conversation)
		link.removeConversationLocked(conversation.GetConversationID())
		link.conversationRecords[conversation.GetConversationID()] = conversation
		others := visibleOtherParticipants(conversation)
		for _, participant := range conversation.GetParticipants() {
			if !participant.GetIsVisible() {
				continue
			}
			target := participant.GetID().GetNumber()
			if target == "" {
				continue
			}
			self := participant.GetIsMe()
			summary := conversationSummary{
				id:           conversation.GetConversationID(),
				eligible:     !self && len(others) == 1 && conversation.GetType() == gmproto.ConversationType_RCS && conversation.GetStatus() == gmproto.ConversationStatus_ACTIVE,
				self:         self,
				conversation: conversation,
			}
			link.conversationCandidates[target] = append(link.conversationCandidates[target], summary)
			link.conversationTargets[summary.id] = append(link.conversationTargets[summary.id], target)
		}
	}
}

func (link *Link) removeConversationLocked(id string) {
	for _, target := range link.conversationTargets[id] {
		summaries := link.conversationCandidates[target]
		for index := len(summaries) - 1; index >= 0; index-- {
			if summaries[index].id == id {
				summaries = append(summaries[:index], summaries[index+1:]...)
			}
		}
		if len(summaries) == 0 {
			delete(link.conversationCandidates, target)
		} else {
			link.conversationCandidates[target] = summaries
		}
	}
	delete(link.conversationTargets, id)
	delete(link.conversationRecords, id)
}

func (link *Link) replaceConversationIndexFor(generation, streamEpoch, revision uint64, conversations []*gmproto.Conversation) bool {
	return link.replaceConversationIndexForContext(context.Background(), generation, streamEpoch, revision, conversations)
}

// replaceConversationIndexForContext publishes a full scan when its generation, stream epoch, and revision are still current.
// The scan's bookkeeping shares that critical section: fullScanAt advances and any prior basis is dropped.
func (link *Link) replaceConversationIndexForContext(ctx context.Context, generation, streamEpoch, revision uint64, conversations []*gmproto.Conversation) bool {
	link.mu.Lock()
	if !link.publishConversationIndexLocked(ctx, generation, streamEpoch, revision, conversations) {
		link.mu.Unlock()
		return false
	}
	link.fullScanBlockedIDs = nil
	link.postFullScanPoisonDeferred = false
	link.poisonDeferredRetiredAt = time.Time{}
	for id, conversation := range link.conversationRecords {
		if conversationBlocksCompleteAbsence(conversation) {
			if link.fullScanBlockedIDs == nil {
				link.fullScanBlockedIDs = make(map[string]struct{})
			}
			link.fullScanBlockedIDs[id] = struct{}{}
		}
	}
	link.conversationFullScanAt = link.nowForTicketLocked()
	link.clearConversationProbeBasisLocked()
	link.mu.Unlock()
	link.drainAbsenceEvents()
	return true
}

// probeOutcome is the result of publishing one probe page.
type probeOutcome int

const (
	probeAdopted probeOutcome = iota
	probeSuperseded
	// probeExpired means the full-scan ceiling passed while the page was in flight; it counts as a miss.
	probeExpired
)

// replaceProbedConversationIndexForContext publishes a probe adoption. It applies the scan fencing and also
// requires that basis is still the retained one and inside the full-scan ceiling. A probe never advances
// fullScanAt. A successful adoption consumes the basis.
func (link *Link) replaceProbedConversationIndexForContext(ctx context.Context, generation, streamEpoch, revision uint64, basis *conversationProbeBasis, conversations []*gmproto.Conversation) probeOutcome {
	link.mu.Lock()
	if link.conversationProbeBasis != basis {
		link.mu.Unlock()
		return probeSuperseded
	}
	if !fullScanWithinCeiling(basis.fullScanAt, link.nowForTicketLocked()) {
		link.clearConversationProbeBasisLocked()
		link.mu.Unlock()
		return probeExpired
	}
	if !link.publishConversationIndexLocked(ctx, generation, streamEpoch, revision, conversations) {
		link.mu.Unlock()
		return probeSuperseded
	}
	link.clearConversationProbeBasisLocked()
	link.mu.Unlock()
	link.drainAbsenceEvents()
	return probeAdopted
}

// elapsedSince accounts for wall time advancing while the monotonic clock is suspended.
func elapsedSince(start, now time.Time) time.Duration {
	return maxElapsed(now.Sub(start), now.Round(0).Sub(start.Round(0)))
}

func maxElapsed(mono, wall time.Duration) time.Duration {
	if wall > mono {
		return wall
	}
	return mono
}

// fullScanWithinCeiling reports whether a full scan at fullScanAt is still inside conversationFullScanMaxAge at now.
// A zero or future fullScanAt is never within the ceiling.
func fullScanWithinCeiling(fullScanAt, now time.Time) bool {
	age := elapsedSince(fullScanAt, now)
	return !fullScanAt.IsZero() && age >= 0 && age < conversationFullScanMaxAge
}

// publishConversationIndexLocked rebuilds the index from conversations. The caller holds link.mu.
func (link *Link) publishConversationIndexLocked(ctx context.Context, generation, streamEpoch, revision uint64, conversations []*gmproto.Conversation) bool {
	if ctx.Err() != nil || link.closed || generation != link.generation || link.runGeneration != generation || streamEpoch != link.streamEpoch || revision != link.indexRevision || link.pendingConversationEvents != 0 || !link.hasIndexVerificationLocked() {
		return false
	}
	link.conversationCandidates = make(map[string][]conversationSummary)
	link.conversationTargets = make(map[string][]string)
	link.conversationRecords = make(map[string]*gmproto.Conversation)
	link.unidentifiedConversationRecords = nil
	for _, conversation := range conversations {
		if conversation == nil || conversation.GetConversationID() == "" {
			link.unidentifiedConversationRecords = append(link.unidentifiedConversationRecords, cloneConversation(conversation))
		}
	}
	link.indexConversationsLocked(conversations)
	link.indexRevision++
	link.conversationIndexComplete = true
	link.conversationIndexScannedAt = link.nowForTicketLocked()
	link.conversationIndexGeneration = generation
	link.conversationIndexStreamEpoch = streamEpoch
	link.conversationEvents = nil
	link.pendingRoutingUpdate = false
	link.transitionAbsenceBlockedLocked()
	return true
}

func (link *Link) postFullScanBlockedIDsLocked() map[string]struct{} {
	var blocked map[string]struct{}
	for id, conversation := range link.conversationRecords {
		if _, existed := link.fullScanBlockedIDs[id]; !existed && conversationBlocksCompleteAbsence(conversation) {
			if blocked == nil {
				blocked = make(map[string]struct{})
			}
			blocked[id] = struct{}{}
		}
	}
	return blocked
}

func (link *Link) liveAbsenceRescanAllowedLocked(now time.Time) bool {
	if link.lastLiveAbsenceRescanAt.IsZero() {
		return true
	}
	age := elapsedSince(link.lastLiveAbsenceRescanAt, now)
	return age < 0 || age >= liveUnknownRescanCooldown
}

func (link *Link) captureConversationProbeBasisLocked(retiredAt bool) *conversationProbeBasis {
	if !link.conversationIndexCurrentLocked() || len(link.conversationEvents) == 1 && link.conversationEvents[0].Code == "conversation_resync" {
		return nil
	}
	postBlocked := link.postFullScanBlockedIDsLocked()
	if len(postBlocked) > 0 {
		now := link.nowForTicketLocked()
		if link.liveAbsenceRescanAllowedLocked(now) {
			link.lastLiveAbsenceRescanAt = now
			link.postFullScanPoisonDeferred = false
			link.poisonDeferredRetiredAt = time.Time{}
			return nil
		}
	}
	records := make(map[string]*gmproto.Conversation, len(link.conversationRecords))
	for id, conversation := range link.conversationRecords {
		records[id] = cloneConversation(conversation)
	}
	var unidentified []*gmproto.Conversation
	for _, conversation := range link.unidentifiedConversationRecords {
		unidentified = append(unidentified, cloneConversation(conversation))
	}
	return &conversationProbeBasis{records: records, postFullScanBlockedIDs: postBlocked, unidentified: unidentified, generation: link.generation, capturedAt: link.nowForTicketLocked(), fullScanAt: link.conversationFullScanAt, retiredAt: retiredAt}
}

func (link *Link) conversationProbeBasisUsableLocked() bool {
	basis := link.conversationProbeBasis
	if basis == nil || basis.generation != link.generation {
		return false
	}
	now := link.nowForTicketLocked()
	if elapsedSince(basis.capturedAt, now) < 0 || !fullScanWithinCeiling(basis.fullScanAt, now) {
		return false
	}
	// A reopen that lands inside the gap keeps the basis; until the stream reopens, the gap is still open.
	return !basis.retiredAt || link.streamOpen || elapsedSince(basis.capturedAt, now) <= conversationProbeMaxGap
}

func (link *Link) clearConversationProbeBasisLocked() {
	link.conversationProbeBasis = nil
}

func (link *Link) conversationProbeMatches(basis *conversationProbeBasis, response *gmproto.ListConversationsResponse) bool {
	return classifyConversationProbeMiss(basis, response) == ""
}

// Probe miss sub-reasons. Each is emitted as a conversation_refresh code (381-389) before probe_missed.
const (
	probeMissLoadFailed               = "probe_miss_load_failed"
	probeMissEmptyPage                = "probe_miss_empty_page"
	probeMissIdentifiedMissing        = "probe_miss_identified_missing"
	probeMissIdentifiedLastMessage    = "probe_miss_identified_last_message"
	probeMissIdentifiedParticipants   = "probe_miss_identified_participants"
	probeMissIdentifiedOther          = "probe_miss_identified_other"
	probeMissUnidentifiedMissing      = "probe_miss_unidentified_missing"
	probeMissUnidentifiedMultiplicity = "probe_miss_unidentified_multiplicity"
	probeMissCeilingExpired           = "probe_miss_ceiling_expired"
)

// classifyConversationProbeMiss names the first rejected row in page order, or returns "" on a match.
func classifyConversationProbeMiss(basis *conversationProbeBasis, response *gmproto.ListConversationsResponse) string {
	return classifyConversationProbeMissIgnoring(basis, response, nil)
}

func probeMissedOnlyOnPostFullScanBlocked(basis *conversationProbeBasis, response *gmproto.ListConversationsResponse) bool {
	return basis != nil && response != nil && len(response.GetConversations()) > 0 &&
		len(basis.postFullScanBlockedIDs) > 0 &&
		classifyConversationProbeMissIgnoring(basis, response, basis.postFullScanBlockedIDs) == ""
}

func classifyConversationProbeMissIgnoring(basis *conversationProbeBasis, response *gmproto.ListConversationsResponse, ignored map[string]struct{}) string {
	conversations := response.GetConversations()
	if len(conversations) == 0 {
		if len(basis.records) == 0 && len(basis.unidentified) == 0 {
			return ""
		}
		return probeMissEmptyPage
	}
	used := make([]bool, len(basis.unidentified))
	basisUnidentified := make([]conversationCandidateRecord, len(basis.unidentified))
	for i, conversation := range basis.unidentified {
		basisUnidentified[i] = conversationCandidateRecordFor("", conversation)
	}
	for _, conversation := range conversations {
		id := conversation.GetConversationID()
		if id == "" {
			projection := conversationCandidateRecordFor("", conversation)
			matched, seen := false, false
			for i, existing := range basisUnidentified {
				if !reflect.DeepEqual(projection, existing) {
					continue
				}
				seen = true
				if !used[i] {
					used[i], matched = true, true
					break
				}
			}
			if matched {
				continue
			}
			if seen {
				return probeMissUnidentifiedMultiplicity
			}
			return probeMissUnidentifiedMissing
		}
		baseline := basis.records[id]
		if baseline == nil {
			return probeMissIdentifiedMissing
		}
		if _, ok := ignored[id]; ok {
			continue
		}
		projection := conversationCandidateRecordFor(id, conversation)
		baselineProjection := conversationCandidateRecordFor(id, baseline)
		if !reflect.DeepEqual(projection, baselineProjection) {
			return identifiedProbeDifference(projection, baselineProjection)
		}
	}
	return ""
}

// identifiedProbeDifference names how a served identified projection differs from its basis projection.
func identifiedProbeDifference(page, basis conversationCandidateRecord) string {
	if !reflect.DeepEqual(page.Participants, basis.Participants) || page.MemberDigest != basis.MemberDigest {
		return probeMissIdentifiedParticipants
	}
	page.LastMessageMS, basis.LastMessageMS = 0, 0
	if reflect.DeepEqual(page, basis) {
		return probeMissIdentifiedLastMessage
	}
	return probeMissIdentifiedOther
}

func (link *Link) probeConversations(basis *conversationProbeBasis, response *gmproto.ListConversationsResponse) []*gmproto.Conversation {
	conversations := make([]*gmproto.Conversation, 0, len(basis.records))
	indexes := make(map[string]int, len(basis.records))
	for _, conversation := range basis.records {
		if conversation != nil {
			if _, exists := indexes[conversation.GetConversationID()]; !exists {
				indexes[conversation.GetConversationID()] = len(conversations)
			}
			conversations = append(conversations, cloneConversation(conversation))
		}
	}
	for _, conversation := range response.GetConversations() {
		if conversation.GetConversationID() == "" {
			continue
		}
		if index, ok := indexes[conversation.GetConversationID()]; ok {
			conversations[index] = cloneConversation(conversation)
		}
	}
	for _, conversation := range basis.unidentified {
		conversations = append(conversations, cloneConversation(conversation))
	}
	return conversations
}

func visibleOtherParticipants(conversation *gmproto.Conversation) []*gmproto.Participant {
	var participants []*gmproto.Participant
	for _, participant := range conversation.GetParticipants() {
		if participant.GetIsVisible() && !participant.GetIsMe() {
			participants = append(participants, participant)
		}
	}
	return participants
}

func conversationBlocksCompleteAbsence(conversation *gmproto.Conversation) bool {
	if conversation == nil {
		return true
	}
	t, s := conversation.GetType(), conversation.GetStatus()
	if (t != gmproto.ConversationType_SMS && t != gmproto.ConversationType_RCS) || s < gmproto.ConversationStatus_ACTIVE || s > gmproto.ConversationStatus_TRASH_FOLDER {
		return true
	}
	classification := classifyConversation(conversation)
	if classification == conversationClassificationUnknown {
		return true
	}
	if classification != conversationClassificationUnsupported {
		return false
	}
	for _, participant := range conversation.GetParticipants() {
		if participant.GetIsVisible() && participant.GetID().GetNumber() == "" {
			return true
		}
	}
	return false
}

func (link *Link) indexBlocksCompleteAbsenceLocked() bool {
	for _, conversation := range link.conversationRecords {
		if conversationBlocksCompleteAbsence(conversation) {
			return true
		}
	}
	for _, c := range link.unidentifiedConversationRecords {
		if unidentifiedConversationBlocksCompleteAbsence(c) {
			return true
		}
	}
	return false
}

func isNonActiveRcsScope(c *gmproto.Conversation) bool {
	if c == nil {
		return false
	}
	t, s := c.GetType(), c.GetStatus()
	return (t == gmproto.ConversationType_SMS && s >= gmproto.ConversationStatus_ACTIVE && s <= gmproto.ConversationStatus_TRASH_FOLDER) ||
		(t == gmproto.ConversationType_RCS && s >= gmproto.ConversationStatus_ARCHIVED && s <= gmproto.ConversationStatus_TRASH_FOLDER)
}

func unidentifiedConversationBlocksCompleteAbsence(c *gmproto.Conversation) bool {
	if c == nil {
		return true
	}
	if isNonActiveRcsScope(c) {
		return false
	}
	if c.GetType() != gmproto.ConversationType_RCS || c.GetStatus() != gmproto.ConversationStatus_ACTIVE {
		return true
	}
	for _, p := range c.GetParticipants() {
		if p == nil {
			continue
		}
		id := p.GetID()
		if id.GetParticipantID() == "" || id.GetNumber() == "" || int32(id.GetType()) < 1 || int32(id.GetType()) > 23 || p.GetIsMe() {
			return true
		}
	}
	others := visibleOtherParticipants(c)
	if len(others) > 1 {
		return false
	}
	return len(others) != 1 || !isNonPhoneIdentifierType(others[0].GetID().GetType()) ||
		isPhoneShaped(others[0].GetID().GetNumber()) || isPhoneShaped(others[0].GetFormattedNumber())
}

type absenceEvent struct {
	generation uint64
	code       string
}

func (link *Link) transitionAbsenceBlockedLocked() {
	if !link.conversationIndexCurrentLocked() {
		return
	}
	blocked := link.indexBlocksCompleteAbsenceLocked()
	code := ""
	if !link.absenceBlockedKnown {
		link.absenceBlockedKnown, link.absenceBlocked = true, blocked
		if blocked {
			code = "absence_blocked"
		}
	} else if link.absenceBlocked != blocked {
		link.absenceBlocked = blocked
		if blocked {
			code = "absence_blocked"
		} else {
			code = "absence_clear"
		}
	}
	if code != "" {
		link.pendingAbsenceEvents = append(link.pendingAbsenceEvents, absenceEvent{generation: link.generation, code: code})
	}
}

func (link *Link) drainAbsenceEvents() {
	link.drainReadMarkers()
	link.absenceEmitMu.Lock()
	link.mu.Lock()
	events, revision := link.pendingAbsenceEvents, link.stateRevision
	link.pendingAbsenceEvents = nil
	link.mu.Unlock()
	var unmanaged []hostOutput
	for _, event := range events {
		if !isEventCode("index", event.code) {
			continue
		}
		output := hostOutput{kind: "index", code: event.code, generation: event.generation, revision: revision, requireGeneration: true, done: make(chan struct{})}
		if link.enqueueOutputNoWait(output) {
			unmanaged = append(unmanaged, output)
		}
	}
	link.absenceEmitMu.Unlock()
	for _, output := range unmanaged {
		link.deliverUnmanagedOutput(output)
	}
}

func (link *Link) currentSupportedRcsConversationLocked(id string, generation, streamEpoch uint64) *gmproto.Conversation {
	return link.supportedRcsConversationLocked(id, generation, streamEpoch, true)
}

func (link *Link) supportedRcsConversationLocked(id string, generation, streamEpoch uint64, requireDrained bool) *gmproto.Conversation {
	if id == "" || !link.conversationIndexComplete || link.conversationIndexGeneration != generation || link.conversationIndexStreamEpoch != streamEpoch || (requireDrained && link.pendingConversationEvents != 0) {
		return nil
	}
	conversation := link.conversationRecords[id]
	if conversation != nil && conversation.GetIsGroupChat() && conversation.GetType() == gmproto.ConversationType_RCS && conversation.GetStatus() == gmproto.ConversationStatus_ACTIVE && link.hasGroupsVerificationLocked() {
		return cloneConversation(conversation)
	}
	if classifyConversation(conversation) != conversationClassificationEligible {
		return nil
	}
	return cloneConversation(conversation)
}

func (link *Link) eligibleIndexedGoogleConversationCountLocked(id string, generation, streamEpoch uint64) int {
	if link.currentSupportedRcsConversationLocked(id, generation, streamEpoch) == nil {
		return 0
	}
	for _, target := range link.conversationTargets[id] {
		candidates := link.conversationCandidates[target]
		isTarget := false
		for _, candidate := range candidates {
			if candidate.id == id && candidate.eligible {
				isTarget = true
				break
			}
		}
		if !isTarget {
			continue
		}
		count := 0
		for _, candidate := range candidates {
			if candidate.eligible {
				count++
			}
		}
		return count
	}
	return 0
}

func isNonPhoneIdentifierType(t gmproto.IdentifierType) bool {
	switch t {
	case gmproto.IdentifierType_EMAIL, gmproto.IdentifierType_BOT,
		gmproto.IdentifierType_PHONE_SHORT_NO_COUNTRY, gmproto.IdentifierType_PHONE_SHORT_WITH_COUNTRY,
		gmproto.IdentifierType_PHONE_EMERGENCY, gmproto.IdentifierType_SATELLITE_ESP,
		gmproto.IdentifierType_PENPAL_BOT, gmproto.IdentifierType_ALPHA_SHORT_NO_COUNTRY,
		gmproto.IdentifierType_ALPHA_SHORT_WITH_COUNTRY:
		return true
	}
	return false
}

func isPhoneShaped(value string) bool {
	digits := 0
	for _, c := range strings.TrimSpace(value) {
		switch {
		case c >= '0' && c <= '9':
			digits++
		case c == '+' || c == '-' || c == '(' || c == ')' || c == '.' || c == ' ':
		default:
			return false
		}
	}
	return digits > 0
}

func classifyConversation(conversation *gmproto.Conversation) string {
	visibleOthers := visibleOtherParticipants(conversation)
	for _, participant := range visibleOthers {
		if participant.GetID().GetNumber() == "" {
			return conversationClassificationUnknown
		}
	}
	if len(visibleOthers) != 1 {
		for _, participant := range conversation.GetParticipants() {
			if participant.GetIsVisible() && participant.GetIsMe() {
				return conversationClassificationUnsupported
			}
		}
		if len(visibleOthers) == 0 {
			if isNonActiveRcsScope(conversation) {
				return conversationClassificationUnsupported
			}
			return conversationClassificationUnknown
		}
		return conversationClassificationUnsupported
	}
	if conversation.GetType() != gmproto.ConversationType_RCS || conversation.GetStatus() != gmproto.ConversationStatus_ACTIVE {
		return conversationClassificationUnsupported
	}
	peer := visibleOthers[0]
	if isNonPhoneIdentifierType(peer.GetID().GetType()) &&
		!isPhoneShaped(peer.GetID().GetNumber()) && !isPhoneShaped(peer.GetFormattedNumber()) {
		return conversationClassificationUnsupported
	}
	return conversationClassificationEligible
}

func conversationRoutingChanged(id string, previous, next *gmproto.Conversation) bool {
	if previous == nil {
		return true
	}
	prevRec := conversationCandidateRecordFor(id, previous)
	nextRec := conversationCandidateRecordFor(id, next)
	prevRec.LastMessageMS, nextRec.LastMessageMS = 0, 0
	return !reflect.DeepEqual(prevRec, nextRec)
}

// recordConversationEventLocked reports true when the correlation list overflowed and the index
// must be rescanned. The caller signals the host after releasing the lock.
func (link *Link) recordConversationEventLocked(id string) (resyncRequired bool) {
	if len(link.conversationEvents) == 1 && link.conversationEvents[0].Code == "conversation_resync" {
		return false
	}
	for index := range link.conversationEvents {
		if link.conversationEvents[index].GoogleConversationID == id {
			link.conversationEvents[index] = conversationEvent{Code: "conversation_updated", GoogleConversationID: id}
			return false
		}
	}
	if len(link.conversationEvents) >= conversationEventLimit {
		link.clearConversationProbeBasisLocked()
		link.invalidateConversationCompletenessLocked()
		link.indexRevision++
		link.conversationEvents = []conversationEvent{{Code: "conversation_resync"}}
		return true
	}
	link.conversationEvents = append(link.conversationEvents, conversationEvent{Code: "conversation_updated", GoogleConversationID: id})
	return false
}

func (link *Link) recordConversationEventFor(generation uint64, source libgm.StreamSource, streamEpoch uint64, conversation *gmproto.Conversation) {
	link.recordQueuedConversationEventFor(generation, source, streamEpoch, conversation, false)
}

func (link *Link) recordQueuedConversationEventFor(generation uint64, source libgm.StreamSource, streamEpoch uint64, conversation *gmproto.Conversation, pending bool) {
	if conversation == nil || conversation.GetConversationID() == "" {
		return
	}
	link.mu.Lock()
	if link.closed || generation != link.generation || streamEpoch != link.streamEpoch || !link.streamSourceMatchesLocked(source) {
		link.mu.Unlock()
		return
	}
	link.clearConversationProbeBasisLocked()
	if pending && link.pendingConversationEvents > 0 {
		link.pendingConversationEvents--
		link.signalConversationEventsDrainedLocked()
	}
	id := conversation.GetConversationID()
	previous := link.conversationRecords[id]
	previousBlocked := previous != nil && conversationBlocksCompleteAbsence(previous)
	nextBlocked := conversationBlocksCompleteAbsence(conversation)
	routingChanged := conversationRoutingChanged(id, previous, conversation)
	if routingChanged {
		link.pendingRoutingUpdate = true
	}
	link.applyConversationsLocked([]*gmproto.Conversation{conversation})
	now := link.nowForTicketLocked()
	livePoisonResync := link.conversationIndexPublishedLocked() && !previousBlocked && nextBlocked &&
		link.liveAbsenceRescanAllowedLocked(now)
	resyncRequired := false
	if livePoisonResync {
		link.lastLiveAbsenceRescanAt = now
		link.clearConversationProbeBasisLocked()
		link.invalidateConversationCompletenessLocked()
		link.indexRevision++
		link.conversationEvents = []conversationEvent{{Code: "conversation_resync"}}
		resyncRequired = true
	} else {
		resyncRequired = link.hasIndexVerificationLocked() && link.recordConversationEventLocked(id)
	}
	notifyUpdate := false
	if resyncRequired {
		link.pendingRoutingUpdate = false
	} else if link.conversationIndexCurrentLocked() && link.pendingRoutingUpdate {
		link.pendingRoutingUpdate = false
		notifyUpdate = true
	}
	link.transitionAbsenceBlockedLocked()
	link.mu.Unlock()
	if resyncRequired {
		link.emitFor(generation, "index", "stale", 0)
	} else if notifyUpdate {
		link.emitFor(generation, "conversation", "updated", 0)
	}
	link.drainAbsenceEvents()
}

func (link *Link) invalidateConversationCompletenessLocked() {
	link.clearPreparedTicketLocked()
	link.conversationIndexComplete = false
	link.conversationIndexGeneration = 0
	link.conversationIndexStreamEpoch = 0
}

func (link *Link) invalidateConversationIndexLocked() {
	link.resetConversationIndexLocked([]conversationEvent{{Code: "conversation_resync"}})
}

func (link *Link) clearConversationIndexLocked() {
	link.resetConversationIndexLocked(nil)
}

func (link *Link) resetConversationIndexLocked(events []conversationEvent) {
	link.invalidateConversationCompletenessLocked()
	link.absenceBlockedKnown, link.absenceBlocked = false, false
	link.pendingAbsenceEvents = nil
	link.pendingRoutingUpdate = false
	link.conversationCandidates = make(map[string][]conversationSummary)
	link.conversationTargets = make(map[string][]string)
	link.conversationRecords = make(map[string]*gmproto.Conversation)
	link.unidentifiedConversationRecords = nil
	link.conversationEvents = events
	link.pendingConversationEvents = 0
	link.signalConversationEventsDrainedLocked()
	link.indexRevision++
}

func (link *Link) recordSettingsFor(generation uint64, source libgm.StreamSource, streamEpoch uint64, receivedAt time.Time, event *libgm.WrappedSettings) {
	link.mu.Lock()
	if link.closed || generation != link.generation || streamEpoch != link.streamEpoch || !link.streamSourceMatchesLocked(source) {
		link.mu.Unlock()
		return
	}
	code := ""
	if event != nil && !event.IsOld && event.Settings != nil && event.Settings.GetRCSSettings() != nil {
		enabled := event.Settings.GetRCSSettings().GetShowTypingIndicators()
		if link.typingIndicators == nil || *link.typingIndicators != enabled {
			link.typingIndicators = &enabled
			if enabled {
				code = "indicators_on"
			} else {
				code = "indicators_off"
			}
		}
	}
	if event == nil || event.IsOld || event.Settings == nil || event.Settings.GetSIMCards() == nil {
		link.invalidateSettingsLocked()
	} else {
		link.settings, link.settingsAt, link.settingsStreamEpoch = event.Settings, receivedAt, streamEpoch
		link.settingsVersion++
	}
	link.mu.Unlock()
	if code != "" {
		link.emitFor(generation, "typing", code, 0)
	}
}

// recordSettingsForTest bypasses stream provenance only for package tests.
// Bare *gmproto.Settings events are invalidation-only and never establish send readiness.
func (link *Link) recordSettingsForTest(event *libgm.WrappedSettings) {
	link.mu.Lock()
	generation, streamEpoch := link.generation, link.streamEpoch
	link.mu.Unlock()
	link.recordSettingsFor(generation, libgm.StreamSource{}, streamEpoch, time.Now(), event)
}

func (link *Link) invalidateSettingsLocked() {
	link.settings, link.settingsAt, link.settingsStreamEpoch = nil, time.Time{}, 0
}
