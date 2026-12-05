package network

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"reflect"
	"strings"
	"testing"
)

// payloadFixturePath is relative to this package directory (services/connector/bridge/network).
const payloadFixturePath = "../../../../packages/contracts/fixtures/connector-event-payloads.json"

const (
	testNetwork = "fake"
	testAccount = "fake-acct"
	testUUID    = "0f8d3c2e-5b7a-4c1d-9e2f-3a4b5c6d7e8f"
)

type payloadFixture struct {
	Version int           `json:"version"`
	Valid   []payloadCase `json:"valid"`
	Invalid []payloadCase `json:"invalid"`
}

type payloadCase struct {
	Name    string          `json:"name"`
	Kind    string          `json:"kind"`
	Payload json.RawMessage `json:"payload"`
	Reason  string          `json:"reason"`
}

func loadPayloadFixture(t *testing.T) payloadFixture {
	t.Helper()
	data, err := os.ReadFile(payloadFixturePath)
	if err != nil {
		t.Fatalf("read shared payload fixture: %v", err)
	}
	var fixture payloadFixture
	if err := json.Unmarshal(data, &fixture); err != nil {
		t.Fatalf("parse shared payload fixture: %v", err)
	}
	return fixture
}

// decodeValid decodes one JSON document strictly, refusing unknown fields, then validates the
// decoded value. A missing array decodes to nil and fails validation here, before any constructor
// normalizes it.
func decodeValid[T validator](raw []byte) (T, error) {
	var v T
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&v); err != nil {
		return v, err
	}
	return v, v.Validate()
}

// buildFixtureEvent decodes a fixture payload strictly into the struct for its kind and passes
// it through the matching constructor, so decode and validation are both exercised.
func buildFixtureEvent(kind string, raw []byte) (Event, error) {
	switch EventKind(kind) {
	case EventConversation:
		p, err := decodeValid[ConversationPayload](raw)
		if err != nil {
			return Event{}, err
		}
		return NewConversationEvent(testNetwork, testAccount, p)
	case EventMessage:
		p, err := decodeValid[MessagePayload](raw)
		if err != nil {
			return Event{}, err
		}
		return NewMessageEvent(testNetwork, testAccount, p)
	case EventMessageUpdate:
		p, err := decodeValid[MessageUpdatePayload](raw)
		if err != nil {
			return Event{}, err
		}
		return NewMessageUpdateEvent(testNetwork, testAccount, p)
	case EventReactions:
		p, err := decodeValid[ReactionsPayload](raw)
		if err != nil {
			return Event{}, err
		}
		return NewReactionsEvent(testNetwork, testAccount, p)
	case EventRead:
		p, err := decodeValid[ReadPayload](raw)
		if err != nil {
			return Event{}, err
		}
		return NewReadEvent(testNetwork, testAccount, p)
	}
	return Event{}, fmt.Errorf("unknown fixture kind %q", kind)
}

// sameJSON reports whether two JSON documents hold the same values, numbers compared exactly.
func sameJSON(t *testing.T, want, got []byte) bool {
	t.Helper()
	decode := func(raw []byte) any {
		dec := json.NewDecoder(bytes.NewReader(raw))
		dec.UseNumber()
		var v any
		if err := dec.Decode(&v); err != nil {
			t.Fatalf("decode: %v", err)
		}
		return v
	}
	return reflect.DeepEqual(decode(want), decode(got))
}

func TestFixtureCoversEveryKindWithEnoughCases(t *testing.T) {
	fixture := loadPayloadFixture(t)
	if fixture.Version != 1 {
		t.Fatalf("fixture version = %d, want 1", fixture.Version)
	}
	valid := map[string]int{}
	invalid := map[string]int{}
	for _, c := range fixture.Valid {
		valid[c.Kind]++
	}
	for _, c := range fixture.Invalid {
		invalid[c.Kind]++
		if strings.TrimSpace(c.Reason) == "" {
			t.Fatalf("invalid case %q has no reason", c.Name)
		}
	}
	for _, kind := range []EventKind{EventConversation, EventMessage, EventMessageUpdate, EventReactions, EventRead} {
		if valid[string(kind)] < 3 {
			t.Errorf("%s has %d valid cases, want at least 3", kind, valid[string(kind)])
		}
		if invalid[string(kind)] < 6 {
			t.Errorf("%s has %d invalid cases, want at least 6", kind, invalid[string(kind)])
		}
	}
}

func TestFixtureValidCasesDecodeStrictlyAndBuildEvents(t *testing.T) {
	for _, c := range loadPayloadFixture(t).Valid {
		t.Run(c.Name, func(t *testing.T) {
			ev, err := buildFixtureEvent(c.Kind, c.Payload)
			if err != nil {
				t.Fatalf("valid case refused: %v", err)
			}
			if ev.Kind != EventKind(c.Kind) || ev.Network != testNetwork || ev.AccountID != testAccount {
				t.Fatalf("event = %+v", ev)
			}
			if err := ev.Validate(); err != nil {
				t.Fatalf("event invalid: %v", err)
			}
			if !sameJSON(t, c.Payload, ev.Payload) {
				t.Fatalf("constructor dropped or changed fields:\nwant %s\n got %s", c.Payload, ev.Payload)
			}
		})
	}
}

func TestFixtureInvalidCasesAreRefused(t *testing.T) {
	for _, c := range loadPayloadFixture(t).Invalid {
		t.Run(c.Name, func(t *testing.T) {
			if _, err := buildFixtureEvent(c.Kind, c.Payload); err == nil {
				t.Fatalf("invalid case accepted (%s): %s", c.Reason, c.Payload)
			}
		})
	}
}

func TestConstructorsEmitCamelCaseAndOmitAbsentOptionals(t *testing.T) {
	ev, err := NewMessageEvent(testNetwork, testAccount, MessagePayload{
		MessageRef:      "m-1",
		ConversationRef: "c-1",
		Direction:       DirectionIncoming,
		SenderRef:       "u-1",
		Text:            "hi",
		SentAtMs:        1,
		Placeholder:     PlaceholderNone,
	})
	if err != nil {
		t.Fatalf("NewMessageEvent: %v", err)
	}
	for _, key := range []string{"requestId", "senderName", "replyToRef"} {
		if strings.Contains(string(ev.Payload), `"`+key+`"`) {
			t.Errorf("absent optional %q emitted: %s", key, ev.Payload)
		}
	}
	for _, want := range []string{`"sentAtMs":1`, `"attachments":[]`, `"placeholder":"none"`, `"imported":false`, `"direction":"incoming"`} {
		if !strings.Contains(string(ev.Payload), want) {
			t.Errorf("payload missing %s: %s", want, ev.Payload)
		}
	}
}

func TestConstructorsNormalizeNilArraysToEmptyJSONArrays(t *testing.T) {
	conv, err := NewConversationEvent(testNetwork, testAccount, ConversationPayload{
		ConversationRef: "c-1", Type: ConversationDirect, Title: "Alice", UpdatedAtMs: 1,
	})
	if err != nil {
		t.Fatalf("NewConversationEvent: %v", err)
	}
	if !strings.Contains(string(conv.Payload), `"participants":[]`) {
		t.Fatalf("participants not an empty array: %s", conv.Payload)
	}
	reactions, err := NewReactionsEvent(testNetwork, testAccount, ReactionsPayload{
		MessageRef: "m-1", ConversationRef: "c-1", ObservedAtMs: 1,
	})
	if err != nil {
		t.Fatalf("NewReactionsEvent: %v", err)
	}
	if !strings.Contains(string(reactions.Payload), `"reactions":[]`) {
		t.Fatalf("reactions not an empty array: %s", reactions.Payload)
	}
}

func TestConstructorsSetNetworkAccountAndKind(t *testing.T) {
	cases := map[EventKind]func() (Event, error){
		EventConversation: func() (Event, error) {
			return NewConversationEvent(testNetwork, testAccount, ConversationPayload{ConversationRef: "c", Type: ConversationGroup, Title: "T", UpdatedAtMs: 1})
		},
		EventMessageUpdate: func() (Event, error) {
			return NewMessageUpdateEvent(testNetwork, testAccount, MessageUpdatePayload{MessageRef: "m", ConversationRef: "c", Deleted: true, UpdatedAtMs: 1})
		},
		EventRead: func() (Event, error) {
			return NewReadEvent(testNetwork, testAccount, ReadPayload{ConversationRef: "c", ReadThroughRef: "m", ReadAtMs: 1})
		},
	}
	for want, build := range cases {
		ev, err := build()
		if err != nil {
			t.Fatalf("%s: %v", want, err)
		}
		if ev.Kind != want || ev.Network != testNetwork || ev.AccountID != testAccount {
			t.Fatalf("%s: event = %+v", want, ev)
		}
	}
}

func TestConstructorsRefuseInvalidPayloadWithoutEvent(t *testing.T) {
	ev, err := NewReadEvent(testNetwork, testAccount, ReadPayload{ConversationRef: "", ReadThroughRef: "m", ReadAtMs: 1})
	if !errors.Is(err, ErrInvalid) {
		t.Fatalf("err = %v, want ErrInvalid", err)
	}
	if ev.Kind != "" || ev.Payload != nil {
		t.Fatalf("event returned with error: %+v", ev)
	}
}

func TestMessageRequestIDOnlyOnOutgoingEchoes(t *testing.T) {
	base := MessagePayload{
		MessageRef: "m-1", ConversationRef: "c-1", SenderRef: "u-1", Text: "hi",
		SentAtMs: 1, Placeholder: PlaceholderNone, RequestID: testUUID,
	}
	base.Direction = DirectionIncoming
	if _, err := NewMessageEvent(testNetwork, testAccount, base); err == nil {
		t.Fatal("requestId accepted on an incoming message")
	}
	base.Direction = DirectionOutgoing
	if _, err := NewMessageEvent(testNetwork, testAccount, base); err != nil {
		t.Fatalf("requestId refused on an outgoing echo: %v", err)
	}
}

func TestMessageUpdateNeedsExactlyOneOfTextOrDeleted(t *testing.T) {
	text := "edited"
	both := MessageUpdatePayload{MessageRef: "m", ConversationRef: "c", Text: &text, Deleted: true, UpdatedAtMs: 1}
	if _, err := NewMessageUpdateEvent(testNetwork, testAccount, both); err == nil {
		t.Fatal("text and deleted accepted together")
	}
	neither := MessageUpdatePayload{MessageRef: "m", ConversationRef: "c", UpdatedAtMs: 1}
	if _, err := NewMessageUpdateEvent(testNetwork, testAccount, neither); err == nil {
		t.Fatal("neither text nor deleted accepted")
	}
}
