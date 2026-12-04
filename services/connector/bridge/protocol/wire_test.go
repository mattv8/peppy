package protocol

import (
	"bytes"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"os"
	"strings"
	"testing"
)

// fixturePath is relative to this package directory (services/connector/bridge/protocol).
const fixturePath = "../../../../packages/contracts/fixtures/connector-frames.json"

const sampleID = "0f8d3c2e-5b7a-4c1d-9e2f-3a4b5c6d7e8f"

type fixtureCase struct {
	Name   string `json:"name"`
	JSON   string `json:"json"`
	Reason string `json:"reason"`
}

// generatedCase is a compact descriptor: Template holds exactly one FILL token, replaced by
// Fill.Unit repeated Fill.Count times. The Rust test expands descriptors the same way.
type generatedCase struct {
	Name     string `json:"name"`
	Template string `json:"template"`
	Fill     struct {
		Unit  string `json:"unit"`
		Count int    `json:"count"`
	} `json:"fill"`
	Expect string `json:"expect"`
	Reason string `json:"reason"`
}

type fixtureFile struct {
	Valid     []fixtureCase   `json:"valid"`
	Invalid   []fixtureCase   `json:"invalid"`
	Generated []generatedCase `json:"generated"`
}

const fillToken = "FILL"

func loadFixtures(t *testing.T) fixtureFile {
	t.Helper()
	data, err := os.ReadFile(fixturePath)
	if err != nil {
		t.Fatalf("read shared fixtures: %v", err)
	}
	var fixtures fixtureFile
	if err := json.Unmarshal(data, &fixtures); err != nil {
		t.Fatalf("parse shared fixtures: %v", err)
	}
	return fixtures
}

// casesFor returns the explicit and generated cases with the given expectation.
func casesFor(t *testing.T, expect string) []fixtureCase {
	t.Helper()
	fixtures := loadFixtures(t)
	cases := fixtures.Invalid
	if expect == "valid" {
		cases = fixtures.Valid
	}
	for _, g := range fixtures.Generated {
		if g.Expect != expect {
			continue
		}
		if strings.Count(g.Template, fillToken) != 1 {
			t.Fatalf("%s needs exactly one FILL", g.Name)
		}
		expanded := strings.Replace(g.Template, fillToken, strings.Repeat(g.Fill.Unit, g.Fill.Count), 1)
		cases = append(cases, fixtureCase{Name: g.Name, JSON: expanded, Reason: g.Reason})
	}
	return cases
}

func TestGeneratedLimitCasesSitOnBothSidesOfThePayloadBound(t *testing.T) {
	if !hasCase(casesFor(t, "valid"), "event_payload_at_512kib_as_written") {
		t.Fatal("the at-limit payload must be a valid generated case")
	}
	if !hasCase(casesFor(t, "invalid"), "event_payload_512kib_plus_one_as_written") {
		t.Fatal("the one-byte-over payload must be an invalid generated case")
	}
}

func hasCase(cases []fixtureCase, name string) bool {
	for _, c := range cases {
		if c.Name == name {
			return true
		}
	}
	return false
}

func TestSharedValidFixturesDecodeAndReencodeIdentically(t *testing.T) {
	cases := casesFor(t, "valid")
	if len(cases) < 20 {
		t.Fatalf("expected at least 20 valid fixtures, got %d", len(cases))
	}
	for _, c := range cases {
		frame, err := Decode([]byte(c.JSON))
		if err != nil {
			t.Errorf("%s should decode: %v", c.Name, err)
			continue
		}
		first, err := Encode(frame)
		if err != nil {
			t.Errorf("%s should encode: %v", c.Name, err)
			continue
		}
		again, err := Decode(first[4:])
		if err != nil {
			t.Errorf("%s should round trip: %v", c.Name, err)
			continue
		}
		second, err := Encode(again)
		if err != nil {
			t.Errorf("%s should re-encode: %v", c.Name, err)
			continue
		}
		if !bytes.Equal(first, second) {
			t.Errorf("%s: re-encoding is not stable", c.Name)
		}
	}
}

func TestSharedInvalidFixturesAreRefused(t *testing.T) {
	cases := casesFor(t, "invalid")
	if len(cases) < 20 {
		t.Fatalf("expected at least 20 invalid fixtures, got %d", len(cases))
	}
	for _, c := range cases {
		if _, err := Decode([]byte(c.JSON)); err == nil {
			t.Errorf("%s must be refused (%s)", c.Name, c.Reason)
		}
	}
}

func TestUnsupportedTypeCarriesFrameID(t *testing.T) {
	raw := `{"v":1,"id":"` + sampleID + `","type":"bogus","body":{}}`
	_, err := Decode([]byte(raw))
	if !errors.Is(err, ErrUnsupported) {
		t.Fatalf("expected ErrUnsupported, got %v", err)
	}
	var unsupported UnsupportedError
	if !errors.As(err, &unsupported) || string(unsupported.ID) != sampleID {
		t.Fatalf("expected the frame id on UnsupportedError, got %#v", err)
	}
}

func TestNonObjectBodyWithUnknownTypeIsMalformedNotUnsupported(t *testing.T) {
	raw := `{"v":1,"id":"` + sampleID + `","type":"bogus","body":[]}`
	_, err := Decode([]byte(raw))
	if errors.Is(err, ErrUnsupported) {
		t.Fatalf("a non-object body must not be reported as unsupported: %v", err)
	}
	if !errors.Is(err, ErrEnvelope) {
		t.Fatalf("expected ErrEnvelope, got %v", err)
	}
}

func TestFrameLengthRefusesZeroAndOversizeBeforeAllocation(t *testing.T) {
	var zero [4]byte
	if _, err := frameLength(zero); !errors.Is(err, ErrBadLength) {
		t.Fatalf("zero length must be refused, got %v", err)
	}
	var over [4]byte
	binary.BigEndian.PutUint32(over[:], MaxFrameBytes+1)
	if _, err := frameLength(over); !errors.Is(err, ErrBadLength) {
		t.Fatalf("oversize length must be refused, got %v", err)
	}
	var max [4]byte
	binary.BigEndian.PutUint32(max[:], MaxFrameBytes)
	if n, err := frameLength(max); err != nil || n != MaxFrameBytes {
		t.Fatalf("1 MiB must be accepted, got %d, %v", n, err)
	}
}

func TestReadFrameRefusesOversizeHeaderWithoutReadingBody(t *testing.T) {
	var header [4]byte
	binary.BigEndian.PutUint32(header[:], MaxFrameBytes+1)
	_, err := ReadFrame(bytes.NewReader(header[:]))
	if !errors.Is(err, ErrBadLength) {
		t.Fatalf("expected ErrBadLength before any body read, got %v", err)
	}
}

func TestWriteThenReadRoundTripsThroughThePrefix(t *testing.T) {
	seq := DecimalU64(42)
	frame := Frame{ID: WireUUID(sampleID), Body: Ack{Seq: seq}}
	var buffer bytes.Buffer
	if err := WriteFrame(&buffer, frame); err != nil {
		t.Fatalf("write: %v", err)
	}
	if got := int(binary.BigEndian.Uint32(buffer.Bytes()[:4])); got != buffer.Len()-4 {
		t.Fatalf("length prefix %d does not match body %d", got, buffer.Len()-4)
	}
	read, err := ReadFrame(&buffer)
	if err != nil {
		t.Fatalf("read: %v", err)
	}
	if read.ID != frame.ID || read.Body.(Ack).Seq != seq {
		t.Fatalf("round trip changed the frame: %#v", read)
	}
}

func TestEncodeRefusesBodiesThatDecodeWouldRefuse(t *testing.T) {
	long := strings.Repeat("a", SendTextMaxChars+1)
	frame := Frame{ID: WireUUID(sampleID), Body: Send{
		RequestID:       WireUUID(sampleID),
		Network:         "fake-net",
		AccountID:       "acct",
		ConversationRef: "chat",
		Text:            long,
	}}
	if _, err := Encode(frame); err == nil {
		t.Fatal("an oversize send text must not encode")
	}
}

func TestEncodeRefusesNonCanonicalIDs(t *testing.T) {
	frame := Frame{ID: WireUUID(strings.ToUpper(sampleID)), Body: Pause{}}
	if _, err := Encode(frame); err == nil {
		t.Fatal("a non-canonical frame id must not encode")
	}
}

func TestWireUUIDMarshalRefusesNonCanonicalForms(t *testing.T) {
	for _, bad := range []string{strings.ToUpper(sampleID), "{" + sampleID + "}", strings.ReplaceAll(sampleID, "-", "")} {
		if _, err := json.Marshal(WireUUID(bad)); err == nil {
			t.Errorf("%q must not marshal", bad)
		}
	}
	if _, err := json.Marshal(WireUUID(sampleID)); err != nil {
		t.Fatalf("the canonical form must marshal: %v", err)
	}
}

func TestEncodeWritesEmptyListsAsArrays(t *testing.T) {
	ok := Frame{ID: WireUUID(sampleID), Body: HelloOk{BridgeVersion: "0.1.0"}}
	encoded, err := Encode(ok)
	if err != nil {
		t.Fatalf("an empty network list is permitted: %v", err)
	}
	if !strings.Contains(string(encoded), `"networks":[]`) {
		t.Fatalf("empty networks must encode as [], got %s", encoded)
	}
	withFlows := Frame{ID: WireUUID(sampleID), Body: HelloOk{
		BridgeVersion: "0.1.0",
		Networks:      []NetworkDescriptor{{ID: "fake-net", Name: "Fake"}},
	}}
	encoded, err = Encode(withFlows)
	if err != nil {
		t.Fatalf("an empty login flow list is permitted: %v", err)
	}
	if !strings.Contains(string(encoded), `"loginFlows":[]`) {
		t.Fatalf("empty loginFlows must encode as [], got %s", encoded)
	}
	emptyNetworks := []string{}
	hello := Frame{ID: WireUUID(sampleID), Body: Hello{
		Token:    base64.StdEncoding.EncodeToString(make([]byte, 32)),
		StoreKey: base64.StdEncoding.EncodeToString(make([]byte, 32)),
		Networks: &emptyNetworks,
	}}
	encoded, err = Encode(hello)
	if err != nil {
		t.Fatalf("an empty hello network list is permitted: %v", err)
	}
	if !strings.Contains(string(encoded), `"networks":[]`) {
		t.Fatalf("empty hello networks must encode as [], got %s", encoded)
	}
}

func TestEncodeRefusesDuplicateKeysInsideEventPayloads(t *testing.T) {
	frame := Frame{ID: WireUUID(sampleID), Body: Event{
		Seq:       1,
		Network:   "fake-net",
		AccountID: "a",
		Kind:      "message",
		Payload:   json.RawMessage(`{"x":1,"x":2}`),
	}}
	if _, err := Encode(frame); err == nil {
		t.Fatal("a duplicate key in an outbound payload must not encode")
	}
}

func TestEventPayloadLimitIsMeasuredAsWritten(t *testing.T) {
	// Each \u00e9 is six bytes as written. Reserialized it would be two, so only the written
	// form decides whether the payload is at the limit.
	atLimit := `{"x":"` + strings.Repeat(`\u00e9`, 87380) + `"}`
	overLimit := `{"x":"a` + strings.Repeat(`\u00e9`, 87380) + `"}`
	if len(atLimit) != EventPayloadMaxBytes {
		t.Fatalf("test payload is %d bytes, want %d", len(atLimit), EventPayloadMaxBytes)
	}
	event := func(payload string) Body {
		return Event{Seq: 1, Network: "fake-net", AccountID: "a", Kind: "message", Payload: json.RawMessage(payload)}
	}
	if _, err := Encode(Frame{ID: WireUUID(sampleID), Body: event(atLimit)}); err != nil {
		t.Fatalf("a payload at the limit as written must encode: %v", err)
	}
	if _, err := Encode(Frame{ID: WireUUID(sampleID), Body: event(overLimit)}); err == nil {
		t.Fatal("a payload one byte over the limit must not encode")
	}
}

func TestMediaChunkBoundsAreDecodedSizes(t *testing.T) {
	atLimit := base64.StdEncoding.EncodeToString(make([]byte, MediaChunkMaxBytes))
	overLimit := base64.StdEncoding.EncodeToString(make([]byte, MediaChunkMaxBytes+1))
	chunk := func(data string) Body {
		return MediaChunk{FetchID: WireUUID(sampleID), DataBase64: data, Last: true}
	}
	if err := chunk(atLimit).Validate(); err != nil {
		t.Fatalf("a 512 KiB chunk must be accepted: %v", err)
	}
	if err := chunk(overLimit).Validate(); err == nil {
		t.Fatal("a chunk over 512 KiB must be refused")
	}
}

func TestMediaChunkMustFitTheRemainingObject(t *testing.T) {
	chunk := func(offset uint64, size int) Body {
		return MediaChunk{
			FetchID:    WireUUID(sampleID),
			Offset:     offset,
			DataBase64: base64.StdEncoding.EncodeToString(make([]byte, size)),
			Last:       true,
		}
	}
	lastFit := uint64(MediaMaxBytes - MediaChunkMaxBytes)
	if err := chunk(lastFit, MediaChunkMaxBytes).Validate(); err != nil {
		t.Fatalf("an exact-fit final chunk must be accepted: %v", err)
	}
	if err := chunk(MediaMaxBytes-4, 5).Validate(); err == nil {
		t.Fatal("a chunk running past the 32 MiB object must be refused")
	}
	if err := chunk(MediaMaxBytes, 1).Validate(); err == nil {
		t.Fatal("data at the 32 MiB offset must be refused")
	}
	if err := chunk(MediaMaxBytes, 0).Validate(); err != nil {
		t.Fatalf("an empty chunk at the end must be accepted: %v", err)
	}
}

func TestLoginStepKeepsTheDecodedFields(t *testing.T) {
	raw := `{"v":1,"id":"` + sampleID + `","type":"login_step","body":{"loginId":"1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d","stepSeq":1,"step":{"type":"display_qr","data":"2@qr-payload","expiresAt":"2026-12-04T10:00:20Z"}}}`
	frame, err := Decode([]byte(raw))
	if err != nil {
		t.Fatalf("decode: %v", err)
	}
	step, ok := frame.Body.(LoginStepFrame)
	if !ok {
		t.Fatalf("expected a login step, got %T", frame.Body)
	}
	qr, ok := step.Step.(DisplayQR)
	if !ok || qr.Data != "2@qr-payload" || qr.ExpiresAt != "2026-12-04T10:00:20Z" {
		t.Fatalf("the decoded step lost its fields: %#v", step.Step)
	}
}

func TestDecimalSequencesAreCanonical(t *testing.T) {
	if v, err := parseDecimalU64("18446744073709551615"); err != nil || v != 1<<64-1 {
		t.Fatalf("u64 max must parse, got %d, %v", v, err)
	}
	for _, bad := range []string{"", "01", "+1", "-1", " 1", "18446744073709551616", "1.0"} {
		if _, err := parseDecimalU64(bad); err == nil {
			t.Errorf("%q must be refused", bad)
		}
	}
}
