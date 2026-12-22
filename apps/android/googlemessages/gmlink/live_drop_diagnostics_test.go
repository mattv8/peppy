package gmlink

import (
	"context"
	"encoding/json"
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
			expected := `{"code":"conversation_unsupported","google_conversation_id":"conversation-1"}`
			if tc.empty {
				expected = `{"code":"conversation_unsupported"}`
			}
			if !reflect.DeepEqual(host.rcsRecords, []string{expected}) {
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

func TestUpgradeTombstoneIsInformational(t *testing.T) {
	statuses := map[gmproto.MessageStatusType]int32{
		gmproto.MessageStatusType_TOMBSTONE_PROTOCOL_SWITCH_TO_RCS:                           215,
		gmproto.MessageStatusType_TOMBSTONE_PROTOCOL_SWITCH_TO_ENCRYPTED_RCS:                 216,
		gmproto.MessageStatusType_TOMBSTONE_PROTOCOL_SWITCH_TO_ENCRYPTED_RCS_INFO:            219,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_PROTOCOL_SWITCH_TEXT_TO_E2EE:      235,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_PROTOCOL_SWITCH_RCS_TO_E2EE:       237,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_PROTOCOL_SWITCH_E2EE_TO_RCS:       238,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_GROUP_PROTOCOL_SWITCH_RCS_TO_E2EE: 233,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_GROUP_PROTOCOL_SWITCH_E2EE_TO_RCS: 234,
	}
	for status, value := range statuses {
		if int32(status) != value || protocolSwitchCode(status) != "" || !knownInformationalTombstone(status) {
			t.Errorf("upgrade status %s = %d is not informational", status, status)
		}
		host := &diagnosticTestHost{}
		link := receiveWiringLink(host)
		link.projectRcsEventFor(queuedEvent{generation: 7, streamEpoch: 3}, protocolSwitchMessage(status))
		if !reflect.DeepEqual(host.events, []eventCode{{"receive", "upgrade_tombstone_ignored"}}) || len(host.rcsRecords) != 0 {
			t.Errorf("upgrade %s: events = %v, records = %v", status, host.events, host.rcsRecords)
		}
		page := projectRcsPage(&gmproto.ListMessagesResponse{Messages: []*gmproto.Message{textMessage(status).Message}}, typingConversation("conversation-1", true))
		if len(page.Signals) != 0 || len(page.Records) != 0 || page.Skipped != 0 {
			t.Errorf("upgrade %s: history = %+v", status, page)
		}
	}
	for value := range gmproto.MessageStatusType_name {
		status := gmproto.MessageStatusType(value)
		if protocolSwitchCode(status) != "" && knownInformationalTombstone(status) {
			t.Errorf("status %s is both a switch and informational", status)
		}
	}
}

func TestUpgradeTombstoneDiagnosticFences(t *testing.T) {
	for _, tc := range []struct {
		name       string
		queued     queuedEvent
		unverified bool
		want       bool
	}{
		{"current", queuedEvent{generation: 7, streamEpoch: 3}, false, true},
		{"epoch", queuedEvent{generation: 7, streamEpoch: 2}, false, false},
		{"generation", queuedEvent{generation: 6, streamEpoch: 3}, false, false},
		{"unverified", queuedEvent{generation: 7, streamEpoch: 3}, true, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			host := &diagnosticTestHost{}
			link := receiveWiringLink(host)
			if tc.unverified {
				link.ownerVerification = nil
			}
			link.projectRcsEventFor(tc.queued, protocolSwitchMessage(gmproto.MessageStatusType_TOMBSTONE_PROTOCOL_SWITCH_TO_RCS))
			if (len(host.events) == 1 && host.events[0] == (eventCode{"receive", "upgrade_tombstone_ignored"})) != tc.want || len(host.events) > 1 || len(host.rcsRecords) != 0 {
				t.Fatalf("events = %v, records = %v", host.events, host.rcsRecords)
			}
		})
	}
}

func TestLivePendingConversationDoesNotDropMessage(t *testing.T) {
	host := &diagnosticTestHost{}
	link := receiveWiringLink(host)
	link.pendingConversationEvents = 1
	link.projectRcsEventFor(queuedEvent{generation: 7, streamEpoch: 3}, textMessage(gmproto.MessageStatusType_INCOMING_COMPLETE))
	var projection rcsProjection
	if len(host.events) != 0 || len(host.rcsRecords) != 1 || json.Unmarshal([]byte(host.rcsRecords[0]), &projection) != nil || projection.Code != "ok" || projection.Record == nil {
		t.Fatalf("events = %v, records = %v", host.events, host.rcsRecords)
	}
}

func TestUnsupportedConversationIDOnlyForRcs(t *testing.T) {
	for _, tc := range []struct {
		name        string
		messageType int64
		id          string
		want        string
	}{
		{"rcs", rcsMessageType, "conversation-1", "conversation-1"},
		{"other", 1, "conversation-1", ""},
		{"empty", rcsMessageType, "", ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			host := &diagnosticTestHost{}
			link := receiveWiringLink(host)
			link.conversationRecords = nil
			message := textMessage(gmproto.MessageStatusType_INCOMING_COMPLETE)
			message.Message.Type = tc.messageType
			message.Message.ConversationID = tc.id
			link.projectRcsEventFor(queuedEvent{generation: 7, streamEpoch: 3}, message)
			var projection rcsProjection
			if len(host.rcsRecords) != 1 || json.Unmarshal([]byte(host.rcsRecords[0]), &projection) != nil || projection.Code != "conversation_unsupported" || projection.GoogleConversationID != tc.want {
				t.Fatalf("records = %v", host.rcsRecords)
			}
		})
	}
}
