package gmlink

import (
	"context"
	"errors"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

const (
	maxGroupRenameJSONBytes = 2048
	groupRenameTimeout      = 20 * time.Second
	// maxGroupRenameRunes and maxGroupRenameBytes match the core's stored conversation name limits.
	maxGroupRenameRunes = 100
	maxGroupRenameBytes = 256
)

// groupRenameRequest is the JSON the phone sends to prepare or commit one shared group rename.
type groupRenameRequest struct {
	RequestID            string `json:"request_id"`
	GoogleConversationID string `json:"google_conversation_id"`
	Name                 string `json:"name"`
	OwnerGeneration      uint64 `json:"owner_generation"`
}

type preparedGroupRenameTicket struct {
	expiresAt    time.Time
	generation   uint64
	streamEpoch  uint64
	revision     uint64
	request      groupRenameRequest
	conversation *gmproto.Conversation
}

// PrepareGroupRename validates one shared rename of a live RCS group without sending it.
func (link *Link) PrepareGroupRename(requestJSON string) (string, error) {
	request, ok := decodeGroupRenameRequest(requestJSON)
	if !ok {
		return groupRenameJSON("invalid_request"), nil
	}

	link.mu.Lock()
	defer link.mu.Unlock()
	now := link.nowForTicketLocked()
	link.expireNativeTicketLocked(now)
	if link.sendTicketHeldLocked(now) {
		return groupRenameJSON("busy"), nil
	}
	if link.closed || request.OwnerGeneration != link.generation || link.runGeneration != link.generation ||
		!link.hasSendVerificationLocked() || !link.hasGroupsVerificationLocked() || !link.conversationIndexCurrentLocked() {
		return groupRenameJSON("rejected"), nil
	}
	conversation := link.currentSupportedRcsConversationLocked(request.GoogleConversationID, link.generation, link.streamEpoch)
	if !isLiveEditableRCSGroup(conversation, request.GoogleConversationID) {
		return groupRenameJSON("rejected"), nil
	}
	link.preparedGroupRenameTicket = &preparedGroupRenameTicket{
		expiresAt: now.Add(preparedRcsTicketTTL), generation: link.generation, streamEpoch: link.streamEpoch,
		revision: link.indexRevision, request: request, conversation: cloneConversation(conversation),
	}
	return groupRenameJSON("prepared"), nil
}

// CommitPreparedGroupRename consumes a prepared rename before its one RENAME_GROUP RPC. A fresh conversation
// read must still prove the prepared record before that RPC is sent.
func (link *Link) CommitPreparedGroupRename(requestJSON string) (string, error) {
	request, ok := decodeGroupRenameRequest(requestJSON)
	if !ok {
		return groupRenameJSON("rejected"), nil
	}

	link.mu.Lock()
	now := link.nowForTicketLocked()
	ticket := link.preparedGroupRenameTicket
	if ticket == nil || ticket.request != request {
		link.mu.Unlock()
		return groupRenameJSON("rejected"), nil
	}
	link.preparedGroupRenameTicket = nil
	if !now.Before(ticket.expiresAt) {
		link.mu.Unlock()
		return groupRenameJSON("expired"), nil
	}
	link.sendAdmissionInFlight = true
	if link.runCtx == nil {
		link.sendAdmissionInFlight = false
		link.mu.Unlock()
		return groupRenameJSON("rejected"), nil
	}
	operationCtx, operationCancel := context.WithTimeout(link.runCtx, groupRenameTimeout)
	link.mu.Unlock()
	defer operationCancel()
	defer func() {
		link.mu.Lock()
		link.sendAdmissionInFlight = false
		link.mu.Unlock()
	}()

	if !link.lockRPC(operationCtx) {
		return groupRenameJSON("rejected"), nil
	}
	defer link.rpcMu.Unlock()
	client, _, generation, streamEpoch, active := link.activeRuntime()
	if !active || generation != ticket.generation || streamEpoch != ticket.streamEpoch {
		return groupRenameJSON("rejected"), nil
	}
	if state := link.groupRenameTicketFence(ticket); state != "" {
		return groupRenameJSON(state), nil
	}
	fetched, code := link.getConversation(operationCtx, client, ticket.request.GoogleConversationID)
	if code != "" || !sameSendAuthority(fetched, ticket.conversation) || !isLiveEditableRCSGroup(fetched, ticket.request.GoogleConversationID) {
		return groupRenameJSON("rejected"), nil
	}
	if state := link.groupRenameTicketFence(ticket); state != "" {
		return groupRenameJSON(state), nil
	}
	link.mu.Lock()
	renameRPC := link.renameRCSGroup
	link.mu.Unlock()
	if renameRPC == nil {
		renameRPC = client.RenameRCSGroup
	}

	ctx, cancel := context.WithCancel(operationCtx)
	ctx = context.WithValue(ctx, sendAdmissionContextKey{}, sendAdmission(func() bool { return link.groupRenameAdmissionCurrent(ticket) }))
	response, err := renameRPC(ctx, ticket.request.GoogleConversationID, ticket.request.Name)
	cancel()
	return groupRenameJSON(groupRenameOutcome(operationCtx, response, err)), nil
}

// groupRenameOutcome maps the rename reply. Only an explicit success is done. An admission revocation is
// rejected because the transport refused the request before dispatch. Every other dispatched outcome is
// outcome_unknown.
func groupRenameOutcome(ctx context.Context, response *gmproto.UpdateConversationResponse, err error) string {
	if errors.Is(err, errSendAdmissionRevoked) {
		return "rejected"
	}
	if err == nil && response != nil && response.GetSuccess() && ctx.Err() == nil {
		return "done"
	}
	return "outcome_unknown"
}

// groupRenameTicketFence reports why a prepared rename may not commit now: "" when it may, "expired"
// once its TTL has passed, and "rejected" when the generation, stream, index or verification moved.
func (link *Link) groupRenameTicketFence(ticket *preparedGroupRenameTicket) string {
	link.mu.Lock()
	defer link.mu.Unlock()
	return link.groupRenameTicketFenceLocked(ticket)
}

// groupRenameTicketFenceLocked is groupRenameTicketFence for a caller that already holds link.mu.
func (link *Link) groupRenameTicketFenceLocked(ticket *preparedGroupRenameTicket) string {
	if link.closed || link.generation != ticket.generation || link.runGeneration != ticket.generation || link.streamEpoch != ticket.streamEpoch ||
		link.indexRevision != ticket.revision || !link.hasSendVerificationLocked() || !link.hasGroupsVerificationLocked() ||
		!link.conversationIndexCurrentLocked() {
		return "rejected"
	}
	if !link.nowForTicketLocked().Before(ticket.expiresAt) {
		return "expired"
	}
	return ""
}

// groupRenameAdmissionCurrent is the transport check: the rename may leave the phone only while the fence and the
// indexed record still agree with the prepared request. Both reads share one lock region.
func (link *Link) groupRenameAdmissionCurrent(ticket *preparedGroupRenameTicket) bool {
	link.mu.Lock()
	defer link.mu.Unlock()
	if link.groupRenameTicketFenceLocked(ticket) != "" {
		return false
	}
	current := link.currentSupportedRcsConversationLocked(ticket.request.GoogleConversationID, ticket.generation, ticket.streamEpoch)
	return isLiveEditableRCSGroup(current, ticket.request.GoogleConversationID) && sameSendAuthority(current, ticket.conversation)
}

func decodeGroupRenameRequest(input string) (groupRenameRequest, bool) {
	var request groupRenameRequest
	if !utf8.ValidString(input) || !decodeFixedJSON(input, &request) || request.RequestID == "" || len(request.RequestID) > maxOpaqueIDBytes ||
		request.GoogleConversationID == "" || len(request.GoogleConversationID) > maxOpaqueIDBytes ||
		!validGroupRenameName(request.Name) || request.OwnerGeneration == 0 {
		return groupRenameRequest{}, false
	}
	return request, true
}

// validGroupRenameName accepts only the canonical stored form the core writes: non-empty, trimmed, with
// single ASCII spaces between words, no control, bidi or zero-width characters, and within the length limits.
func validGroupRenameName(name string) bool {
	if name == "" || !utf8.ValidString(name) || strings.TrimSpace(name) != name || strings.Contains(name, "  ") ||
		utf8.RuneCountInString(name) > maxGroupRenameRunes || len(name) > maxGroupRenameBytes {
		return false
	}
	for _, r := range name {
		if unicode.Is(unicode.Cc, r) || isBidiControl(r) || isZeroWidth(r) || (r != ' ' && unicode.IsSpace(r)) {
			return false
		}
	}
	return true
}

func isBidiControl(r rune) bool {
	switch {
	case r == '\u061c', r == '\u200e', r == '\u200f':
		return true
	case r >= '\u202a' && r <= '\u202e':
		return true
	case r >= '\u2066' && r <= '\u2069':
		return true
	}
	return false
}

func isZeroWidth(r rune) bool {
	return (r >= '\u200b' && r <= '\u200d') || r == '\ufeff'
}

func groupRenameJSON(code string) string { return `{"code":"` + code + `"}` }
