package gmlink

import (
	"context"
	"encoding/json"
	"errors"
	"sort"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

const maxPendingReadMarkers = 4096

type markConversationReadRequest struct {
	GoogleConversationID string   `json:"google_conversation_id"`
	AcceptedLatestIDs    []string `json:"accepted_latest_ids"`
	OwnerGeneration      uint64   `json:"owner_generation"`
}

type readMarker struct {
	GoogleConversationID string `json:"google_conversation_id"`
	ReadThroughMS        int64  `json:"read_through_ms"`
}

type confirmReadMarkersRequest struct {
	OwnerGeneration uint64       `json:"owner_generation"`
	Markers         []readMarker `json:"markers"`
}

func readCode(code string) string {
	result, _ := json.Marshal(struct {
		Code string `json:"code"`
	}{code})
	return string(result)
}

// MarkConversationRead checks the current Google conversation before marking it read.
func (link *Link) MarkConversationRead(requestJSON string) (string, error) {
	var request markConversationReadRequest
	if !decodeFixedJSON(requestJSON, &request) || !validReadConversationID(request.GoogleConversationID) ||
		len(request.AcceptedLatestIDs) == 0 || len(request.AcceptedLatestIDs) > 8 {
		return readCode("rejected"), nil
	}
	for _, id := range request.AcceptedLatestIDs {
		if !validGoogleMessageID(id) || len(id) > 256 {
			return readCode("rejected"), nil
		}
	}
	link.mu.Lock()
	now := link.nowForTicketLocked()
	if link.closed || request.OwnerGeneration == 0 || request.OwnerGeneration != link.generation ||
		link.runGeneration != link.generation || link.runCtx == nil || !link.hasSendVerificationLocked() {
		link.mu.Unlock()
		return readCode("unavailable"), nil
	}
	if link.readTicketHeldLocked(now) {
		link.mu.Unlock()
		return readCode("busy"), nil
	}
	generation, epoch := link.generation, link.streamEpoch
	ctx, cancel := context.WithTimeout(link.runCtx, rcsSendDeadline)
	link.mu.Unlock()
	defer cancel()
	if !link.lockRPC(ctx) {
		return readCode("busy"), nil
	}
	defer link.rpcMu.Unlock()
	client, _, currentGeneration, currentEpoch, active := link.activeRuntime()
	if !active || generation != currentGeneration || epoch != currentEpoch {
		return readCode("unavailable"), nil
	}
	conversation, code := link.getConversation(ctx, client, request.GoogleConversationID)
	if code == "conversation_lookup_failed" {
		return readCode("unavailable"), nil
	}
	if code != "" || conversation == nil {
		return readCode("rejected"), nil
	}
	link.mu.Lock()
	supported := conversation.GetType() == gmproto.ConversationType_RCS &&
		conversation.GetStatus() == gmproto.ConversationStatus_ACTIVE &&
		((!conversation.GetIsGroupChat() && classifyConversation(conversation) == conversationClassificationEligible) ||
			(conversation.GetIsGroupChat() && link.hasGroupsVerificationLocked()))
	link.mu.Unlock()
	if !supported {
		return readCode("rejected"), nil
	}
	if !conversation.GetUnread() {
		return readCode("already_read"), nil
	}
	if conversation.GetLatestMessageID() == "" {
		return readCode("rejected"), nil
	}
	matched := false
	for _, id := range request.AcceptedLatestIDs {
		alternate := conversation.GetLatestMessageAnotherID()
		if id == conversation.GetLatestMessageID() || (alternate != nil && (id == alternate.GetMessageID() || id == alternate.GetAnotherID())) {
			matched = true
		}
	}
	if !matched {
		if conversation.GetLatestMessage().GetFromMe() != 0 {
			return readCode("not_latest_from_me"), nil
		}
		return readCode("not_latest"), nil
	}
	link.mu.Lock()
	refusal := link.readAdmissionCodeLocked(generation, epoch)
	effect := link.markRead
	if refusal == "" {
		link.reportReadThroughLocked(request.GoogleConversationID, lastMessageMillis(conversation))
	}
	link.mu.Unlock()
	if refusal != "" {
		return readCode(refusal), nil
	}
	if effect == nil {
		effect = client.MarkRead
	}
	var admissionRefusal string
	ctx = context.WithValue(ctx, sendAdmissionContextKey{}, sendAdmission(func() bool {
		link.mu.Lock()
		defer link.mu.Unlock()
		admissionRefusal = link.readAdmissionCodeLocked(generation, epoch)
		return admissionRefusal == ""
	}))
	if err := effect(ctx, request.GoogleConversationID, conversation.GetLatestMessageID()); errors.Is(err, errSendAdmissionRevoked) {
		if admissionRefusal == "" {
			admissionRefusal = "unavailable"
		}
		return readCode(admissionRefusal), nil
	} else if err != nil {
		return readCode("outcome_unknown"), nil
	}
	return readCode("marked"), nil
}

func (link *Link) readTicketHeldLocked(now time.Time) bool {
	return (link.preparedTicket != nil && now.Before(link.preparedTicket.expiresAt)) ||
		(link.preparedReactionTicket != nil && now.Before(link.preparedReactionTicket.expiresAt)) ||
		(link.preparedGroupMemberTicket != nil && now.Before(link.preparedGroupMemberTicket.expiresAt)) ||
		(link.preparedGroupRenameTicket != nil && now.Before(link.preparedGroupRenameTicket.expiresAt)) ||
		(link.nativeTicket != nil && (link.nativeTicket.expiresAt.IsZero() || now.Before(link.nativeTicket.expiresAt))) ||
		link.nativeInFlight != nil || link.sendAdmissionInFlight
}

func (link *Link) readAdmissionCodeLocked(generation, epoch uint64) string {
	if link.closed || link.generation != generation || link.runGeneration != generation ||
		link.streamEpoch != epoch || link.runCtx == nil || !link.hasSendVerificationLocked() {
		return "unavailable"
	}
	if link.readTicketHeldLocked(link.nowForTicketLocked()) {
		return "busy"
	}
	return ""
}

func validReadConversationID(id string) bool {
	return id != "" && len(id) <= maxOpaqueIDBytes && utf8.ValidString(id) && strings.IndexFunc(id, unicode.IsControl) < 0
}

func (link *Link) reportReadThroughLocked(id string, ms int64) {
	if link.reportedReadThrough == nil {
		link.reportedReadThrough = make(map[string]int64)
	}
	if ms > link.reportedReadThrough[id] {
		link.reportedReadThrough[id] = ms
	}
	if pending, ok := link.pendingReadMarkers[id]; ok && pending <= ms {
		delete(link.pendingReadMarkers, id)
	}
}

func (link *Link) captureReadMarkerLocked(conversation *gmproto.Conversation) {
	id, ms := conversation.GetConversationID(), lastMessageMillis(conversation)
	if !validReadConversationID(id) || conversation.GetType() != gmproto.ConversationType_RCS || conversation.GetStatus() != gmproto.ConversationStatus_ACTIVE ||
		conversation.GetLatestMessageID() == "" || conversation.GetUnread() || ms <= 0 ||
		ms <= link.reportedReadThrough[id] || ms <= link.pendingReadMarkers[id] {
		return
	}
	if _, exists := link.pendingReadMarkers[id]; !exists && len(link.pendingReadMarkers) >= maxPendingReadMarkers {
		return
	}
	if link.pendingReadMarkers == nil {
		link.pendingReadMarkers = make(map[string]int64)
	}
	link.pendingReadMarkers[id] = ms
	link.readMarkersDirty = true
}

func (link *Link) drainReadMarkers() {
	link.mu.Lock()
	dirty, generation := link.readMarkersDirty, link.generation
	link.readMarkersDirty = false
	link.mu.Unlock()
	if dirty {
		link.emitFor(generation, "read", "markers", 0)
	}
}

// PendingConversationReadMarkers returns a bounded non-destructive snapshot.
func (link *Link) PendingConversationReadMarkers() (string, error) {
	link.mu.Lock()
	defer link.mu.Unlock()
	if link.closed {
		return readCode("unavailable"), nil
	}
	ids := make([]string, 0, len(link.pendingReadMarkers))
	for id := range link.pendingReadMarkers {
		ids = append(ids, id)
	}
	sort.Strings(ids)
	markers := make([]readMarker, 0, 64)
	for _, id := range ids {
		if len(markers) == 64 {
			break
		}
		candidate := append(markers, readMarker{id, link.pendingReadMarkers[id]})
		encoded, _ := json.Marshal(confirmReadMarkersRequest{OwnerGeneration: link.generation, Markers: candidate})
		if len(encoded) > 16384 {
			break
		}
		markers = candidate
	}
	more := len(markers) < len(ids)
	encoded, _ := json.Marshal(struct {
		Code       string       `json:"code"`
		Generation uint64       `json:"generation"`
		Markers    []readMarker `json:"markers"`
		More       bool         `json:"more"`
	}{"ok", link.generation, markers, more})
	return string(encoded), nil
}

// ConfirmConversationReadMarkers acknowledges markers that core accepted.
func (link *Link) ConfirmConversationReadMarkers(requestJSON string) (string, error) {
	var request confirmReadMarkersRequest
	if !decodeFixedJSON(requestJSON, &request) || request.OwnerGeneration == 0 || request.Markers == nil || len(request.Markers) > 64 {
		return readCode("rejected"), nil
	}
	for _, marker := range request.Markers {
		if !validReadConversationID(marker.GoogleConversationID) || marker.ReadThroughMS <= 0 {
			return readCode("rejected"), nil
		}
	}
	link.mu.Lock()
	defer link.mu.Unlock()
	if link.closed || request.OwnerGeneration != link.generation {
		return readCode("unavailable"), nil
	}
	for _, marker := range request.Markers {
		if pending, ok := link.pendingReadMarkers[marker.GoogleConversationID]; ok && pending <= marker.ReadThroughMS {
			link.reportReadThroughLocked(marker.GoogleConversationID, pending)
		}
	}
	return readCode("ok"), nil
}
