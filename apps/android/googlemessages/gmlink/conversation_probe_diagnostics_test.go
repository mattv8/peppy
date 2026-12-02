package gmlink

import (
	"context"
	"errors"
	"reflect"
	"testing"
	"time"

	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

// probeBasisOf builds the basis a clean index would keep for these conversations.
func probeBasisOf(conversations ...*gmproto.Conversation) *conversationProbeBasis {
	basis := &conversationProbeBasis{records: map[string]*gmproto.Conversation{}}
	for _, conversation := range conversations {
		if id := conversation.GetConversationID(); id != "" {
			basis.records[id] = conversation
		} else {
			basis.unidentified = append(basis.unidentified, conversation)
		}
	}
	return basis
}

// probeRefreshCodes returns the conversation_refresh codes the host saw, in order.
func probeRefreshCodes(host *testHost) []string {
	host.mu.Lock()
	defer host.mu.Unlock()
	var codes []string
	for _, event := range host.events {
		if event.kind == "conversation_refresh" {
			codes = append(codes, event.code)
		}
	}
	return codes
}

// TestProbeMissReasonPrecedesProbeMissed pins one sub-reason (381-389) for each miss path, in the fixed order
// the probe emits them: the sub-reason, then probe_dedup_would_match when it applies, then probe_missed.
func TestProbeMissReasonPrecedesProbeMissed(t *testing.T) {
	synthetic := func() *gmproto.Conversation { return syntheticRcsChat("synthetic-chat", "+12025550123") }
	blank := func(number string) *gmproto.Conversation {
		return stage2Conversation("", stage2Participant(number, true, false))
	}
	cases := []struct {
		name    string
		basis   []*gmproto.Conversation
		page    func() []*gmproto.Conversation
		loadErr bool
		ceiling bool
		want    []string
	}{
		{
			name: "load failure", basis: []*gmproto.Conversation{synthetic()}, loadErr: true,
			want: []string{"probe_miss_load_failed", "probe_missed"},
		},
		{
			name: "empty page", basis: []*gmproto.Conversation{synthetic()}, page: func() []*gmproto.Conversation { return nil },
			want: []string{"probe_miss_empty_page", "probe_missed"},
		},
		{
			name: "identified missing", basis: []*gmproto.Conversation{synthetic()},
			page: func() []*gmproto.Conversation {
				return []*gmproto.Conversation{syntheticRcsChat("other-chat", "+12025550123")}
			},
			want: []string{"probe_miss_identified_missing", "probe_missed"},
		},
		{
			name: "identified last message only", basis: []*gmproto.Conversation{synthetic()},
			page: func() []*gmproto.Conversation {
				changed := synthetic()
				changed.LastMessageTimestamp = 1_800_000_000_000_000
				return []*gmproto.Conversation{changed}
			},
			want: []string{"probe_miss_identified_last_message", "probe_missed"},
		},
		{
			name: "identified participant", basis: []*gmproto.Conversation{synthetic()},
			page: func() []*gmproto.Conversation {
				changed := synthetic()
				changed.Participants[0].ID.Number = "+12025550199"
				return []*gmproto.Conversation{changed}
			},
			want: []string{"probe_miss_identified_participants", "probe_missed"},
		},
		{
			name: "identified other served field", basis: []*gmproto.Conversation{synthetic()},
			page: func() []*gmproto.Conversation {
				changed := synthetic()
				changed.Name = "Renamed synthetic chat"
				return []*gmproto.Conversation{changed}
			},
			want: []string{"probe_miss_identified_other", "probe_missed"},
		},
		{
			name: "unidentified missing", basis: []*gmproto.Conversation{blank("+12025550123")},
			page: func() []*gmproto.Conversation { return []*gmproto.Conversation{blank("+12025550999")} },
			want: []string{"probe_miss_unidentified_missing", "probe_missed"},
		},
		{
			// The second copy finds the only basis copy already consumed. Collapsing the exact copies matches,
			// so probe_dedup_would_match follows the sub-reason.
			name: "unidentified multiplicity of exact copies", basis: []*gmproto.Conversation{blank("+12025550123")},
			page: func() []*gmproto.Conversation {
				return []*gmproto.Conversation{blank("+12025550123"), blank("+12025550123")}
			},
			want: []string{"probe_miss_unidentified_multiplicity", "probe_dedup_would_match", "probe_missed"},
		},
		{
			// Two protobuf-distinct blank rows: the second has no equal basis row, and collapsing copies changes nothing.
			name: "distinct unidentified rows do not dedup", basis: []*gmproto.Conversation{blank("+12025550123")},
			page: func() []*gmproto.Conversation {
				return []*gmproto.Conversation{blank("+12025550123"), blank("+12025550999")}
			},
			want: []string{"probe_miss_unidentified_missing", "probe_missed"},
		},
		{
			name: "two-hour ceiling expires during the page", basis: []*gmproto.Conversation{synthetic()}, ceiling: true,
			page: func() []*gmproto.Conversation { return []*gmproto.Conversation{synthetic()} },
			want: []string{"probe_miss_ceiling_expired", "probe_missed"},
		},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			link, host, clock := probeLink(t, c.basis...)
			retireAndReopen(link, clock)
			if c.ceiling {
				clock.Advance(conversationFullScanMaxAge - time.Minute - 2*time.Second)
			}
			loader := &probeLoader{}
			loader.answer = func(call int, request *gmproto.ListConversationsRequest) (*gmproto.ListConversationsResponse, error) {
				if c.loadErr && request.GetFolder() == gmproto.ListConversationsRequest_INBOX && call == 0 {
					return nil, errors.New("synthetic load failure")
				}
				if c.ceiling && call == 0 {
					clock.Advance(2 * time.Minute)
				}
				if request.GetFolder() != gmproto.ListConversationsRequest_INBOX || c.page == nil {
					return &gmproto.ListConversationsResponse{}, nil
				}
				return &gmproto.ListConversationsResponse{Conversations: c.page()}, nil
			}
			ensureWith(link, loader)

			codes := probeRefreshCodes(host)
			missed := -1
			for i, code := range codes {
				if code == "probe_missed" {
					missed = i
					break
				}
			}
			if missed < 0 {
				t.Fatalf("no probe_missed in %v", codes)
			}
			if got := codes[:missed+1]; !reflect.DeepEqual(got, c.want) {
				t.Fatalf("probe events = %v, want %v", got, c.want)
			}
		})
	}
}

// TestProbeMissReasonNamesFirstFailingRow checks the reason names for each served-field difference.
func TestProbeMissReasonNamesFirstFailingRow(t *testing.T) {
	basis := probeBasisOf(syntheticRcsChat("synthetic-chat", "+12025550123"))
	reasonFor := func(mutate func(*gmproto.Conversation)) string {
		conversation := syntheticRcsChat("synthetic-chat", "+12025550123")
		mutate(conversation)
		return classifyConversationProbeMiss(basis, &gmproto.ListConversationsResponse{Conversations: []*gmproto.Conversation{conversation}})
	}
	if got := reasonFor(func(c *gmproto.Conversation) { c.LastMessageTimestamp = 1_800_000_000_000_000 }); got != probeMissIdentifiedLastMessage {
		t.Fatalf("last message reason = %q", got)
	}
	if got := reasonFor(func(c *gmproto.Conversation) { c.Participants[0].ID.Number = "+12025550199" }); got != probeMissIdentifiedParticipants {
		t.Fatalf("participant reason = %q", got)
	}
	if got := reasonFor(func(c *gmproto.Conversation) { c.Name = "Renamed synthetic chat" }); got != probeMissIdentifiedOther {
		t.Fatalf("name reason = %q", got)
	}
}

// TestSupersededRetryPrecedesSupersededIndexStale proves the self-stale after exhausted superseded attempts is preceded by superseded_retry.
func TestSupersededRetryPrecedesSupersededIndexStale(t *testing.T) {
	link, host := sendReadyIndexedLink(t)
	inboxPages := 0
	link.refreshConversationIndexWith(context.Background(), link.generation, link.streamEpoch, eventDuringInboxScan(link, conversationRefreshAttempts, &inboxPages))

	host.mu.Lock()
	events := append([]eventCode(nil), host.events...)
	host.mu.Unlock()
	retry := eventCode{kind: "conversation_refresh", code: "superseded_retry"}
	for i, event := range events {
		if event != (eventCode{kind: "index", code: "stale"}) {
			continue
		}
		if i == 0 || events[i-1] != retry {
			t.Fatalf("index stale at %d is not preceded by superseded_retry: %v", i, events)
		}
		return
	}
	t.Fatalf("no index stale event: %v", events)
}

// TestProbeMissClassifierAgreesWithProbeMatches checks conversationProbeMatches and the classifier against fixed
// expectations over the served-field, identity and duplicate shapes the probe tests use. A miss has a sub-reason;
// a match has none.
func TestProbeMissClassifierAgreesWithProbeMatches(t *testing.T) {
	chat := func() *gmproto.Conversation { return syntheticRcsChat("synthetic-chat", "+12025550123") }
	blank := func(number string) *gmproto.Conversation {
		return stage2Conversation("", stage2Participant(number, true, false))
	}
	changed := func(mutate func(*gmproto.Conversation)) *gmproto.Conversation {
		conversation := chat()
		mutate(conversation)
		return conversation
	}
	cases := []struct {
		name       string
		basis      []*gmproto.Conversation
		page       []*gmproto.Conversation
		wantMatch  bool
		wantReason string
	}{
		{name: "identical identified page", basis: []*gmproto.Conversation{chat()}, page: []*gmproto.Conversation{chat()}, wantMatch: true},
		{name: "last message timestamp", basis: []*gmproto.Conversation{chat()}, page: []*gmproto.Conversation{changed(func(c *gmproto.Conversation) { c.LastMessageTimestamp = 1_800_000_000_000_000 })}, wantReason: probeMissIdentifiedLastMessage},
		{name: "participant", basis: []*gmproto.Conversation{chat()}, page: []*gmproto.Conversation{changed(func(c *gmproto.Conversation) { c.Participants[0].ID.Number = "+12025550199" })}, wantReason: probeMissIdentifiedParticipants},
		{name: "type", basis: []*gmproto.Conversation{chat()}, page: []*gmproto.Conversation{changed(func(c *gmproto.Conversation) { c.Type = gmproto.ConversationType_SMS })}, wantReason: probeMissIdentifiedOther},
		{name: "status", basis: []*gmproto.Conversation{chat()}, page: []*gmproto.Conversation{changed(func(c *gmproto.Conversation) { c.Status = gmproto.ConversationStatus_ARCHIVED })}, wantReason: probeMissIdentifiedOther},
		{name: "name", basis: []*gmproto.Conversation{chat()}, page: []*gmproto.Conversation{changed(func(c *gmproto.Conversation) { c.Name = "Renamed synthetic chat" })}, wantReason: probeMissIdentifiedOther},
		{name: "unknown identified id", basis: []*gmproto.Conversation{chat()}, page: []*gmproto.Conversation{syntheticRcsChat("other-chat", "+12025550123")}, wantReason: probeMissIdentifiedMissing},
		{name: "empty page, empty basis", wantMatch: true},
		{name: "empty page, non-empty basis", basis: []*gmproto.Conversation{chat()}, wantReason: probeMissEmptyPage},
		{name: "identical unidentified row", basis: []*gmproto.Conversation{blank("+12025550123")}, page: []*gmproto.Conversation{blank("+12025550123")}, wantMatch: true},
		{name: "unidentified row, no basis copy", basis: []*gmproto.Conversation{blank("+12025550123")}, page: []*gmproto.Conversation{blank("+12025550999")}, wantReason: probeMissUnidentifiedMissing},
		{name: "two copies against one copy", basis: []*gmproto.Conversation{blank("+12025550123")}, page: []*gmproto.Conversation{blank("+12025550123"), blank("+12025550123")}, wantReason: probeMissUnidentifiedMultiplicity},
		{name: "two distinct unidentified rows", basis: []*gmproto.Conversation{blank("+12025550123")}, page: []*gmproto.Conversation{blank("+12025550123"), blank("+12025550999")}, wantReason: probeMissUnidentifiedMissing},
		{name: "identified and unidentified rows in another order", basis: []*gmproto.Conversation{chat(), blank("+12025550123")}, page: []*gmproto.Conversation{blank("+12025550123"), chat()}, wantMatch: true},
	}
	link := &Link{}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			basis := probeBasisOf(c.basis...)
			response := &gmproto.ListConversationsResponse{Conversations: c.page}
			if got := link.conversationProbeMatches(basis, response); got != c.wantMatch {
				t.Fatalf("conversationProbeMatches = %v, want %v", got, c.wantMatch)
			}
			if got := classifyConversationProbeMiss(basis, response); got != c.wantReason {
				t.Fatalf("classifier reason = %q, want %q", got, c.wantReason)
			}
		})
	}
}

// TestProbeMissReasonIsTheFirstFailingRowInPageOrder gives pages with two or more failing rows. The reason must
// name the row that comes first in page order, in both orders.
func TestProbeMissReasonIsTheFirstFailingRowInPageOrder(t *testing.T) {
	chat := func() *gmproto.Conversation { return syntheticRcsChat("synthetic-chat", "+12025550123") }
	participantChanged := func() *gmproto.Conversation {
		conversation := chat()
		conversation.Participants[0].ID.Number = "+12025550199"
		return conversation
	}
	lastMessageChanged := func() *gmproto.Conversation {
		conversation := chat()
		conversation.LastMessageTimestamp = 1_800_000_000_000_000
		return conversation
	}
	unmatchedBlank := func() *gmproto.Conversation {
		return stage2Conversation("", stage2Participant("+12025550999", true, false))
	}
	basis := probeBasisOf(chat(), stage2Conversation("", stage2Participant("+12025550123", true, false)))
	cases := []struct {
		name string
		page []*gmproto.Conversation
		want string
	}{
		{name: "participant change then unmatched blank", page: []*gmproto.Conversation{participantChanged(), unmatchedBlank()}, want: probeMissIdentifiedParticipants},
		{name: "unmatched blank then participant change", page: []*gmproto.Conversation{unmatchedBlank(), participantChanged()}, want: probeMissUnidentifiedMissing},
		{name: "last message change then participant change", page: []*gmproto.Conversation{lastMessageChanged(), participantChanged()}, want: probeMissIdentifiedLastMessage},
		{name: "participant change then last message change", page: []*gmproto.Conversation{participantChanged(), lastMessageChanged()}, want: probeMissIdentifiedParticipants},
	}
	link := &Link{}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			response := &gmproto.ListConversationsResponse{Conversations: c.page}
			if link.conversationProbeMatches(basis, response) {
				t.Fatal("page with failing rows matched")
			}
			if got := classifyConversationProbeMiss(basis, response); got != c.want {
				t.Fatalf("classifier reason = %q, want %q", got, c.want)
			}
		})
	}
}
