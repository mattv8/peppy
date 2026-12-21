package gmlink

import (
	"fmt"
	"sync"
	"testing"
	"time"

	"go.mau.fi/mautrix-gmessages/pkg/libgm"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

func TestNonPhoneClassificationGuard(t *testing.T) {
	types := []gmproto.IdentifierType{
		gmproto.IdentifierType_EMAIL, gmproto.IdentifierType_BOT,
		gmproto.IdentifierType_PHONE_SHORT_NO_COUNTRY, gmproto.IdentifierType_PHONE_SHORT_WITH_COUNTRY,
		gmproto.IdentifierType_PHONE_EMERGENCY, gmproto.IdentifierType_SATELLITE_ESP,
		gmproto.IdentifierType_PENPAL_BOT, gmproto.IdentifierType_ALPHA_SHORT_NO_COUNTRY,
		gmproto.IdentifierType_ALPHA_SHORT_WITH_COUNTRY,
	}
	for _, typ := range types {
		chat := syntheticRcsChat("id", "not-a-phone")
		chat.Participants[0].ID.Type = typ
		if got := classifyConversation(chat); got != conversationClassificationUnsupported {
			t.Errorf("type %v: got %s", typ, got)
		}
		chat.Participants[0].FormattedNumber = "+12025550123"
		if got := classifyConversation(chat); got != conversationClassificationEligible {
			t.Errorf("type %v with formatted phone: got %s", typ, got)
		}
	}
	chat := syntheticRcsChat("id", "not-a-phone")
	chat.Participants[0].ID.Type = gmproto.IdentifierType_PHONE
	if got := classifyConversation(chat); got != conversationClassificationEligible {
		t.Fatalf("phone type changed behavior: %s", got)
	}
}

func TestUnidentifiedAbsenceAndGroupGates(t *testing.T) {
	sms := &gmproto.Conversation{Type: gmproto.ConversationType_SMS, Status: gmproto.ConversationStatus_ACTIVE}
	archive := &gmproto.Conversation{Type: gmproto.ConversationType_RCS, Status: gmproto.ConversationStatus_ARCHIVED}
	phone := syntheticRcsChat("", "+12025550123")
	bot := syntheticRcsChat("", "bot@example.com")
	bot.Participants[0].ID.Type = gmproto.IdentifierType_EMAIL
	bot.Participants[0].ID.ParticipantID = "bot"
	withSelf := cloneConversation(bot)
	withSelf.Participants = append(withSelf.Participants, &gmproto.Participant{IsVisible: true, IsMe: true, ID: &gmproto.SmallInfo{ParticipantID: "self", Number: "self@example.com", Type: gmproto.IdentifierType_EMAIL}})
	missingID := cloneConversation(bot)
	missingID.Participants[0].ID.ParticipantID = ""
	invalidType := cloneConversation(bot)
	invalidType.Participants[0].ID.Type = gmproto.IdentifierType(24)
	for _, tc := range []struct {
		name    string
		c       *gmproto.Conversation
		blocked bool
	}{
		{"nil", nil, true}, {"empty", &gmproto.Conversation{}, true},
		{"sms", sms, false}, {"archive", archive, false}, {"phone", phone, true}, {"bot", bot, false},
		{"self unconfirmed", withSelf, true}, {"missing participant id", missingID, true}, {"invalid type", invalidType, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			link := &Link{unidentifiedConversationRecords: []*gmproto.Conversation{tc.c}}
			if got := link.indexBlocksCompleteAbsenceLocked(); got != tc.blocked {
				t.Fatalf("blocked = %t, want %t", got, tc.blocked)
			}
		})
	}
	link, _ := openSafetyLink(t, nil)
	stage2SeedCompleteIndex(t, link, &gmproto.Conversation{})
	view := link.captureGroupSnapshot()
	if _, code := lookupGroup(view, view.binding.token, []string{"+12025550123"}); code != groupUnsupported {
		t.Fatalf("group lookup = %s", code)
	}
}

func TestEmptyNonActiveConversationsDoNotBlockAbsence(t *testing.T) {
	for _, typ := range []gmproto.ConversationType{gmproto.ConversationType_SMS, gmproto.ConversationType_RCS} {
		for status := gmproto.ConversationStatus_ACTIVE; status <= gmproto.ConversationStatus_TRASH_FOLDER; status++ {
			if typ == gmproto.ConversationType_RCS && status == gmproto.ConversationStatus_ACTIVE {
				continue
			}
			c := &gmproto.Conversation{Type: typ, Status: status}
			if got := classifyConversation(c); got != conversationClassificationUnsupported {
				t.Errorf("type %v status %v: classification = %s", typ, status, got)
			}
			if conversationBlocksCompleteAbsence(c) {
				t.Errorf("type %v status %v blocks absence", typ, status)
			}
		}
	}
}

func TestUncertainConversationsBlockAbsence(t *testing.T) {
	for name, c := range map[string]*gmproto.Conversation{
		"active RCS without participants": {Type: gmproto.ConversationType_RCS, Status: gmproto.ConversationStatus_ACTIVE},
		"unknown type":                    {Status: gmproto.ConversationStatus_ACTIVE},
		"unknown status":                  {Type: gmproto.ConversationType_SMS},
		"missing peer number":             {Type: gmproto.ConversationType_SMS, Status: gmproto.ConversationStatus_ACTIVE, Participants: []*gmproto.Participant{{IsVisible: true}}},
	} {
		t.Run(name, func(t *testing.T) {
			if got := classifyConversation(c); got != conversationClassificationUnknown || !conversationBlocksCompleteAbsence(c) {
				t.Fatalf("classification = %s, blocked = %t", got, conversationBlocksCompleteAbsence(c))
			}
		})
	}
}

func TestMissingIDShapePriorities(t *testing.T) {
	bot := syntheticRcsChat("", "bot@example.com")
	bot.Participants[0].ID.Type = gmproto.IdentifierType_EMAIL
	unknown := syntheticRcsChat("", "unknown")
	unknown.Participants[0].ID.Type = gmproto.IdentifierType_UNKNOWN_SENDER
	inactive := cloneConversation(unknown)
	inactive.Status = gmproto.ConversationStatus_ARCHIVED
	sms := cloneConversation(inactive)
	sms.Type = gmproto.ConversationType_SMS
	groupSMS := cloneConversation(sms)
	groupSMS.SomeKindOfGroupID = &gmproto.SomeKindOfGroupID{ConversationID: "nested-group"}
	groupArchived := cloneConversation(inactive)
	groupArchived.SomeKindOfGroupID = &gmproto.SomeKindOfGroupID{ConversationID: "nested-group"}
	for _, tc := range []struct {
		name string
		c    *gmproto.Conversation
		want string
	}{
		{"nil", nil, "missing_id_empty_proto"},
		{"empty", &gmproto.Conversation{}, "missing_id_empty_proto"},
		{"sms before inactive", sms, "missing_id_sms"},
		{"inactive before unknown", inactive, "missing_id_inactive"},
		{"group before sms", groupSMS, "missing_id_group_id_present"},
		{"group before inactive", groupArchived, "missing_id_group_id_present"},
		{"non phone", bot, "missing_id_non_phone"},
		{"unknown sender", unknown, "missing_id_unknown_sender"},
		{"active", syntheticRcsChat("", "+12025550123"), "missing_id_active_rcs"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got := missingIDShapeDiagnostic(tc.c); got != tc.want {
				t.Fatalf("shape = %s, want %s", got, tc.want)
			}
		})
	}
}

func TestNonPhoneClassificationPhoneShapes(t *testing.T) {
	for _, tc := range []struct {
		name, raw, formatted string
		typ                  gmproto.IdentifierType
		want                 string
	}{
		{"formatted phone", "+12345", "+12025550123", gmproto.IdentifierType_PHONE_SHORT_WITH_COUNTRY, conversationClassificationEligible},
		{"national phone", "2025550123", "", gmproto.IdentifierType_PHONE_SHORT_NO_COUNTRY, conversationClassificationEligible},
		{"punctuated national", "(202) 555-0123", "", gmproto.IdentifierType_BOT, conversationClassificationEligible},
		{"short numeric", "312345", "", gmproto.IdentifierType_PHONE_SHORT_NO_COUNTRY, conversationClassificationEligible},
		{"short code", "+12345", "+12345", gmproto.IdentifierType_PHONE_SHORT_WITH_COUNTRY, conversationClassificationEligible},
		{"bot", "brand@rbm.goog", "", gmproto.IdentifierType_BOT, conversationClassificationUnsupported},
		{"penpal", "gemini@rbm.goog", "", gmproto.IdentifierType_PENPAL_BOT, conversationClassificationUnsupported},
		{"email", "alerts@example.com", "", gmproto.IdentifierType_EMAIL, conversationClassificationUnsupported},
		{"alpha", "BANKALERT", "", gmproto.IdentifierType_ALPHA_SHORT_NO_COUNTRY, conversationClassificationUnsupported},
		{"alpha country", "BANKALERT", "", gmproto.IdentifierType_ALPHA_SHORT_WITH_COUNTRY, conversationClassificationUnsupported},
	} {
		t.Run(tc.name, func(t *testing.T) {
			chat := syntheticRcsChat("id", tc.raw)
			chat.Participants[0].ID.Type = tc.typ
			chat.Participants[0].FormattedNumber = tc.formatted
			if got := classifyConversation(chat); got != tc.want {
				t.Fatalf("classification = %s, want %s", got, tc.want)
			}
		})
	}
}

func countHostEvent(host *testHost, kind, code string) int {
	host.mu.Lock()
	defer host.mu.Unlock()
	count := 0
	for _, event := range host.events {
		if event == (eventCode{kind: kind, code: code}) {
			count++
		}
	}
	return count
}

func TestLiveRoutingUpdates(t *testing.T) {
	tests := []struct {
		name   string
		mutate func(*gmproto.Conversation)
		want   int
	}{
		{"timestamp", func(c *gmproto.Conversation) { c.LastMessageTimestamp += 1000 }, 0},
		{"status", func(c *gmproto.Conversation) { c.Status = gmproto.ConversationStatus_ARCHIVED }, 1},
		{"type", func(c *gmproto.Conversation) { c.Type = gmproto.ConversationType_SMS }, 1},
		{"participant", func(c *gmproto.Conversation) { c.Participants[0].ID.Number = "+12025550456" }, 1},
		{"new", func(c *gmproto.Conversation) { c.ConversationID = "new" }, 1},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			chat := syntheticRcsChat("id", "+12025550123")
			link, host := sendReadyIndexedLink(t, chat)
			update := cloneConversation(chat)
			tc.mutate(update)
			link.recordConversationEventFor(link.generation, libgm.StreamSource{}, link.streamEpoch, update)
			if got := countHostEvent(host, "conversation", "updated"); got != tc.want {
				t.Fatalf("updated events = %d, want %d", got, tc.want)
			}
		})
	}
	t.Run("incomplete", func(t *testing.T) {
		link, host := sendReadyIndexedLink(t)
		link.mu.Lock()
		link.invalidateConversationCompletenessLocked()
		link.mu.Unlock()
		link.recordConversationEventFor(link.generation, libgm.StreamSource{}, link.streamEpoch, syntheticRcsChat("new", "+12025550123"))
		if countHostEvent(host, "conversation", "updated") != 0 {
			t.Fatal("incomplete index emitted update")
		}
	})
	t.Run("overflow", func(t *testing.T) {
		link, host := sendReadyIndexedLink(t)
		link.mu.Lock()
		for i := 0; i < conversationEventLimit; i++ {
			link.conversationEvents = append(link.conversationEvents, conversationEvent{GoogleConversationID: fmt.Sprint(i)})
		}
		link.mu.Unlock()
		link.recordConversationEventFor(link.generation, libgm.StreamSource{}, link.streamEpoch, syntheticRcsChat("new", "+12025550123"))
		if countHostEvent(host, "index", "stale") != 1 || countHostEvent(host, "conversation", "updated") != 0 {
			t.Fatal("overflow must signal stale only")
		}
	})
}

func TestQueuedRoutingChangeWakesOnDrain(t *testing.T) {
	chat := syntheticRcsChat("id", "+12025550123")
	link, host := sendReadyIndexedLink(t, chat)
	updated := cloneConversation(chat)
	updated.Status = gmproto.ConversationStatus_ARCHIVED
	timestamp := cloneConversation(updated)
	timestamp.LastMessageTimestamp += 1000
	link.queueEventFor(link.generation, updated)
	link.queueEventFor(link.generation, timestamp)
	link.consumeQueuedEvent(<-link.changes)
	if got := countHostEvent(host, "conversation", "updated"); got != 0 {
		t.Fatalf("events before drain = %d", got)
	}
	link.consumeQueuedEvent(<-link.changes)
	if got := countHostEvent(host, "conversation", "updated"); got != 1 {
		t.Fatalf("events after drain = %d, want 1", got)
	}
}

func TestAbsenceDiagnosticsAreEdgeTriggered(t *testing.T) {
	clean, cleanHost := sendReadyIndexedLink(t, syntheticRcsChat("ok", "+12025550123"))
	_ = clean
	if countHostEvent(cleanHost, "index", "absence_blocked") != 0 || countHostEvent(cleanHost, "index", "absence_clear") != 0 {
		t.Fatal("clean publish emitted absence event")
	}
	blocked := syntheticRcsChat("blocked", "")
	link, host := sendReadyIndexedLink(t, blocked)
	if countHostEvent(host, "index", "absence_blocked") != 1 {
		t.Fatal("blocked publish missing event")
	}
	fixed := syntheticRcsChat("blocked", "+12025550123")
	link.recordConversationEventFor(link.generation, libgm.StreamSource{}, link.streamEpoch, fixed)
	link.recordConversationEventFor(link.generation, libgm.StreamSource{}, link.streamEpoch, fixed)
	if countHostEvent(host, "index", "absence_blocked") != 1 || countHostEvent(host, "index", "absence_clear") != 1 {
		t.Fatal("absence transitions not edge triggered")
	}
}

func TestPointLookupClearsAbsenceBlock(t *testing.T) {
	link, host := sendReadyIndexedLink(t, syntheticRcsChat("blocked", ""))
	if !link.indexConversationsFor(link.generation, link.streamEpoch, []*gmproto.Conversation{syntheticRcsChat("blocked", "+12025550123")}) {
		t.Fatal("point update rejected")
	}
	if got := countHostEvent(host, "index", "absence_clear"); got != 1 {
		t.Fatalf("absence clear events = %d, want 1", got)
	}
}

func TestAbsenceEventsDrainInOrder(t *testing.T) {
	link, host := sendReadyIndexedLink(t)
	link.mu.Lock()
	link.applyConversationsLocked([]*gmproto.Conversation{syntheticRcsChat("blocked", "")})
	link.transitionAbsenceBlockedLocked()
	link.applyConversationsLocked([]*gmproto.Conversation{syntheticRcsChat("blocked", "+12025550123")})
	link.transitionAbsenceBlockedLocked()
	link.mu.Unlock()
	drainer, ok := any(link).(interface{ drainAbsenceEvents() })
	if !ok {
		t.Fatal("absence events have no ordered drainer")
	}
	var wg sync.WaitGroup
	for i := 0; i < 2; i++ {
		wg.Add(1)
		go func() { defer wg.Done(); drainer.drainAbsenceEvents() }()
	}
	wg.Wait()
	host.mu.Lock()
	defer host.mu.Unlock()
	var got []string
	for _, event := range host.events {
		if event.kind == "index" && (event.code == "absence_blocked" || event.code == "absence_clear") {
			got = append(got, event.code)
		}
	}
	if len(got) != 2 || got[0] != "absence_blocked" || got[1] != "absence_clear" {
		t.Fatalf("absence event order = %v", got)
	}
}

type reentrantAbsenceHost struct {
	testHost
	link  *Link
	clear chan struct{}
}

func (host *reentrantAbsenceHost) Event(kind, code string, value, generation, revision int64) {
	host.testHost.Event(kind, code, value, generation, revision)
	if kind == "index" && code == "absence_blocked" {
		host.link.indexConversationsFor(host.link.generation, host.link.streamEpoch, []*gmproto.Conversation{syntheticRcsChat("blocked", "+12025550123")})
	}
	if kind == "index" && code == "absence_clear" {
		close(host.clear)
	}
}

func TestAbsenceHostCanReenterIndexUpdate(t *testing.T) {
	for _, managed := range []bool{false, true} {
		t.Run(fmt.Sprint(managed), func(t *testing.T) {
			link, _ := sendReadyIndexedLink(t)
			host := &reentrantAbsenceHost{link: link, clear: make(chan struct{})}
			link.host = host
			if managed {
				link.outputCond = sync.NewCond(&link.outputMu)
				go link.consumeOutputs()
				t.Cleanup(func() {
					link.outputMu.Lock()
					link.outputClosed = true
					link.outputCond.Signal()
					link.outputMu.Unlock()
				})
			}
			done := make(chan struct{})
			go func() {
				link.indexConversationsFor(link.generation, link.streamEpoch, []*gmproto.Conversation{syntheticRcsChat("blocked", "")})
				close(done)
			}()
			for _, ch := range []<-chan struct{}{done, host.clear} {
				select {
				case <-ch:
				case <-time.After(time.Second):
					t.Fatal("reentrant absence callback deadlocked")
				}
			}
			host.mu.Lock()
			defer host.mu.Unlock()
			if len(host.events) != 2 || host.events[0].code != "absence_blocked" || host.events[1].code != "absence_clear" {
				t.Fatalf("events = %v", host.events)
			}
		})
	}
}

type reentrantLookupHost struct {
	testHost
	link     *Link
	finished chan string
	cleared  chan struct{}
}

func (host *reentrantLookupHost) Event(kind, code string, value, generation, revision int64) {
	host.testHost.Event(kind, code, value, generation, revision)
	if kind == "index" && code == "absence_blocked" {
		host.finished <- host.link.GetConversation("blocked")
		host.link.indexConversationsFor(host.link.generation, host.link.streamEpoch, []*gmproto.Conversation{syntheticRcsChat("blocked", "+12025550123")})
	}
	if kind == "index" && code == "absence_clear" {
		close(host.cleared)
	}
}

func TestAbsenceCallbackCanReenterPublicLookupWhileRPCBusy(t *testing.T) {
	link, _ := sendReadyIndexedLink(t)
	host := &reentrantLookupHost{link: link, finished: make(chan string, 1), cleared: make(chan struct{})}
	link.host = host
	link.outputCond = sync.NewCond(&link.outputMu)
	go link.consumeOutputs()
	t.Cleanup(func() {
		link.outputMu.Lock()
		link.outputClosed = true
		link.outputCond.Signal()
		link.outputMu.Unlock()
	})
	done := make(chan struct{})
	go func() {
		link.rpcMu.Lock()
		link.indexConversationsFor(link.generation, link.streamEpoch, []*gmproto.Conversation{syntheticRcsChat("blocked", "")})
		link.rpcMu.Unlock()
		close(done)
	}()
	for _, ch := range []<-chan struct{}{done, host.cleared} {
		select {
		case <-ch:
		case <-time.After(time.Second):
			t.Fatal("public lookup callback deadlocked")
		}
	}
	if result := <-host.finished; stage2Code(t, result) != "link_unavailable" {
		t.Fatalf("lookup result = %s", result)
	}
	host.mu.Lock()
	defer host.mu.Unlock()
	if len(host.events) != 2 || host.events[0].code != "absence_blocked" || host.events[1].code != "absence_clear" {
		t.Fatalf("events = %v", host.events)
	}
}

func TestGetConversationKeepsRPCLockUntilIndexed(t *testing.T) {
	link, phone, cleanup, _, _ := nativeTargetFixture(t)
	defer cleanup()
	defer phone.openGate()
	phone.configure(func(knobs *fixtureKnobs) {
		knobs.gateSend = true
		knobs.gateAction = gmproto.ActionType_GET_CONVERSATION
	})
	done := make(chan string, 1)
	go func() { done <- link.GetConversation("synthetic-conversation") }()
	awaitNativeTargetRaceAction(t, phone, gmproto.ActionType_GET_CONVERSATION)
	link.mu.Lock()
	phone.openGate()
	deadline := time.After(500 * time.Millisecond)
	lockLost := false
check:
	for {
		if link.rpcMu.TryLock() {
			link.rpcMu.Unlock()
			lockLost = true
			break
		}
		select {
		case <-deadline:
			break check
		case <-time.After(time.Millisecond):
		}
	}
	link.mu.Unlock()
	result := recvWithin(t, done, 4*time.Second)
	if lockLost {
		t.Fatal("RPC lock released before index mutation")
	}
	if code := stage2Code(t, result); code != "conversation_found" {
		t.Fatalf("lookup = %s", code)
	}
}
