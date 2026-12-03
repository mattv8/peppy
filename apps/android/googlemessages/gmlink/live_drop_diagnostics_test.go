package gmlink

import (
	"context"
	"reflect"
	"testing"

	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

type diagnosticTestHost struct {
	ownedRecordHost
	events []eventCode
	values []int64
	order  []string
}

func (host *diagnosticTestHost) Event(kind, code string, value, _, _ int64) {
	host.events = append(host.events, eventCode{kind, code})
	host.values = append(host.values, value)
	host.order = append(host.order, kind+"/"+code)
}

func (host *diagnosticTestHost) RcsEvent(record string, generation, revision, streamEpoch int64) {
	host.ownedRecordHost.RcsEvent(record, generation, revision, streamEpoch)
	host.order = append(host.order, "record")
}

func TestLiveDropDiagnostics(t *testing.T) {
	tests := []struct {
		name  string
		code  string
		setup func(*Link)
		empty bool
	}{
		{"missing", "live_dropped_conversation_missing", func(l *Link) { l.conversationRecords = nil }, false},
		{"unsupported", "live_dropped_unsupported_type", func(l *Link) { l.conversationRecords["conversation-1"].Type = gmproto.ConversationType_SMS }, false},
		{"verification", "live_dropped_verification_unavailable", func(l *Link) {
			l.ownerVerification.Capabilities = []string{verificationCapabilityReceive}
			l.conversationRecords["conversation-1"] = typingGroup("conversation-1")
		}, false},
		{"incomplete", "live_dropped_index_incomplete", func(l *Link) { l.conversationIndexComplete = false }, false},
		{"pending", "live_dropped_pending_events", func(l *Link) { l.pendingConversationEvents = 1 }, false},
		{"empty", "live_dropped_conversation_id_empty", func(*Link) {}, true},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			host := &diagnosticTestHost{}
			link := receiveWiringLink(host)
			tc.setup(link)
			message := textMessage(gmproto.MessageStatusType_INCOMING_COMPLETE)
			if tc.empty {
				message.Message.ConversationID = ""
			}
			link.projectRcsEventFor(queuedEvent{generation: 7, streamEpoch: 3}, message)
			if !reflect.DeepEqual(host.events, []eventCode{{"receive", tc.code}}) {
				t.Errorf("events = %v", host.events)
			}
			if !reflect.DeepEqual(host.rcsRecords, []string{`{"code":"conversation_unsupported"}`}) {
				t.Errorf("unexpected projection")
			}
			if !reflect.DeepEqual(host.order, []string{"receive/" + tc.code, "record"}) {
				t.Errorf("output order = %v", host.order)
			}
		})
	}
}

func TestScanCountsDeduplicatedRecords(t *testing.T) {
	type countEvent struct {
		kind, code string
		value      int64
	}
	tests := []struct {
		name          string
		conversations []*gmproto.Conversation
		want          []countEvent
	}{
		{
			"mixed",
			[]*gmproto.Conversation{typingConversation("conversation-1", true), typingConversation("conversation-2", true), {}, {}},
			[]countEvent{{"conversation_scan", "identified", 2}, {"conversation_scan", "unidentified", 1}},
		},
		{
			"empty",
			nil,
			[]countEvent{{"conversation_scan", "identified", 0}, {"conversation_scan", "unidentified", 0}},
		},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			host := &diagnosticTestHost{}
			link := receiveWiringLink(host)
			code, _ := link.scanConversationIndexOnce(context.Background(), 7, 3, func(_ context.Context, request *gmproto.ListConversationsRequest) (*gmproto.ListConversationsResponse, error) {
				if request.GetFolder() == gmproto.ListConversationsRequest_INBOX {
					return &gmproto.ListConversationsResponse{Conversations: tc.conversations}, nil
				}
				return &gmproto.ListConversationsResponse{}, nil
			})
			if code != "ok" {
				t.Fatalf("scan = %s", code)
			}
			var counts []countEvent
			for i, event := range host.events {
				if event.kind == "conversation_scan" && (event.code == "identified" || event.code == "unidentified") {
					counts = append(counts, countEvent{event.kind, event.code, host.values[i]})
				}
			}
			if !reflect.DeepEqual(counts, tc.want) {
				t.Errorf("counts = %v, want %v", counts, tc.want)
			}
		})
	}
}

func TestLiveDropDiagnosticsExcludedEvents(t *testing.T) {
	tests := []struct {
		name   string
		run    func(*Link)
		record bool
	}{
		{"control", func(l *Link) {
			l.conversationIndexComplete = false
			l.projectRcsEventFor(queuedEvent{generation: 7, streamEpoch: 3}, protocolSwitchMessage(gmproto.MessageStatusType_TOMBSTONE_PROTOCOL_SWITCH_TO_TEXT))
		}, true},
		{"tombstone", func(l *Link) {
			l.projectRcsEventFor(queuedEvent{generation: 7, streamEpoch: 3}, protocolSwitchMessage(gmproto.MessageStatusType_TOMBSTONE_PARTICIPANT_JOINED))
		}, false},
		{"fenced", func(l *Link) {
			l.projectRcsEventFor(queuedEvent{generation: 7, streamEpoch: 2}, textMessage(gmproto.MessageStatusType_INCOMING_COMPLETE))
		}, false},
		{"supported", func(l *Link) {
			l.projectRcsEventFor(queuedEvent{generation: 7, streamEpoch: 3}, textMessage(gmproto.MessageStatusType_INCOMING_COMPLETE))
		}, true},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			host := &diagnosticTestHost{}
			link := receiveWiringLink(host)
			tc.run(link)
			if len(host.events) != 0 || (len(host.rcsRecords) != 0) != tc.record {
				t.Errorf("events = %v, record count = %d", host.events, len(host.rcsRecords))
			}
		})
	}
}
