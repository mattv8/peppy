package gmlink

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"sync"
	"testing"
	"time"

	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
	"google.golang.org/protobuf/proto"
)

func TestReadRejectsMalformedRequest(t *testing.T) {
	link := &Link{}
	result, err := link.MarkConversationRead(`{}`)
	if err != nil || result != `{"code":"rejected"}` {
		t.Fatalf("got %q, %v", result, err)
	}
}

func TestMarkConversationReadOutcomes(t *testing.T) {
	for _, tc := range []struct {
		name   string
		unread bool
		latest string
		fromMe int64
		err    error
		want   string
		calls  int
	}{
		{"marked", true, "message", 0, nil, "marked", 1},
		{"unknown", true, "message", 0, errors.New("synthetic"), "outcome_unknown", 1},
		{"already read", false, "message", 0, nil, "already_read", 0},
		{"not latest", true, "other", 0, nil, "not_latest", 0},
		{"not latest from me", true, "other", 1, nil, "not_latest_from_me", 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			link, phone, cleanup, _, _ := preparedRcsFixtureWithPhone(t)
			defer cleanup()
			phone.mu.Lock()
			conversation := phone.conversations[0]
			conversation.Unread = tc.unread
			conversation.LatestMessageID = tc.latest
			conversation.LatestMessage = &gmproto.LatestMessage{FromMe: tc.fromMe}
			conversation.LastMessageTimestamp = 1700000000000000
			phone.mu.Unlock()
			calls := 0
			link.markRead = func(_ context.Context, conversationID, messageID string) error {
				calls++
				if conversationID != "synthetic-conversation" || messageID != tc.latest {
					t.Fatalf("unexpected target %q %q", conversationID, messageID)
				}
				return tc.err
			}
			request := fmt.Sprintf(`{"google_conversation_id":"synthetic-conversation","accepted_latest_ids":["message"],"owner_generation":%d}`, link.OwnerGeneration())
			result, err := link.MarkConversationRead(request)
			if err != nil || decodeSendCode(t, result) != tc.want || calls != tc.calls {
				t.Fatalf("result %s, err %v, calls %d", result, err, calls)
			}
			if tc.want == "marked" {
				readConversation := cloneConversation(conversation)
				readConversation.Unread = false
				link.indexConversations([]*gmproto.Conversation{readConversation})
				link.mu.Lock()
				if len(link.pendingReadMarkers) != 0 {
					t.Fatal("marked read echoed")
				}
				link.mu.Unlock()
				link.drainReadMarkers()
				if host := link.host.(*safetyHost); host.countEvent("read", "markers") != 0 {
					t.Fatal("marked read emitted an echo")
				}
			}
		})
	}
}

func TestReadFreshConversationRefusals(t *testing.T) {
	for _, tc := range []struct {
		name    string
		change  func(*gmproto.Conversation)
		failure bool
		missing bool
		want    string
	}{
		{"lookup failure", nil, true, false, "unavailable"},
		{"missing", nil, false, true, "rejected"},
		{"mismatch", func(c *gmproto.Conversation) { c.ConversationID = "other" }, false, false, "rejected"},
		{"sms", func(c *gmproto.Conversation) { c.Type = gmproto.ConversationType_SMS }, false, false, "rejected"},
		{"inactive", func(c *gmproto.Conversation) { c.Status = gmproto.ConversationStatus_ARCHIVED }, false, false, "rejected"},
		{"unverified group", func(c *gmproto.Conversation) {
			c.IsGroupChat = true
		}, false, false, "rejected"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			link, phone, cleanup, _, _ := preparedRcsFixtureWithPhone(t)
			defer cleanup()
			if tc.name == "unverified group" {
				link.mu.Lock()
				link.ownerVerification.Capabilities = []string{verificationCapabilitySend}
				link.mu.Unlock()
			}
			phone.mu.Lock()
			conversation := proto.Clone(phone.conversations[0]).(*gmproto.Conversation)
			phone.mu.Unlock()
			conversation.Unread, conversation.LatestMessageID = true, "message"
			if tc.change != nil {
				tc.change(conversation)
			}
			if tc.missing {
				conversation = nil
			}
			phone.configure(func(knobs *fixtureKnobs) {
				knobs.getOverrideSet, knobs.getOverride = true, conversation
				if tc.failure {
					knobs.failAction, knobs.failStatus = gmproto.ActionType_GET_CONVERSATION, 500
				}
			})
			calls := 0
			link.markRead = func(context.Context, string, string) error { calls++; return nil }
			request := fmt.Sprintf(`{"google_conversation_id":"synthetic-conversation","accepted_latest_ids":["message"],"owner_generation":%d}`, link.OwnerGeneration())
			result, err := link.MarkConversationRead(request)
			if err != nil || decodeSendCode(t, result) != tc.want || calls != 0 {
				t.Fatalf("result=%s err=%v calls=%d", result, err, calls)
			}
		})
	}
}

func TestReadAcceptsAlternateLatestID(t *testing.T) {
	link, phone, cleanup, _, _ := preparedRcsFixtureWithPhone(t)
	defer cleanup()
	phone.mu.Lock()
	phone.conversations[0].Unread = true
	phone.conversations[0].LatestMessageID = "primary"
	phone.conversations[0].LatestMessageAnotherID = &gmproto.AnotherMessageID{AnotherID: "alternate"}
	phone.mu.Unlock()
	calls := 0
	link.markRead = func(_ context.Context, _, id string) error {
		calls++
		if id != "primary" {
			t.Errorf("message id = %s", id)
		}
		return nil
	}
	request := fmt.Sprintf(`{"google_conversation_id":"synthetic-conversation","accepted_latest_ids":["alternate"],"owner_generation":%d}`, link.OwnerGeneration())
	result, err := link.MarkConversationRead(request)
	if err != nil || decodeSendCode(t, result) != "marked" || calls != 1 {
		t.Fatalf("result=%s err=%v calls=%d", result, err, calls)
	}
}

func TestReadOwnerFences(t *testing.T) {
	for _, name := range []string{"zero", "mismatch", "run generation"} {
		t.Run(name, func(t *testing.T) {
			link, cleanup, _, _ := preparedRcsFixture(t)
			defer cleanup()
			generation := link.OwnerGeneration()
			switch name {
			case "zero":
				generation = 0
			case "mismatch":
				generation++
			case "run generation":
				link.mu.Lock()
				original := link.runGeneration
				link.runGeneration = original + 1
				link.mu.Unlock()
				defer func() { link.mu.Lock(); link.runGeneration = original; link.mu.Unlock() }()
			}
			request := fmt.Sprintf(`{"google_conversation_id":"synthetic-conversation","accepted_latest_ids":["message"],"owner_generation":%d}`, generation)
			result, err := link.MarkConversationRead(request)
			if err != nil || decodeSendCode(t, result) != "unavailable" {
				t.Fatalf("result=%s err=%v", result, err)
			}
		})
	}
}

func TestReadGenerationChangesDuringLookup(t *testing.T) {
	link, phone, cleanup, _, _ := preparedRcsFixtureWithPhone(t)
	defer cleanup()
	defer phone.openGate()
	phone.mu.Lock()
	phone.conversations[0].Unread, phone.conversations[0].LatestMessageID = true, "message"
	phone.mu.Unlock()
	phone.configure(func(k *fixtureKnobs) { k.gateSend, k.gateAction = true, gmproto.ActionType_GET_CONVERSATION })
	calls := 0
	link.markRead = func(context.Context, string, string) error { calls++; return nil }
	request := fmt.Sprintf(`{"google_conversation_id":"synthetic-conversation","accepted_latest_ids":["message"],"owner_generation":%d}`, link.OwnerGeneration())
	done := make(chan string, 1)
	go func() { result, _ := link.MarkConversationRead(request); done <- result }()
	awaitFixtureAction(t, phone, gmproto.ActionType_GET_CONVERSATION)
	link.mu.Lock()
	original := link.generation
	link.generation++
	link.mu.Unlock()
	phone.openGate()
	result := recvWithin(t, done, 5*time.Second)
	link.mu.Lock()
	link.generation = original
	link.mu.Unlock()
	if decodeSendCode(t, result) != "unavailable" || calls != 0 {
		t.Fatalf("result=%s calls=%d", result, calls)
	}
}

func TestReadRPCContentionReturnsBusy(t *testing.T) {
	link, cleanup, _, _ := preparedRcsFixture(t)
	defer cleanup()
	link.rpcMu.Lock()
	defer link.rpcMu.Unlock()
	request := fmt.Sprintf(`{"google_conversation_id":"synthetic-conversation","accepted_latest_ids":["message"],"owner_generation":%d}`, link.OwnerGeneration())
	result, err := link.MarkConversationRead(request)
	if err != nil || decodeSendCode(t, result) != "busy" {
		t.Fatalf("result=%s err=%v", result, err)
	}
}

func TestReadCaptureRejectsIncompleteRecords(t *testing.T) {
	base := &gmproto.Conversation{ConversationID: "id", Type: gmproto.ConversationType_RCS, Status: gmproto.ConversationStatus_ACTIVE, LatestMessageID: "message", LastMessageTimestamp: 1700000000000000}
	for name, mutate := range map[string]func(*gmproto.Conversation){
		"sms":          func(c *gmproto.Conversation) { c.Type = gmproto.ConversationType_SMS },
		"inactive":     func(c *gmproto.Conversation) { c.Status = gmproto.ConversationStatus_ARCHIVED },
		"unread":       func(c *gmproto.Conversation) { c.Unread = true },
		"no latest":    func(c *gmproto.Conversation) { c.LatestMessageID = "" },
		"no timestamp": func(c *gmproto.Conversation) { c.LastMessageTimestamp = 0 },
	} {
		t.Run(name, func(t *testing.T) {
			c := proto.Clone(base).(*gmproto.Conversation)
			mutate(c)
			link := &Link{}
			link.captureReadMarkerLocked(c)
			if len(link.pendingReadMarkers) != 0 || link.readMarkersDirty {
				t.Fatal("incomplete record captured")
			}
		})
	}
}

func TestReadMarkersResetOnRun(t *testing.T) {
	auth := linkedSafetyAuth()
	phone := newPhoneFixture(t, auth)
	phone.configure(func(k *fixtureKnobs) { k.configEmail = fixtureSourceID })
	link, _ := openSafetyLink(t, nil)
	setSafetyState(link, stateLinked, auth)
	link.mu.Lock()
	link.pendingReadMarkers = map[string]int64{"old": 1}
	link.reportedReadThrough = map[string]int64{"old": 1}
	link.readMarkersDirty = true
	link.mu.Unlock()
	done := startSafetyRun(t, link)
	awaitStreamOpen(t, link)
	link.mu.Lock()
	cleared := len(link.pendingReadMarkers) == 0 && len(link.reportedReadThrough) == 0 && !link.readMarkersDirty
	link.mu.Unlock()
	link.Stop()
	select {
	case <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("run did not stop")
	}
	if !cleared {
		t.Fatal("run retained markers")
	}
}

func TestReadMarkersBoundedAndConfirmed(t *testing.T) {
	link := &Link{generation: 42, pendingReadMarkers: make(map[string]int64)}
	for i := 0; i < 65; i++ {
		link.pendingReadMarkers[fmt.Sprintf("conversation-%02d", i)] = 10
	}
	first, err := link.PendingConversationReadMarkers()
	if err != nil {
		t.Fatal(err)
	}
	var result struct {
		Generation uint64       `json:"generation"`
		Markers    []readMarker `json:"markers"`
		More       bool         `json:"more"`
	}
	if json.Unmarshal([]byte(first), &result) != nil || result.Generation != 42 || len(result.Markers) != 64 || !result.More {
		t.Fatalf("pending = %s", first)
	}
	second, _ := link.PendingConversationReadMarkers()
	if second != first {
		t.Fatal("pending removed markers")
	}
	confirmed, _ := link.ConfirmConversationReadMarkers(`{"owner_generation":42,"markers":[{"google_conversation_id":"conversation-00","read_through_ms":9},{"google_conversation_id":"conversation-01","read_through_ms":10}]}`)
	if confirmed != `{"code":"ok"}` || link.pendingReadMarkers["conversation-00"] != 10 || link.pendingReadMarkers["conversation-01"] != 0 || link.reportedReadThrough["conversation-01"] != 10 {
		t.Fatalf("confirmation = %s, pending = %v", confirmed, link.pendingReadMarkers)
	}
}

func TestReadConfirmationFencedByGeneration(t *testing.T) {
	link := &Link{generation: 42, pendingReadMarkers: map[string]int64{"conversation": 10}}
	if result, _ := link.ConfirmConversationReadMarkers(`{"markers":[]}`); result != `{"code":"rejected"}` {
		t.Fatalf("missing generation = %s", result)
	}
	if result, _ := link.ConfirmConversationReadMarkers(`{"owner_generation":0,"markers":[]}`); result != `{"code":"rejected"}` {
		t.Fatalf("zero generation = %s", result)
	}
	link.revokeLocked()
	link.pendingReadMarkers = map[string]int64{"conversation": 10}
	result, _ := link.ConfirmConversationReadMarkers(`{"owner_generation":42,"markers":[{"google_conversation_id":"conversation","read_through_ms":10}]}`)
	if result != `{"code":"unavailable"}` || link.pendingReadMarkers["conversation"] != 10 || len(link.reportedReadThrough) != 0 {
		t.Fatalf("stale confirmation = %s, pending = %v", result, link.pendingReadMarkers)
	}
}

func TestReadBusyKeepsPreparedTicket(t *testing.T) {
	link, cleanup, token, tmpID := preparedRcsFixture(t)
	defer cleanup()
	ticket := prepareTicket(t, link, token, tmpID)
	request := fmt.Sprintf(`{"google_conversation_id":"synthetic-conversation","accepted_latest_ids":["message"],"owner_generation":%d}`, link.OwnerGeneration())
	result, err := link.MarkConversationRead(request)
	if err != nil || decodeSendCode(t, result) != "busy" {
		t.Fatalf("result = %s, %v", result, err)
	}
	if got := decodeSendCode(t, link.CancelPreparedRcs(ticket)); got != "cancelled" {
		t.Fatalf("ticket lost: %s", got)
	}
}

func TestReadMarkersSurviveIndexResetButNotRevocation(t *testing.T) {
	link := &Link{pendingReadMarkers: map[string]int64{"conversation": 12}, reportedReadThrough: map[string]int64{"old": 5}, readMarkersDirty: true}
	link.clearConversationIndexLocked()
	if link.pendingReadMarkers["conversation"] != 12 || link.reportedReadThrough["old"] != 5 {
		t.Fatal("index reset discarded markers")
	}
	link.revokeLocked()
	if len(link.pendingReadMarkers) != 0 || len(link.reportedReadThrough) != 0 || link.readMarkersDirty {
		t.Fatal("generation change retained markers")
	}
}

func TestReadUnavailableWithoutActiveRun(t *testing.T) {
	link := &Link{}
	result, err := link.MarkConversationRead(`{"google_conversation_id":"conversation","accepted_latest_ids":["message"],"owner_generation":1}`)
	if err != nil || result != `{"code":"unavailable"}` {
		t.Fatalf("result = %s, %v", result, err)
	}
}

func TestReadMarkerDirtyDrainEmitsOnce(t *testing.T) {
	link, host := openSafetyLink(t, nil)
	link.mu.Lock()
	link.readMarkersDirty = true
	link.mu.Unlock()
	link.drainReadMarkers()
	link.drainReadMarkers()
	if got := host.countEvent("read", "markers"); got != 1 {
		t.Fatalf("events = %d, want 1", got)
	}
}

func TestReadDoesNotBlockReactionPreparation(t *testing.T) {
	link, phone, cleanup, _, _ := preparedRcsFixtureWithPhone(t)
	defer cleanup()
	phone.mu.Lock()
	phone.conversations[0].Unread = true
	phone.conversations[0].LatestMessageID = "message"
	phone.mu.Unlock()
	entered, release := make(chan struct{}), make(chan struct{})
	unblock := sync.OnceFunc(func() { close(release) })
	defer unblock()
	link.markRead = func(context.Context, string, string) error {
		close(entered)
		select {
		case <-release:
		case <-time.After(5 * time.Second):
			return errors.New("timeout")
		}
		return nil
	}
	request := fmt.Sprintf(`{"google_conversation_id":"synthetic-conversation","accepted_latest_ids":["message"],"owner_generation":%d}`, link.OwnerGeneration())
	done := make(chan string, 1)
	go func() { result, _ := link.MarkConversationRead(request); done <- result }()
	recvWithin(t, entered, 5*time.Second)
	result, err := link.PrepareReaction(reactionRequestJSON(link.OwnerGeneration()))
	unblock()
	read := recvWithin(t, done, 5*time.Second)
	if err != nil || decodeSendCode(t, result) != "prepared" || decodeSendCode(t, read) != "marked" {
		t.Fatalf("reaction=%s err=%v read=%s", result, err, read)
	}
	link.mu.Lock()
	defer link.mu.Unlock()
	if link.preparedReactionTicket == nil || link.sendAdmissionInFlight {
		t.Fatal("read changed reaction ticket or admission state")
	}
}

func TestReadTransportAdmissionRejectsRetiredStream(t *testing.T) {
	link, phone, cleanup, _, _ := preparedRcsFixtureWithPhone(t)
	defer cleanup()
	phone.mu.Lock()
	phone.conversations[0].Unread = true
	phone.conversations[0].LatestMessageID = "message"
	phone.mu.Unlock()
	entered, release := make(chan struct{}), make(chan struct{})
	unblock := sync.OnceFunc(func() { close(release) })
	defer unblock()
	send := link.client.MarkRead
	link.markRead = func(ctx context.Context, conversationID, messageID string) error {
		close(entered)
		select {
		case <-release:
		case <-time.After(5 * time.Second):
			return errors.New("timeout")
		}
		return send(ctx, conversationID, messageID)
	}
	request := fmt.Sprintf(`{"google_conversation_id":"synthetic-conversation","accepted_latest_ids":["message"],"owner_generation":%d}`, link.OwnerGeneration())
	done := make(chan string, 1)
	go func() { result, _ := link.MarkConversationRead(request); done <- result }()
	recvWithin(t, entered, 5*time.Second)
	link.mu.Lock()
	link.invalidateEvidenceLocked()
	link.mu.Unlock()
	unblock()
	if result := recvWithin(t, done, 5*time.Second); decodeSendCode(t, result) != "unavailable" {
		t.Fatalf("result = %s", result)
	}
	if count := phone.countAction(gmproto.ActionType_MESSAGE_READ.String()); count != 0 {
		t.Fatalf("message read requests = %d", count)
	}
}

func TestReadTicketAppearingDuringLookup(t *testing.T) {
	link, phone, cleanup, _, _ := preparedRcsFixtureWithPhone(t)
	defer cleanup()
	defer phone.openGate()
	phone.mu.Lock()
	phone.conversations[0].Unread = true
	phone.conversations[0].LatestMessageID = "message"
	phone.mu.Unlock()
	phone.configure(func(k *fixtureKnobs) { k.gateSend, k.gateAction = true, gmproto.ActionType_GET_CONVERSATION })
	request := fmt.Sprintf(`{"google_conversation_id":"synthetic-conversation","accepted_latest_ids":["message"],"owner_generation":%d}`, link.OwnerGeneration())
	done := make(chan string, 1)
	go func() { result, _ := link.MarkConversationRead(request); done <- result }()
	awaitFixtureAction(t, phone, gmproto.ActionType_GET_CONVERSATION)
	reaction, err := link.PrepareReaction(reactionRequestJSON(link.OwnerGeneration()))
	if err != nil || decodeSendCode(t, reaction) != "prepared" {
		t.Fatalf("reaction = %s, %v", reaction, err)
	}
	phone.openGate()
	result := recvWithin(t, done, 5*time.Second)
	link.mu.Lock()
	held := link.preparedReactionTicket != nil
	link.mu.Unlock()
	if decodeSendCode(t, result) != "busy" || !held || phone.countAction(gmproto.ActionType_MESSAGE_READ.String()) != 0 {
		t.Fatalf("result = %s, ticket held = %v", result, held)
	}
}

func TestReadMarkerPageFitsConfirmation(t *testing.T) {
	link := &Link{generation: ^uint64(0), pendingReadMarkers: make(map[string]int64)}
	for i := 0; i < 64; i++ {
		id := fmt.Sprintf("%03d", i) + strings.Repeat(`"`, maxOpaqueIDBytes-3)
		link.pendingReadMarkers[id] = int64(i + 1)
	}
	for len(link.pendingReadMarkers) > 0 {
		result, _ := link.PendingConversationReadMarkers()
		var page struct {
			Generation uint64       `json:"generation"`
			Markers    []readMarker `json:"markers"`
		}
		if err := json.Unmarshal([]byte(result), &page); err != nil || len(page.Markers) == 0 {
			t.Fatalf("invalid page: %s", result)
		}
		request, _ := json.Marshal(confirmReadMarkersRequest{OwnerGeneration: page.Generation, Markers: page.Markers})
		if len(request) > 16384 {
			t.Fatalf("request size = %d", len(request))
		}
		confirmed, _ := link.ConfirmConversationReadMarkers(string(request))
		if confirmed != `{"code":"ok"}` {
			t.Fatalf("confirmation = %s", confirmed)
		}
	}
}

func TestReadSuppressesEchoDuringAndAfterEffect(t *testing.T) {
	for _, failed := range []bool{false, true} {
		t.Run(fmt.Sprint(failed), func(t *testing.T) {
			link, phone, cleanup, _, _ := preparedRcsFixtureWithPhone(t)
			defer cleanup()
			phone.mu.Lock()
			conversation := proto.Clone(phone.conversations[0]).(*gmproto.Conversation)
			conversation.Unread, conversation.LatestMessageID, conversation.LastMessageTimestamp = true, "message", 1700000000000000
			phone.conversations[0] = conversation
			phone.mu.Unlock()
			entered, release := make(chan struct{}), make(chan struct{})
			unblock := sync.OnceFunc(func() { close(release) })
			defer unblock()
			link.markRead = func(context.Context, string, string) error {
				close(entered)
				select {
				case <-release:
				case <-time.After(5 * time.Second):
					return errors.New("timeout")
				}
				if failed {
					return errors.New("failure")
				}
				return nil
			}
			request := fmt.Sprintf(`{"google_conversation_id":"synthetic-conversation","accepted_latest_ids":["message"],"owner_generation":%d}`, link.OwnerGeneration())
			done := make(chan string, 1)
			go func() { result, _ := link.MarkConversationRead(request); done <- result }()
			recvWithin(t, entered, 5*time.Second)
			echo := proto.Clone(conversation).(*gmproto.Conversation)
			echo.Unread = false
			link.indexConversations([]*gmproto.Conversation{echo})
			link.drainReadMarkers()
			unblock()
			result := recvWithin(t, done, 5*time.Second)
			want := "marked"
			if failed {
				want = "outcome_unknown"
			}
			if decodeSendCode(t, result) != want {
				t.Fatalf("result=%s", result)
			}
			link.indexConversations([]*gmproto.Conversation{echo})
			link.drainReadMarkers()
			link.mu.Lock()
			count := len(link.pendingReadMarkers)
			link.mu.Unlock()
			if count != 0 || link.host.(*safetyHost).countEvent("read", "markers") != 0 {
				t.Fatal("echo was emitted")
			}
			echo.LastMessageTimestamp += 1000
			link.mu.Lock()
			link.captureReadMarkerLocked(echo)
			pending := link.pendingReadMarkers[echo.ConversationID]
			link.mu.Unlock()
			if pending != lastMessageMillis(echo) {
				t.Fatal("newer marker not captured")
			}
		})
	}
}

func TestReadIgnoresExpiredTicketWithoutClearing(t *testing.T) {
	link, phone, cleanup, _, _ := preparedRcsFixtureWithPhone(t)
	defer cleanup()
	phone.mu.Lock()
	phone.conversations[0].Unread, phone.conversations[0].LatestMessageID = true, "message"
	phone.mu.Unlock()
	ticket := &preparedRcsTicket{expiresAt: time.Now().Add(-time.Second)}
	link.mu.Lock()
	link.preparedTicket = ticket
	link.mu.Unlock()
	link.markRead = func(context.Context, string, string) error { return nil }
	request := fmt.Sprintf(`{"google_conversation_id":"synthetic-conversation","accepted_latest_ids":["message"],"owner_generation":%d}`, link.OwnerGeneration())
	result, err := link.MarkConversationRead(request)
	link.mu.Lock()
	retained := link.preparedTicket == ticket
	link.mu.Unlock()
	if err != nil || decodeSendCode(t, result) != "marked" || !retained {
		t.Fatalf("result=%s err=%v retained=%v", result, err, retained)
	}
}

func TestReadMarkerCapacity(t *testing.T) {
	link := &Link{pendingReadMarkers: make(map[string]int64)}
	for i := 0; i < 4096; i++ {
		link.pendingReadMarkers[fmt.Sprint(i)] = 1
	}
	link.captureReadMarkerLocked(&gmproto.Conversation{ConversationID: "extra", Type: gmproto.ConversationType_RCS, Status: gmproto.ConversationStatus_ACTIVE, LatestMessageID: "message", LastMessageTimestamp: 1000})
	if len(link.pendingReadMarkers) != 4096 || link.readMarkersDirty {
		t.Fatal("capture exceeded capacity")
	}
}
