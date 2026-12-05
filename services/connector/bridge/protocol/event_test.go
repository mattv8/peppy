package protocol

import (
	"encoding/json"
	"strings"
	"testing"
)

func eventWithPayload(payload string) Event {
	return Event{Network: "fake", AccountID: "acct-1", Kind: "message", Payload: json.RawMessage(payload)}
}

func TestCanonicalEventRejectsDuplicateKeysAtAnyDepth(t *testing.T) {
	for _, payload := range []string{
		`{"a":1,"a":2}`,
		`{"outer":{"inner":{"k":1,"k":2}}}`,
		`{"list":[{"x":1,"x":1}]}`,
	} {
		if _, err := CanonicalEvent(eventWithPayload(payload)); err == nil {
			t.Fatalf("payload %s: duplicate key accepted", payload)
		}
	}
}

func TestCanonicalEventRejectsLoneSurrogate(t *testing.T) {
	if _, err := CanonicalEvent(eventWithPayload(`{"text":"\ud800"}`)); err == nil {
		t.Fatal("lone surrogate accepted")
	}
}

func TestCanonicalEventRejectsOversizedPayloadBeforeParsing(t *testing.T) {
	// Not valid JSON on purpose: the size check must come first and must fail without parsing.
	payload := strings.Repeat("x", EventPayloadMaxBytes+1)
	if _, err := CanonicalEvent(eventWithPayload(payload)); err == nil {
		t.Fatal("oversized payload accepted")
	}
}

func TestCanonicalEventCompactsPayloadOnce(t *testing.T) {
	ev, err := CanonicalEvent(eventWithPayload("{ \"text\" : \"hi\" }"))
	if err != nil {
		t.Fatal(err)
	}
	if string(ev.Payload) != `{"text":"hi"}` {
		t.Fatalf("payload not canonical: %s", ev.Payload)
	}
}
