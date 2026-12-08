package gmlink

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
	"google.golang.org/protobuf/proto"
)

const (
	groupMemberGroupID   = "synthetic-group"
	groupMemberSelf      = "+12025550101"
	groupMemberRequestID = "member-request"
	groupMemberAddTarget = "+12025550105"
	groupMemberRemoveAt  = "+12025550103"
)

var groupMemberNumbers = []string{"+12025550102", "+12025550103", "+12025550104"}

// numberedMembers returns count distinct canonical numbers.
func numberedMembers(count int) []string {
	numbers := make([]string, count)
	for index := range numbers {
		numbers[index] = fmt.Sprintf("+1202%06d", index)
	}
	return numbers
}

// groupMemberConversation is a synthetic RCS group: the self participant and one visible member per number.
func groupMemberConversation(numbers ...string) *gmproto.Conversation {
	participant := func(id, number string, isMe bool) *gmproto.Participant {
		return &gmproto.Participant{IsMe: isMe, IsVisible: true, ID: &gmproto.SmallInfo{ParticipantID: id, Number: number}}
	}
	participants := []*gmproto.Participant{participant("self", groupMemberSelf, true)}
	for index, number := range numbers {
		participants = append(participants, participant(fmt.Sprintf("member-%d", index), number, false))
	}
	return &gmproto.Conversation{
		ConversationID: groupMemberGroupID, IsGroupChat: true, Name: "Weekend",
		Type: gmproto.ConversationType_RCS, Status: gmproto.ConversationStatus_ACTIVE,
		SendMode: gmproto.ConversationSendMode_SEND_MODE_AUTO, DefaultOutgoingID: "synthetic-outgoing",
		Participants: participants,
	}
}

// groupMemberFixture links a fake phone whose only conversation is the group and indexes it.
func groupMemberFixture(t *testing.T, group *gmproto.Conversation) (*Link, *phoneFixture, func()) {
	t.Helper()
	link, phone, cleanup, _, _ := preparedRcsFixtureWithPhone(t)
	phone.mu.Lock()
	phone.conversations = []*gmproto.Conversation{group}
	phone.mu.Unlock()
	if result := link.RefreshConversationIndex(); result != `{"code":"ok","index":"scanned"}` {
		cleanup()
		t.Fatal(result)
	}
	return link, phone, cleanup
}

func groupMemberRequestWith(generation int64, action, member, digest string) string {
	return fmt.Sprintf(`{"request_id":%q,"google_conversation_id":%q,"action":%q,"member":%q,"member_digest":%q,"owner_generation":%d}`,
		groupMemberRequestID, groupMemberGroupID, action, member, digest, generation)
}

func groupMemberCode(t *testing.T, link *Link, call func(*Link, string) (string, error), request string) string {
	t.Helper()
	result, err := call(link, request)
	if err != nil {
		t.Fatal(err)
	}
	return decodeSendCode(t, result)
}

func prepareGroupMember(t *testing.T, link *Link, request string) string {
	t.Helper()
	return groupMemberCode(t, link, (*Link).PrepareGroupMemberChange, request)
}

func commitGroupMember(t *testing.T, link *Link, request string) string {
	t.Helper()
	return groupMemberCode(t, link, (*Link).CommitPreparedGroupMemberChange, request)
}

func prepareReaction(t *testing.T, link *Link, request string) string {
	t.Helper()
	result, err := link.PrepareReaction(request)
	if err != nil {
		t.Fatal(err)
	}
	return decodeSendCode(t, result)
}

// membershipCounter replaces both membership RPCs with fakes and counts what reaches them.
func membershipCounter(link *Link, add func(*gmproto.AddParticipantToRCSGroupRequest) (*gmproto.AddParticipantToRCSGroupResponse, error), remove func(*gmproto.RemoveParticipantFromRCSGroupRequest) (*gmproto.RemoveParticipantFromRCSGroupResponse, error)) *int {
	calls := new(int)
	link.addParticipantToRCSGroup = func(_ context.Context, request *gmproto.AddParticipantToRCSGroupRequest) (*gmproto.AddParticipantToRCSGroupResponse, error) {
		*calls++
		return add(request)
	}
	link.removeParticipantFromRCSGroup = func(_ context.Context, request *gmproto.RemoveParticipantFromRCSGroupRequest) (*gmproto.RemoveParticipantFromRCSGroupResponse, error) {
		*calls++
		return remove(request)
	}
	return calls
}

func unexpectedAdd(t *testing.T) func(*gmproto.AddParticipantToRCSGroupRequest) (*gmproto.AddParticipantToRCSGroupResponse, error) {
	return func(*gmproto.AddParticipantToRCSGroupRequest) (*gmproto.AddParticipantToRCSGroupResponse, error) {
		t.Error("unexpected add RPC")
		return nil, errors.New("unexpected")
	}
}

func unexpectedRemove(t *testing.T) func(*gmproto.RemoveParticipantFromRCSGroupRequest) (*gmproto.RemoveParticipantFromRCSGroupResponse, error) {
	return func(*gmproto.RemoveParticipantFromRCSGroupRequest) (*gmproto.RemoveParticipantFromRCSGroupResponse, error) {
		t.Error("unexpected remove RPC")
		return nil, errors.New("unexpected")
	}
}

func checkGroupMemberAddPayload(t *testing.T, request *gmproto.AddParticipantToRCSGroupRequest, member string) {
	t.Helper()
	participant := request.GetParticipant()
	if request.GetConversationID() != groupMemberGroupID || participant.GetNumber() != member || participant.GetNumber2() != member ||
		participant.GetMysteriousInt() != 2 || request.GetSIMPayload() == nil || request.GetUnknownBool6() {
		t.Fatalf("add payload = %v", request)
	}
}

func checkGroupMemberRemovePayload(t *testing.T, request *gmproto.RemoveParticipantFromRCSGroupRequest, participantID string) {
	t.Helper()
	if request.GetConversationRef().GetConversationID() != groupMemberGroupID || request.GetParticipant().GetParticipantID() != participantID {
		t.Fatalf("remove payload = %v", request)
	}
}

func TestGroupMemberChangeCommitsOnceAndMapsReplies(t *testing.T) {
	for _, test := range []struct {
		name   string
		action string
		add    *gmproto.AddParticipantToRCSGroupResponse
		remove *gmproto.RemoveParticipantFromRCSGroupResponse
		err    error
		want   string
	}{
		{"add success", "add", &gmproto.AddParticipantToRCSGroupResponse{Status: gmproto.AddParticipantToRCSGroupResponse_SUCCESS}, nil, nil, "done"},
		{"add failure", "add", &gmproto.AddParticipantToRCSGroupResponse{Status: gmproto.AddParticipantToRCSGroupResponse_FAILURE}, nil, nil, "not_done"},
		{"add unknown status", "add", &gmproto.AddParticipantToRCSGroupResponse{Status: gmproto.AddParticipantToRCSGroupResponse_UNKNOWN_STATUS_3}, nil, nil, "outcome_unknown"},
		{"add zero status", "add", &gmproto.AddParticipantToRCSGroupResponse{Status: gmproto.AddParticipantToRCSGroupResponse_UNKNOWN_STATUS}, nil, nil, "outcome_unknown"},
		{"add transport error", "add", nil, nil, errors.New("synthetic"), "outcome_unknown"},
		{"add timeout", "add", nil, nil, context.DeadlineExceeded, "outcome_unknown"},
		{"add decode error", "add", nil, nil, errors.New("proto: cannot parse invalid wire-format data"), "outcome_unknown"},
		{"add nil response", "add", nil, nil, nil, "outcome_unknown"},
		{"remove success", "remove", nil, &gmproto.RemoveParticipantFromRCSGroupResponse{Result: gmproto.RemoveParticipantFromRCSGroupResponse_SUCCESS}, nil, "done"},
		{"remove other result", "remove", nil, &gmproto.RemoveParticipantFromRCSGroupResponse{Result: gmproto.RemoveParticipantFromRCSGroupResponse_UNKNOWN_RESULT_2}, nil, "outcome_unknown"},
		{"remove zero result", "remove", nil, &gmproto.RemoveParticipantFromRCSGroupResponse{Result: gmproto.RemoveParticipantFromRCSGroupResponse_UNKNOWN_RESULT}, nil, "outcome_unknown"},
		{"remove transport error", "remove", nil, nil, errors.New("synthetic"), "outcome_unknown"},
		{"remove timeout", "remove", nil, nil, context.DeadlineExceeded, "outcome_unknown"},
		{"remove decode error", "remove", nil, nil, errors.New("proto: cannot parse invalid wire-format data"), "outcome_unknown"},
		{"remove nil response", "remove", nil, nil, nil, "outcome_unknown"},
	} {
		t.Run(test.name, func(t *testing.T) {
			group := groupMemberConversation(groupMemberNumbers...)
			link, _, cleanup := groupMemberFixture(t, group)
			defer cleanup()
			member := groupMemberRemoveAt
			if test.action == "add" {
				member = groupMemberAddTarget
			}
			request := groupMemberRequestWith(link.OwnerGeneration(), test.action, member, groupMemberDigest(group))
			if got := prepareGroupMember(t, link, request); got != "prepared" {
				t.Fatalf("prepare = %q", got)
			}
			calls := membershipCounter(link,
				func(payload *gmproto.AddParticipantToRCSGroupRequest) (*gmproto.AddParticipantToRCSGroupResponse, error) {
					checkGroupMemberAddPayload(t, payload, member)
					return test.add, test.err
				},
				func(payload *gmproto.RemoveParticipantFromRCSGroupRequest) (*gmproto.RemoveParticipantFromRCSGroupResponse, error) {
					checkGroupMemberRemovePayload(t, payload, "member-1")
					return test.remove, test.err
				})
			if got := commitGroupMember(t, link, request); got != test.want {
				t.Fatalf("commit = %q, want %q", got, test.want)
			}
			if *calls != 1 {
				t.Fatalf("membership RPCs = %d, want 1", *calls)
			}
			if got := commitGroupMember(t, link, request); got != "rejected" || *calls != 1 {
				t.Fatalf("replay = %q, calls = %d", got, *calls)
			}
		})
	}
}

// TestGroupMemberChangeSendsOneRealPostAndNeverReplays runs the real libgm client against the fake phone.
// The phone answers the membership POST with HTTP 500: the commit reports outcome_unknown, the phone sees
// exactly one POST, and a replayed commit sends nothing.
func TestGroupMemberChangeSendsOneRealPostAndNeverReplays(t *testing.T) {
	for _, test := range []struct {
		name   string
		action string
		member string
		rpc    gmproto.ActionType
	}{
		{"add", "add", groupMemberAddTarget, gmproto.ActionType_ADD_PARTICIPANT_TO_RCS_GROUP},
		{"remove", "remove", groupMemberRemoveAt, gmproto.ActionType_REMOVE_PARTICIPANT_FROM_RCS_GROUP},
	} {
		t.Run(test.name, func(t *testing.T) {
			group := groupMemberConversation(groupMemberNumbers...)
			link, phone, cleanup := groupMemberFixture(t, group)
			defer cleanup()
			phone.configure(func(knobs *fixtureKnobs) {
				knobs.failAction = test.rpc
				knobs.failStatus = http.StatusInternalServerError
			})
			request := groupMemberRequestWith(link.OwnerGeneration(), test.action, test.member, groupMemberDigest(group))
			if got := prepareGroupMember(t, link, request); got != "prepared" {
				t.Fatalf("prepare = %q", got)
			}
			if got := commitGroupMember(t, link, request); got != "outcome_unknown" {
				t.Fatalf("commit = %q, want outcome_unknown", got)
			}
			if posts := phone.countAction(test.rpc.String()); posts != 1 {
				t.Fatalf("membership POSTs = %d, want exactly 1", posts)
			}
			if got := commitGroupMember(t, link, request); got != "rejected" {
				t.Fatalf("replay = %q, want rejected", got)
			}
			if posts := phone.countAction(test.rpc.String()); posts != 1 {
				t.Fatalf("membership POSTs after replay = %d, want 1", posts)
			}
		})
	}
}

func TestGroupMemberChangePrepareRefusesWithoutAnyRPC(t *testing.T) {
	for _, test := range []struct {
		name            string
		numbers         []string
		action          string
		member          string
		staleDigest     bool
		generationDelta int64
		raw             string
		want            string
	}{
		{name: "already member", action: "add", member: groupMemberNumbers[0], want: "already_member"},
		{name: "not member", action: "remove", member: "+12025550199", want: "not_member"},
		{name: "members changed", action: "add", member: groupMemberAddTarget, staleDigest: true, want: "members_changed"},
		{name: "stale owner generation", action: "add", member: groupMemberAddTarget, generationDelta: 1, want: "rejected"},
		{name: "add at twenty others", numbers: numberedMembers(20), action: "add", member: groupMemberAddTarget, want: "rejected"},
		{name: "remove leaves fewer than two others", numbers: groupMemberNumbers[:2], action: "remove", member: groupMemberNumbers[0], want: "rejected"},
		{name: "ambiguous participant", numbers: []string{groupMemberNumbers[0], groupMemberNumbers[0], groupMemberNumbers[1], groupMemberNumbers[2]}, action: "remove", member: groupMemberNumbers[0], want: "rejected"},
		{name: "remove self", action: "remove", member: groupMemberSelf, want: "rejected"},
		{name: "add self", action: "add", member: groupMemberSelf, want: "rejected"},
		{name: "member not canonical", action: "add", member: "2025550105", want: "invalid_request"},
		{name: "unknown action", action: "switch", member: groupMemberAddTarget, want: "invalid_request"},
		{name: "malformed JSON", raw: `{"request_id":`, want: "invalid_request"},
		{name: "oversized JSON", raw: strings.Repeat(" ", maxGroupMemberChangeJSONBytes) + "{}", want: "invalid_request"},
	} {
		t.Run(test.name, func(t *testing.T) {
			numbers := test.numbers
			if numbers == nil {
				numbers = groupMemberNumbers
			}
			group := groupMemberConversation(numbers...)
			link, phone, cleanup := groupMemberFixture(t, group)
			defer cleanup()
			// The counters are installed before prepare so they measure the whole prepare and commit.
			calls := membershipCounter(link, unexpectedAdd(t), unexpectedRemove(t))
			request := test.raw
			if request == "" {
				digest := groupMemberDigest(group)
				if test.staleDigest {
					digest = "synthetic-stale-digest"
				}
				request = groupMemberRequestWith(link.OwnerGeneration()+test.generationDelta, test.action, test.member, digest)
			}
			if got := prepareGroupMember(t, link, request); got != test.want {
				t.Fatalf("prepare = %q, want %q", got, test.want)
			}
			if got := commitGroupMember(t, link, request); got != "rejected" {
				t.Fatalf("commit after refusal = %q", got)
			}
			if *calls != 0 || phone.countAction(gmproto.ActionType_ADD_PARTICIPANT_TO_RCS_GROUP.String()) != 0 ||
				phone.countAction(gmproto.ActionType_REMOVE_PARTICIPANT_FROM_RCS_GROUP.String()) != 0 {
				t.Fatalf("membership RPCs = %d", *calls)
			}
		})
	}
}

// TestGroupMemberChangeAddCeilingIsTwentyOthers: an add is admitted only while the roster has fewer than
// twenty other members, the send path's recipient cap, not the general projection limit of one hundred.
func TestGroupMemberChangeAddCeilingIsTwentyOthers(t *testing.T) {
	for _, test := range []struct {
		others int
		want   string
	}{
		{groupMemberAddLimit - 1, "prepared"},
		{groupMemberAddLimit, "rejected"},
	} {
		t.Run(fmt.Sprintf("%d others", test.others), func(t *testing.T) {
			group := groupMemberConversation(numberedMembers(test.others)...)
			link, _, cleanup := groupMemberFixture(t, group)
			defer cleanup()
			request := groupMemberRequestWith(link.OwnerGeneration(), "add", groupMemberAddTarget, groupMemberDigest(group))
			calls := membershipCounter(link,
				func(payload *gmproto.AddParticipantToRCSGroupRequest) (*gmproto.AddParticipantToRCSGroupResponse, error) {
					return &gmproto.AddParticipantToRCSGroupResponse{Status: gmproto.AddParticipantToRCSGroupResponse_SUCCESS}, nil
				}, unexpectedRemove(t))
			if got := prepareGroupMember(t, link, request); got != test.want {
				t.Fatalf("prepare = %q, want %q", got, test.want)
			}
			if test.want == "prepared" {
				if got := commitGroupMember(t, link, request); got != "done" || *calls != 1 {
					t.Fatalf("commit = %q, calls = %d", got, *calls)
				}
			}
		})
	}
}

func TestGroupMemberChangeCommitRefusesBeforeTheRPC(t *testing.T) {
	group := groupMemberConversation(groupMemberNumbers...)
	request := func(link *Link) string {
		return groupMemberRequestWith(link.OwnerGeneration(), "remove", groupMemberRemoveAt, groupMemberDigest(group))
	}
	for _, test := range []struct {
		name string
		// drift changes the world after prepare and returns the request to commit.
		drift func(link *Link, phone *phoneFixture, now *time.Time, prepared string) string
		want  string
	}{
		{"request differs from the ticket", func(link *Link, _ *phoneFixture, _ *time.Time, _ string) string {
			return groupMemberRequestWith(link.OwnerGeneration(), "remove", groupMemberNumbers[0], groupMemberDigest(group))
		}, "rejected"},
		{"expired ticket", func(_ *Link, _ *phoneFixture, now *time.Time, prepared string) string {
			*now = now.Add(preparedRcsTicketTTL)
			return prepared
		}, "expired"},
		{"index revision moved", func(link *Link, _ *phoneFixture, _ *time.Time, prepared string) string {
			link.mu.Lock()
			link.indexRevision++
			link.mu.Unlock()
			return prepared
		}, "rejected"},
		{"generation moved", func(link *Link, _ *phoneFixture, _ *time.Time, prepared string) string {
			link.mu.Lock()
			link.generation++
			link.mu.Unlock()
			return prepared
		}, "rejected"},
		{"stream epoch moved", func(link *Link, _ *phoneFixture, _ *time.Time, prepared string) string {
			link.mu.Lock()
			link.streamEpoch++
			link.mu.Unlock()
			return prepared
		}, "rejected"},
		{"conversation event pending", func(link *Link, _ *phoneFixture, _ *time.Time, prepared string) string {
			link.mu.Lock()
			link.pendingConversationEvents++
			link.mu.Unlock()
			return prepared
		}, "rejected"},
		{"fresh read fails", func(_ *Link, phone *phoneFixture, _ *time.Time, prepared string) string {
			phone.configure(func(knobs *fixtureKnobs) {
				knobs.failAction = gmproto.ActionType_GET_CONVERSATION
				knobs.failStatus = http.StatusInternalServerError
			})
			return prepared
		}, "rejected"},
		{"fresh record has a different digest", func(_ *Link, phone *phoneFixture, _ *time.Time, prepared string) string {
			changed := groupMemberConversation(groupMemberNumbers[0], groupMemberNumbers[1], "+12025550199")
			phone.configure(func(knobs *fixtureKnobs) {
				knobs.getOverride = changed
				knobs.getOverrideSet = true
			})
			return prepared
		}, "rejected"},
	} {
		t.Run(test.name, func(t *testing.T) {
			link, phone, cleanup := groupMemberFixture(t, group)
			defer cleanup()
			now := time.Now()
			link.mu.Lock()
			link.ticketNow = func() time.Time { return now }
			link.mu.Unlock()
			prepared := request(link)
			calls := membershipCounter(link, unexpectedAdd(t), unexpectedRemove(t))
			if got := prepareGroupMember(t, link, prepared); got != "prepared" {
				t.Fatalf("prepare = %q", got)
			}
			toCommit := test.drift(link, phone, &now, prepared)
			if got := commitGroupMember(t, link, toCommit); got != test.want || *calls != 0 {
				t.Fatalf("commit = %q, membership RPCs = %d, want %q and 0", got, *calls, test.want)
			}
		})
	}
}

// TestGroupMemberChangeDigestGuardRefusesIndependently keeps the ticket's record and the fresh record identical,
// and changes the stored digest together with the commit request. Only the digest comparison can refuse.
func TestGroupMemberChangeDigestGuardRefusesIndependently(t *testing.T) {
	group := groupMemberConversation(groupMemberNumbers...)
	link, _, cleanup := groupMemberFixture(t, group)
	defer cleanup()
	tampered := "synthetic-tampered-digest"
	request := groupMemberRequestWith(link.OwnerGeneration(), "remove", groupMemberRemoveAt, groupMemberDigest(group))
	if got := prepareGroupMember(t, link, request); got != "prepared" {
		t.Fatalf("prepare = %q", got)
	}
	link.mu.Lock()
	link.preparedGroupMemberTicket.request.MemberDigest = tampered
	link.mu.Unlock()
	calls := membershipCounter(link, unexpectedAdd(t), unexpectedRemove(t))
	tamperedRequest := groupMemberRequestWith(link.OwnerGeneration(), "remove", groupMemberRemoveAt, tampered)
	if got := commitGroupMember(t, link, tamperedRequest); got != "rejected" || *calls != 0 {
		t.Fatalf("commit = %q, membership RPCs = %d", got, *calls)
	}
}

// TestGroupMemberAdmissionRechecksRevisionUnderTheLock: an index revision that moves between the fence and the
// record read must refuse the transport admission. The pause seam runs between the two checks.
func TestGroupMemberAdmissionRechecksRevisionUnderTheLock(t *testing.T) {
	group := groupMemberConversation(groupMemberNumbers...)
	link, _, cleanup := groupMemberFixture(t, group)
	defer cleanup()
	request := groupMemberRequestWith(link.OwnerGeneration(), "remove", groupMemberRemoveAt, groupMemberDigest(group))
	if got := prepareGroupMember(t, link, request); got != "prepared" {
		t.Fatalf("prepare = %q", got)
	}
	link.mu.Lock()
	ticket := link.preparedGroupMemberTicket
	link.mu.Unlock()
	paused := false
	link.groupMemberAdmissionPause = func() {
		paused = true
		link.indexRevision++
	}
	if link.groupMemberAdmissionCurrent(ticket) {
		t.Fatal("admission accepted a request whose index revision changed before the record read")
	}
	if !paused {
		t.Fatal("the admission check did not reach the point between its checks")
	}
}

func TestGroupMemberChangeCommitRefusesAfterAdmissionRevoked(t *testing.T) {
	group := groupMemberConversation(groupMemberNumbers...)
	link, phone, cleanup := groupMemberFixture(t, group)
	defer cleanup()
	request := groupMemberRequestWith(link.OwnerGeneration(), "add", groupMemberAddTarget, groupMemberDigest(group))
	if got := prepareGroupMember(t, link, request); got != "prepared" {
		t.Fatalf("prepare = %q", got)
	}
	reached, release := make(chan struct{}), make(chan struct{})
	send := link.client.AddParticipantToRCSGroup
	link.addParticipantToRCSGroup = func(ctx context.Context, payload *gmproto.AddParticipantToRCSGroupRequest) (*gmproto.AddParticipantToRCSGroupResponse, error) {
		close(reached)
		<-release
		return send(ctx, payload)
	}
	done := make(chan string, 1)
	go func() {
		result, _ := link.CommitPreparedGroupMemberChange(request)
		done <- decodeSendCode(t, result)
	}()
	select {
	case <-reached:
	case <-time.After(5 * time.Second):
		t.Fatal("membership admission was not reached")
	}
	link.mu.Lock()
	link.invalidateEvidenceLocked()
	link.mu.Unlock()
	close(release)
	if got := recvWithin(t, done, 5*time.Second); got != "rejected" {
		t.Fatalf("admission revoked = %q", got)
	}
	if calls := phone.countAction(gmproto.ActionType_ADD_PARTICIPANT_TO_RCS_GROUP.String()); calls != 0 {
		t.Fatalf("revoked membership reached the phone %d times", calls)
	}
}

// TestGroupMemberRemoveBindsTheVerifiedReference: the conversation reference sent to Google must name the
// verified conversation. A nested reference naming another conversation is refused before the RPC.
func TestGroupMemberRemoveBindsTheVerifiedReference(t *testing.T) {
	nested := &gmproto.SomeKindOfGroupID{NestedID: &gmproto.SomeKindOfGroupID_NestedID{Id: "conference-1"}}
	namedAndNested := &gmproto.SomeKindOfGroupID{ConversationID: groupMemberGroupID, NestedID: &gmproto.SomeKindOfGroupID_NestedID{Id: "conference-1"}}
	for _, test := range []struct {
		name string
		ref  *gmproto.SomeKindOfGroupID
		want *gmproto.SomeKindOfGroupID
	}{
		{"nil reference uses the verified conversation ID", nil, &gmproto.SomeKindOfGroupID{ConversationID: groupMemberGroupID}},
		{"consistent nested reference is sent as is", nested, nested},
		{"nested reference naming the verified conversation is sent as is", namedAndNested, namedAndNested},
	} {
		t.Run(test.name, func(t *testing.T) {
			group := groupMemberConversation(groupMemberNumbers...)
			group.SomeKindOfGroupID = test.ref
			link, _, cleanup := groupMemberFixture(t, group)
			defer cleanup()
			request := groupMemberRequestWith(link.OwnerGeneration(), "remove", groupMemberRemoveAt, groupMemberDigest(group))
			if got := prepareGroupMember(t, link, request); got != "prepared" {
				t.Fatalf("prepare = %q", got)
			}
			calls := membershipCounter(link, unexpectedAdd(t), func(payload *gmproto.RemoveParticipantFromRCSGroupRequest) (*gmproto.RemoveParticipantFromRCSGroupResponse, error) {
				if !proto.Equal(payload.GetConversationRef(), test.want) {
					t.Errorf("conversation reference = %v, want %v", payload.GetConversationRef(), test.want)
				}
				return &gmproto.RemoveParticipantFromRCSGroupResponse{Result: gmproto.RemoveParticipantFromRCSGroupResponse_SUCCESS}, nil
			})
			if got := commitGroupMember(t, link, request); got != "done" || *calls != 1 {
				t.Fatalf("commit = %q, calls = %d", got, *calls)
			}
		})
	}

	t.Run("fresh reference naming another conversation is refused before the RPC", func(t *testing.T) {
		group := groupMemberConversation(groupMemberNumbers...)
		link, phone, cleanup := groupMemberFixture(t, group)
		defer cleanup()
		request := groupMemberRequestWith(link.OwnerGeneration(), "remove", groupMemberRemoveAt, groupMemberDigest(group))
		if got := prepareGroupMember(t, link, request); got != "prepared" {
			t.Fatalf("prepare = %q", got)
		}
		// The fresh record keeps every authority field, so only the nested reference differs.
		fresh := proto.Clone(group).(*gmproto.Conversation)
		fresh.SomeKindOfGroupID = &gmproto.SomeKindOfGroupID{ConversationID: "synthetic-other", NestedID: &gmproto.SomeKindOfGroupID_NestedID{Id: "conference-1"}}
		phone.configure(func(knobs *fixtureKnobs) {
			knobs.getOverride = fresh
			knobs.getOverrideSet = true
		})
		calls := membershipCounter(link, unexpectedAdd(t), unexpectedRemove(t))
		if got := commitGroupMember(t, link, request); got != "rejected" || *calls != 0 {
			t.Fatalf("commit = %q, membership RPCs = %d, want rejected and 0", got, *calls)
		}
	})

	t.Run("indexed reference naming another conversation is refused at prepare", func(t *testing.T) {
		group := groupMemberConversation(groupMemberNumbers...)
		group.SomeKindOfGroupID = &gmproto.SomeKindOfGroupID{ConversationID: "synthetic-other"}
		link, _, cleanup := groupMemberFixture(t, group)
		defer cleanup()
		request := groupMemberRequestWith(link.OwnerGeneration(), "remove", groupMemberRemoveAt, groupMemberDigest(group))
		if got := prepareGroupMember(t, link, request); got != "rejected" {
			t.Fatalf("prepare = %q, want rejected", got)
		}
	})
}

func TestGroupMemberChangeTicketIsExclusiveWithSendTickets(t *testing.T) {
	group := groupMemberConversation(groupMemberNumbers...)
	request := func(link *Link) string {
		return groupMemberRequestWith(link.OwnerGeneration(), "add", groupMemberAddTarget, groupMemberDigest(group))
	}
	t.Run("a held membership ticket blocks rcs send, reaction and native prepares", func(t *testing.T) {
		link, _, cleanup := groupMemberFixture(t, group)
		defer cleanup()
		if got := prepareGroupMember(t, link, request(link)); got != "prepared" {
			t.Fatalf("prepare = %q", got)
		}
		rcs := `{"tmp_id":"00000000-0000-4000-8000-000000000000","google_conversation_id":"synthetic-conversation","snapshot_token":"synthetic-token","content":"synthetic-content"}`
		if got := decodeSendCode(t, link.PrepareRcs(rcs)); got != "busy" {
			t.Fatalf("rcs prepare = %q", got)
		}
		if got := prepareReaction(t, link, reactionRequestJSON(link.OwnerGeneration())); got != "busy" {
			t.Fatalf("reaction prepare = %q", got)
		}
		native := `{"command_id":"` + uuid.NewString() + `","canonicalizer_revision":1,"identity_region":"US","carrier_binding":{"carrier_route_id":"android-subscription-1","android_subscription_id":1,"own_number_raw":"+12025550101","own_number_source":"SubscriptionManagerPhoneNumber","route_observed_at_ms":1}}`
		if got := decodeSendCode(t, link.PrepareNativeRcs(native)); got != "busy" {
			t.Fatalf("native prepare = %q", got)
		}
	})
	t.Run("a held reaction ticket blocks a membership prepare", func(t *testing.T) {
		link, _, cleanup, _, _ := preparedRcsFixtureWithPhone(t)
		defer cleanup()
		if got := prepareReaction(t, link, reactionRequestJSON(link.OwnerGeneration())); got != "prepared" {
			t.Fatalf("reaction prepare = %q", got)
		}
		if got := prepareGroupMember(t, link, groupMemberRequestWith(link.OwnerGeneration(), "add", groupMemberAddTarget, "synthetic-digest")); got != "busy" {
			t.Fatalf("membership prepare = %q", got)
		}
	})
	t.Run("a native ticket blocks a membership prepare", func(t *testing.T) {
		link, _, cleanup := groupMemberFixture(t, group)
		defer cleanup()
		link.mu.Lock()
		link.nativeTicket = &nativeRcsTicket{}
		link.mu.Unlock()
		if got := prepareGroupMember(t, link, request(link)); got != "busy" {
			t.Fatalf("membership prepare = %q", got)
		}
	})
	t.Run("an expired membership ticket does not block the next prepare", func(t *testing.T) {
		link, _, cleanup := groupMemberFixture(t, group)
		defer cleanup()
		now := time.Now()
		link.mu.Lock()
		link.ticketNow = func() time.Time { return now }
		link.mu.Unlock()
		if got := prepareGroupMember(t, link, request(link)); got != "prepared" {
			t.Fatalf("prepare = %q", got)
		}
		now = now.Add(preparedRcsTicketTTL)
		if got := prepareGroupMember(t, link, request(link)); got != "prepared" {
			t.Fatalf("prepare after expiry = %q", got)
		}
	})
}
