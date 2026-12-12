package gmlink

import (
	"context"
	"errors"
	"time"
	"unicode/utf8"

	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
	"google.golang.org/protobuf/proto"
)

const (
	maxGroupMemberChangeJSONBytes = 2048
	groupMemberChangeTimeout      = 20 * time.Second
	// groupMemberAddLimit caps the others in a group an add may join: the send path's recipient cap.
	groupMemberAddLimit = 20
	// groupMemberMinOthersToRemove keeps at least two other members after a removal.
	groupMemberMinOthersToRemove = 3
)

// groupMemberChangeRequest is the JSON the phone sends to prepare or commit one add or remove.
type groupMemberChangeRequest struct {
	RequestID            string `json:"request_id"`
	GoogleConversationID string `json:"google_conversation_id"`
	Action               string `json:"action"`
	Member               string `json:"member"`
	MemberDigest         string `json:"member_digest"`
	OwnerGeneration      uint64 `json:"owner_generation"`
}

// groupMemberRPC is the single membership request a prepared change may send. Exactly one field is set.
type groupMemberRPC struct {
	add    *gmproto.AddParticipantToRCSGroupRequest
	remove *gmproto.RemoveParticipantFromRCSGroupRequest
}

func (rpc groupMemberRPC) matches(other groupMemberRPC) bool {
	return proto.Equal(rpc.add, other.add) && proto.Equal(rpc.remove, other.remove)
}

type preparedGroupMemberTicket struct {
	expiresAt    time.Time
	generation   uint64
	streamEpoch  uint64
	revision     uint64
	request      groupMemberChangeRequest
	rpc          groupMemberRPC
	conversation *gmproto.Conversation
}

// PrepareGroupMemberChange validates one add or remove of an existing RCS group member without sending it.
func (link *Link) PrepareGroupMemberChange(requestJSON string) (string, error) {
	request, ok := decodeGroupMemberChangeRequest(requestJSON)
	if !ok {
		return groupMemberJSON("invalid_request"), nil
	}

	link.mu.Lock()
	defer link.mu.Unlock()
	now := link.nowForTicketLocked()
	link.expireNativeTicketLocked(now)
	if link.sendTicketHeldLocked(now) {
		return groupMemberJSON("busy"), nil
	}
	if link.closed || request.OwnerGeneration != link.generation || link.runGeneration != link.generation ||
		!link.hasSendVerificationLocked() || !link.hasGroupsVerificationLocked() || !link.conversationIndexCurrentLocked() {
		return groupMemberJSON("rejected"), nil
	}
	conversation := link.currentSupportedRcsConversationLocked(request.GoogleConversationID, link.generation, link.streamEpoch)
	if conversation == nil {
		return groupMemberJSON("rejected"), nil
	}
	if groupMemberDigest(conversation) != request.MemberDigest {
		return groupMemberJSON("members_changed"), nil
	}
	rpc, code := groupMemberRPCFor(conversation, link.settings, request)
	if code != "" {
		return groupMemberJSON(code), nil
	}
	link.preparedGroupMemberTicket = &preparedGroupMemberTicket{
		expiresAt: now.Add(preparedRcsTicketTTL), generation: link.generation, streamEpoch: link.streamEpoch,
		revision: link.indexRevision, request: request, rpc: rpc, conversation: cloneConversation(conversation),
	}
	return groupMemberJSON("prepared"), nil
}

// CommitPreparedGroupMemberChange consumes a prepared change before its one membership RPC. A fresh
// conversation read must still prove the prepared record before that RPC is sent.
func (link *Link) CommitPreparedGroupMemberChange(requestJSON string) (string, error) {
	request, ok := decodeGroupMemberChangeRequest(requestJSON)
	if !ok {
		return groupMemberJSON("rejected"), nil
	}

	link.mu.Lock()
	now := link.nowForTicketLocked()
	ticket := link.preparedGroupMemberTicket
	if ticket == nil || ticket.request != request {
		link.mu.Unlock()
		return groupMemberJSON("rejected"), nil
	}
	link.preparedGroupMemberTicket = nil
	if !now.Before(ticket.expiresAt) {
		link.mu.Unlock()
		return groupMemberJSON("expired"), nil
	}
	link.sendAdmissionInFlight = true
	if link.runCtx == nil {
		link.sendAdmissionInFlight = false
		link.mu.Unlock()
		return groupMemberJSON("rejected"), nil
	}
	operationCtx, operationCancel := context.WithTimeout(link.runCtx, groupMemberChangeTimeout)
	link.mu.Unlock()
	defer operationCancel()
	defer func() {
		link.mu.Lock()
		link.sendAdmissionInFlight = false
		link.mu.Unlock()
	}()

	if !link.lockRPC(operationCtx) {
		return groupMemberJSON("rejected"), nil
	}
	defer link.rpcMu.Unlock()
	client, _, generation, streamEpoch, active := link.activeRuntime()
	if !active || generation != ticket.generation || streamEpoch != ticket.streamEpoch {
		return groupMemberJSON("rejected"), nil
	}
	if state := link.groupMemberTicketFence(ticket); state != "" {
		return groupMemberJSON(state), nil
	}
	fetched, code := link.getConversation(operationCtx, client, ticket.request.GoogleConversationID)
	if code != "" || !sameSendAuthority(fetched, ticket.conversation) || groupMemberDigest(fetched) != ticket.request.MemberDigest {
		return groupMemberJSON("rejected"), nil
	}
	if state := link.groupMemberTicketFence(ticket); state != "" {
		return groupMemberJSON(state), nil
	}
	link.mu.Lock()
	rpc, code := groupMemberRPCFor(fetched, link.settings, ticket.request)
	addRPC, removeRPC := link.addParticipantToRCSGroup, link.removeParticipantFromRCSGroup
	link.mu.Unlock()
	if code != "" {
		return groupMemberJSON("rejected"), nil
	}
	if addRPC == nil {
		addRPC = client.AddParticipantToRCSGroup
	}
	if removeRPC == nil {
		removeRPC = client.RemoveParticipantFromRCSGroup
	}

	ctx, cancel := context.WithCancel(operationCtx)
	ctx = context.WithValue(ctx, sendAdmissionContextKey{}, sendAdmission(func() bool { return link.groupMemberAdmissionCurrent(ticket) }))
	var outcome string
	if rpc.add != nil {
		response, err := addRPC(ctx, rpc.add)
		outcome = addParticipantOutcome(operationCtx, response, err)
	} else {
		response, err := removeRPC(ctx, rpc.remove)
		outcome = removeParticipantOutcome(operationCtx, response, err)
	}
	cancel()
	return groupMemberJSON(outcome), nil
}

// addParticipantOutcome maps Google's add reply. Only an explicit SUCCESS is done and FAILURE is not_done.
// An admission revocation is rejected: the transport refused the request before dispatch, so it is a
// pre-dispatch refusal and not an uncertain outcome. After dispatch, an error, a nil reply, an unknown status
// or an expired context is outcome_unknown.
func addParticipantOutcome(ctx context.Context, response *gmproto.AddParticipantToRCSGroupResponse, err error) string {
	if errors.Is(err, errSendAdmissionRevoked) {
		return "rejected"
	}
	if err != nil || response == nil || ctx.Err() != nil {
		return "outcome_unknown"
	}
	switch response.GetStatus() {
	case gmproto.AddParticipantToRCSGroupResponse_SUCCESS:
		return "done"
	case gmproto.AddParticipantToRCSGroupResponse_FAILURE:
		return "not_done"
	}
	return "outcome_unknown"
}

// removeParticipantOutcome maps Google's remove reply. Only an explicit SUCCESS is done. An admission revocation
// is rejected as for add, and every other dispatched outcome (error, nil, zero or other result, expired context)
// is outcome_unknown.
func removeParticipantOutcome(ctx context.Context, response *gmproto.RemoveParticipantFromRCSGroupResponse, err error) string {
	if errors.Is(err, errSendAdmissionRevoked) {
		return "rejected"
	}
	if err != nil || response == nil || ctx.Err() != nil {
		return "outcome_unknown"
	}
	if response.GetResult() == gmproto.RemoveParticipantFromRCSGroupResponse_SUCCESS {
		return "done"
	}
	return "outcome_unknown"
}

// groupMemberTicketFence reports why a prepared change may not commit now: "" when it may, "expired"
// once its TTL has passed, and "rejected" when the generation, stream, index or verification moved.
func (link *Link) groupMemberTicketFence(ticket *preparedGroupMemberTicket) string {
	link.mu.Lock()
	defer link.mu.Unlock()
	return link.groupMemberTicketFenceLocked(ticket)
}

// groupMemberTicketFenceLocked is groupMemberTicketFence for a caller that already holds link.mu.
func (link *Link) groupMemberTicketFenceLocked(ticket *preparedGroupMemberTicket) string {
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

// groupMemberAdmissionCurrent is the transport check: the membership request may leave the phone only while
// the fence and the indexed record still agree with the prepared request. The fence and the record read share
// one lock region, as reactionAdmissionCurrent does, so no index update can land between them. The revision
// is compared again after the read, so a change at any point inside the region refuses the request.
func (link *Link) groupMemberAdmissionCurrent(ticket *preparedGroupMemberTicket) bool {
	link.mu.Lock()
	defer link.mu.Unlock()
	if link.groupMemberTicketFenceLocked(ticket) != "" {
		return false
	}
	if pause := link.groupMemberAdmissionPause; pause != nil {
		pause()
	}
	current := link.currentSupportedRcsConversationLocked(ticket.request.GoogleConversationID, ticket.generation, ticket.streamEpoch)
	rpc, code := groupMemberRPCFor(current, link.settings, ticket.request)
	return link.indexRevision == ticket.revision && code == "" && sameSendAuthority(current, ticket.conversation) && rpc.matches(ticket.rpc)
}

// isLiveEditableRCSGroup reports whether conversation is the active, writable, auto-send RCS group with the given
// Google ID. Membership changes and group renames both require it.
func isLiveEditableRCSGroup(conversation *gmproto.Conversation, googleConversationID string) bool {
	return conversation != nil && conversation.GetConversationID() == googleConversationID && conversation.GetIsGroupChat() &&
		conversation.GetType() == gmproto.ConversationType_RCS && conversation.GetStatus() == gmproto.ConversationStatus_ACTIVE &&
		!conversation.GetReadOnly() && conversation.GetSendMode() == gmproto.ConversationSendMode_SEND_MODE_AUTO
}

// groupMemberRPCFor builds the membership request for a change, or returns the refusal code that admission gives.
// The member must be canonical; participants are compared by canonical visible number, never by Google ID.
func groupMemberRPCFor(conversation *gmproto.Conversation, settings *gmproto.Settings, request groupMemberChangeRequest) (groupMemberRPC, string) {
	if !isLiveEditableRCSGroup(conversation, request.GoogleConversationID) {
		return groupMemberRPC{}, "rejected"
	}
	if groupMemberMatches(conversation.GetParticipants(), request.Member, true) > 0 {
		return groupMemberRPC{}, "rejected"
	}
	others := visibleOtherParticipants(conversation)
	matches := groupMemberMatches(others, request.Member, false)
	switch request.Action {
	case "add":
		if matches > 0 {
			return groupMemberRPC{}, "already_member"
		}
		simPayload := reactionSIMPayload(conversation, settings)
		if len(others) >= groupMemberAddLimit || simPayload == nil {
			return groupMemberRPC{}, "rejected"
		}
		return groupMemberRPC{add: &gmproto.AddParticipantToRCSGroupRequest{
			ConversationID: request.GoogleConversationID,
			Participant:    &gmproto.ContactNumber{MysteriousInt: 2, Number: request.Member, Number2: request.Member},
			SIMPayload:     simPayload,
		}}, ""
	case "remove":
		if matches == 0 {
			return groupMemberRPC{}, "not_member"
		}
		if matches > 1 || len(others) < groupMemberMinOthersToRemove {
			return groupMemberRPC{}, "rejected"
		}
		// A nested reference that names another conversation would send the removal somewhere the verified
		// record does not describe. The top-level ID is verified; the nested one must agree with it.
		if nested := conversation.GetSomeKindOfGroupID().GetConversationID(); nested != "" && nested != request.GoogleConversationID {
			return groupMemberRPC{}, "rejected"
		}
		return groupMemberRPC{remove: &gmproto.RemoveParticipantFromRCSGroupRequest{
			ConversationRef: groupMemberRef(conversation),
			Participant:     proto.Clone(groupMemberParticipantID(others, request.Member)).(*gmproto.SmallInfo),
		}}, ""
	}
	return groupMemberRPC{}, "rejected"
}

// groupMemberMatches counts participants whose canonical number is member. The self participant is
// counted only when self is true, so a self match can be refused before the action is considered.
func groupMemberMatches(participants []*gmproto.Participant, member string, self bool) int {
	count := 0
	for _, participant := range participants {
		if participant.GetIsMe() != self {
			continue
		}
		if address, ok := canonicalGoogleNumber(participant.GetID().GetNumber(), participant.GetFormattedNumber()); ok && address == member {
			count++
		}
	}
	return count
}

// groupMemberParticipantID returns the SmallInfo of the one participant whose canonical number is member.
// The caller has already established exactly one match.
func groupMemberParticipantID(others []*gmproto.Participant, member string) *gmproto.SmallInfo {
	for _, participant := range others {
		if address, ok := canonicalGoogleNumber(participant.GetID().GetNumber(), participant.GetFormattedNumber()); ok && address == member {
			return participant.GetID()
		}
	}
	return nil
}

func groupMemberRef(conversation *gmproto.Conversation) *gmproto.SomeKindOfGroupID {
	if ref := conversation.GetSomeKindOfGroupID(); ref != nil {
		return proto.Clone(ref).(*gmproto.SomeKindOfGroupID)
	}
	return &gmproto.SomeKindOfGroupID{ConversationID: conversation.GetConversationID()}
}

func decodeGroupMemberChangeRequest(input string) (groupMemberChangeRequest, bool) {
	var request groupMemberChangeRequest
	if !utf8.ValidString(input) || !decodeFixedJSON(input, &request) || request.RequestID == "" || len(request.RequestID) > maxOpaqueIDBytes ||
		request.GoogleConversationID == "" || len(request.GoogleConversationID) > maxOpaqueIDBytes ||
		(request.Action != "add" && request.Action != "remove") || !validGroupMemberAddress(request.Member) ||
		!boundedGroupString(request.MemberDigest) || request.OwnerGeneration == 0 {
		return groupMemberChangeRequest{}, false
	}
	return request, true
}

// validGroupMemberAddress accepts only the canonical E.164 form the core sends.
func validGroupMemberAddress(member string) bool {
	address, ok := canonicalGoogleNumber(member, "")
	return ok && address == member
}

func groupMemberJSON(code string) string { return `{"code":"` + code + `"}` }
