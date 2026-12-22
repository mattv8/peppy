package protocol

import (
	"encoding/json"
	"strings"
	"testing"

	"github.com/mattv8/peppy/services/connector/bridge/internal/validate"
)

// atByteCapID is 64 four-byte runes: 64 runes (under the 128 rune cap) and 256 bytes (at the
// store's byte cap).
func atByteCapID() string { return strings.Repeat("🦄", validate.AccountIDMaxBytes/4) }

// overByteCapID is 65 four-byte runes: 65 runes (under the rune cap) and 260 bytes (over the
// byte cap). This is the bug window: short enough in characters to pass checkText, long enough
// in bytes to be rejected by every store path.
func overByteCapID() string { return strings.Repeat("🦄", validate.AccountIDMaxBytes/4+1) }

// TestAccountIDBodiesRejectOverByteCap checks every body that carries an AccountID rejects an
// id that exceeds the store's byte cap while staying under the rune cap.
func TestAccountIDBodiesRejectOverByteCap(t *testing.T) {
	over := overByteCapID()
	at := atByteCapID()

	cases := []struct {
		name string
		body any
	}{
		{"event", Event{Network: "fake", AccountID: over, Kind: "message", Payload: json.RawMessage(`{}`)}},
		{"account_state", AccountState{Network: "fake", AccountID: over, State: "connected"}},
		{"send", Send{RequestID: sampleID, Network: "fake", AccountID: over, ConversationRef: "c", Text: "t"}},
		{"logout", Logout{Network: "fake", AccountID: over}},
		{"media_fetch", MediaFetch{FetchID: sampleID, Network: "fake", AccountID: over, MediaRef: "m", MaxBytes: 1}},
		{"complete", Complete{Type: "complete", AccountID: over, DisplayName: "n"}},
	}
	for _, c := range cases {
		validator, ok := c.body.(interface{ Validate() error })
		if !ok {
			t.Fatalf("%s: body does not implement Validate", c.name)
		}
		if err := validator.Validate(); err == nil {
			t.Errorf("%s: over-byte-cap account id accepted", c.name)
		}
	}

	// The at-byte-cap id must be accepted by every body.
	for _, c := range []struct {
		name string
		body any
	}{
		{"event", Event{Network: "fake", AccountID: at, Kind: "message", Payload: json.RawMessage(`{}`)}},
		{"account_state", AccountState{Network: "fake", AccountID: at, State: "connected"}},
		{"send", Send{RequestID: sampleID, Network: "fake", AccountID: at, ConversationRef: "c", Text: "t"}},
		{"logout", Logout{Network: "fake", AccountID: at}},
		{"media_fetch", MediaFetch{FetchID: sampleID, Network: "fake", AccountID: at, MediaRef: "m", MaxBytes: 1}},
		{"complete", Complete{Type: "complete", AccountID: at, DisplayName: "n"}},
	} {
		validator := c.body.(interface{ Validate() error })
		if err := validator.Validate(); err != nil {
			t.Errorf("%s: at-byte-cap account id rejected: %v", c.name, err)
		}
	}
}
