package protocol

import (
	"bytes"
	"encoding/json"
)

// CanonicalEvent checks an event before the host stores it. The raw payload size is checked
// first, then the strict JSON rules (duplicate keys at any depth, lone surrogates, trailing data),
// then the body bounds. The returned event carries the compacted payload, which is the form that
// is stored and sent.
func CanonicalEvent(ev Event) (Event, error) {
	if len(ev.Payload) > EventPayloadMaxBytes {
		return Event{}, invalid("event payload size")
	}
	if err := checkStrictJSON(ev.Payload); err != nil {
		return Event{}, err
	}
	var compact bytes.Buffer
	if err := json.Compact(&compact, ev.Payload); err != nil {
		return Event{}, invalid("event payload")
	}
	ev.Payload = json.RawMessage(compact.Bytes())
	if err := ev.Validate(); err != nil {
		return Event{}, err
	}
	return ev, nil
}
