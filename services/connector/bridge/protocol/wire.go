// Package protocol implements the Rust↔Go socket contract (spec §5.2.1): length-prefixed
// framing, strict envelopes and bounded bodies. The Rust codec in
// services/connector/src/bridge_protocol.rs applies the same rules; both read the shared
// fixtures in packages/contracts/fixtures/connector-frames.json.
//
// Peer-credential checks, deadlines on partial reads, boot-token handling and reply matching
// belong to the socket layer.
package protocol

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"strconv"

	"github.com/google/uuid"
)

// ProtocolVersion is carried in every envelope as "v".
const ProtocolVersion = 1

// MaxFrameBytes is the largest frame body, excluding the 4-byte length prefix.
const MaxFrameBytes = 1 << 20

// Bounds shared with the Rust codec. Each one is checked on decode and on encode.
const (
	MediaChunkMaxBytes       = 512 * 1024
	MediaChunkBase64MaxChars = (MediaChunkMaxBytes + 2) / 3 * 4
	MediaMaxBytes            = 32 << 20
	SendTextMaxChars         = 4096
	NetworksMax              = 16
	LoginFieldsMax           = 8
	LoginFieldValueMaxChars  = 256
	EventPayloadMaxBytes     = 512 * 1024
)

// Socket-layer caps. The codec does not enforce them; both peers hold the same numbers.
const (
	MaxActiveLogins   = 2
	MaxMediaFetches   = 4
	MaxQueuedCallback = 256
	MaxReplayIDs      = 4096
)

// Sentinel errors. Wrapped errors carry the specific reason.
var (
	ErrBadLength   = errors.New("frame length outside 1 byte to 1 MiB")
	ErrMalformed   = errors.New("frame is not strict UTF-8 JSON")
	ErrEnvelope    = errors.New("envelope rejected")
	ErrUnsupported = errors.New("unsupported frame type")
	ErrInvalid     = errors.New("body rejected")
)

// UnsupportedError reports an unknown frame type together with the frame id, so the caller
// can answer with error{code:"unsupported"}.
type UnsupportedError struct {
	ID WireUUID
}

func (e UnsupportedError) Error() string { return ErrUnsupported.Error() }

// Is makes errors.Is(err, ErrUnsupported) true.
func (e UnsupportedError) Is(target error) bool { return target == ErrUnsupported }

// WireUUID is a UUID in canonical lowercase hyphenated form. Other spellings are refused.
type WireUUID string

// UnmarshalJSON accepts only the canonical form.
func (u *WireUUID) UnmarshalJSON(data []byte) error {
	var text string
	if err := json.Unmarshal(data, &text); err != nil {
		return fmt.Errorf("%w: uuid must be a string", ErrEnvelope)
	}
	if !isCanonicalUUID(text) {
		return fmt.Errorf("%w: non-canonical uuid", ErrEnvelope)
	}
	*u = WireUUID(text)
	return nil
}

// MarshalJSON writes the string form, refusing any spelling that UnmarshalJSON would refuse.
func (u WireUUID) MarshalJSON() ([]byte, error) {
	if !isCanonicalUUID(string(u)) {
		return nil, fmt.Errorf("%w: non-canonical uuid", ErrEnvelope)
	}
	return json.Marshal(string(u))
}

func isCanonicalUUID(text string) bool {
	parsed, err := uuid.Parse(text)
	return err == nil && parsed.String() == text
}

// NewWireUUID converts a google/uuid value to its canonical wire form.
func NewWireUUID(id uuid.UUID) WireUUID { return WireUUID(id.String()) }

// DecimalU64 is a u64 carried as a canonical decimal JSON string.
type DecimalU64 uint64

// UnmarshalJSON requires a canonical decimal string.
func (d *DecimalU64) UnmarshalJSON(data []byte) error {
	var text string
	if err := json.Unmarshal(data, &text); err != nil {
		return fmt.Errorf("%w: sequence must be a string", ErrInvalid)
	}
	value, err := parseDecimalU64(text)
	if err != nil {
		return err
	}
	*d = DecimalU64(value)
	return nil
}

// MarshalJSON writes the decimal string form.
func (d DecimalU64) MarshalJSON() ([]byte, error) {
	return json.Marshal(strconv.FormatUint(uint64(d), 10))
}

// parseDecimalU64 accepts digits only, with no sign and no leading zero except "0".
func parseDecimalU64(text string) (uint64, error) {
	valid := len(text) > 0 && len(text) <= 20 && (text == "0" || text[0] != '0')
	for i := 0; valid && i < len(text); i++ {
		valid = text[i] >= '0' && text[i] <= '9'
	}
	if !valid {
		return 0, fmt.Errorf("%w: decimal sequence", ErrInvalid)
	}
	value, err := strconv.ParseUint(text, 10, 64)
	if err != nil {
		return 0, fmt.Errorf("%w: decimal sequence", ErrInvalid)
	}
	return value, nil
}

// Body is one §5.2.1 body. The wire type comes from WireType.
type Body interface {
	WireType() string
	Validate() error
}

// Frame is one envelope with its typed body.
type Frame struct {
	ID      WireUUID
	ReplyTo *WireUUID
	Body    Body
}

// envelope is the wire envelope. It is decoded strictly and never exposed.
type envelope struct {
	V       int             `json:"v"`
	ID      WireUUID        `json:"id"`
	ReplyTo *WireUUID       `json:"replyTo,omitempty"`
	Type    string          `json:"type"`
	Body    json.RawMessage `json:"body"`
}

// frameLength validates a length prefix. Zero and oversize lengths are refused before any
// body buffer is allocated.
func frameLength(header [4]byte) (int, error) {
	length := binary.BigEndian.Uint32(header[:])
	if length == 0 || length > MaxFrameBytes {
		return 0, fmt.Errorf("%w: %d", ErrBadLength, length)
	}
	return int(length), nil
}

// Decode decodes one frame body (the JSON after the length prefix).
func Decode(data []byte) (Frame, error) {
	if len(data) == 0 || len(data) > MaxFrameBytes {
		return Frame{}, fmt.Errorf("%w: %d", ErrBadLength, len(data))
	}
	if err := checkStrictJSON(data); err != nil {
		return Frame{}, err
	}
	var env envelope
	if err := decodeStrict(data, &env); err != nil {
		return Frame{}, err
	}
	if env.V != ProtocolVersion {
		return Frame{}, fmt.Errorf("%w: version", ErrEnvelope)
	}
	// The body is an object before its type is read, so a non-object body with an unknown type
	// is malformed rather than unsupported.
	if !isJSONObject(env.Body) {
		return Frame{}, fmt.Errorf("%w: body must be an object", ErrEnvelope)
	}
	body, err := decodeBody(env.Type, env.Body, env.ID)
	if err != nil {
		return Frame{}, err
	}
	if err := body.Validate(); err != nil {
		return Frame{}, err
	}
	return Frame{ID: env.ID, ReplyTo: env.ReplyTo, Body: body}, nil
}

// Encode returns a 4-byte big-endian length followed by the JSON body. The bytes are checked
// with Decode, so an outbound frame meets exactly the rules an inbound one does, including
// duplicate keys inside raw event payloads and the event payload size as sent.
func Encode(frame Frame) ([]byte, error) {
	if frame.Body == nil {
		return nil, fmt.Errorf("%w: missing body", ErrInvalid)
	}
	bodyJSON, err := json.Marshal(frame.Body)
	if err != nil {
		return nil, fmt.Errorf("%w: %w", ErrMalformed, err)
	}
	frameJSON, err := json.Marshal(envelope{
		V:       ProtocolVersion,
		ID:      frame.ID,
		ReplyTo: frame.ReplyTo,
		Type:    frame.Body.WireType(),
		Body:    bodyJSON,
	})
	if err != nil {
		return nil, fmt.Errorf("%w: %w", ErrMalformed, err)
	}
	if _, err := Decode(frameJSON); err != nil {
		return nil, err
	}
	out := make([]byte, 4, 4+len(frameJSON))
	binary.BigEndian.PutUint32(out, uint32(len(frameJSON)))
	return append(out, frameJSON...), nil
}

// ReadFrame reads one length-prefixed frame. The length is checked before the body buffer is
// allocated.
func ReadFrame(reader io.Reader) (Frame, error) {
	var header [4]byte
	if _, err := io.ReadFull(reader, header[:]); err != nil {
		return Frame{}, err
	}
	length, err := frameLength(header)
	if err != nil {
		return Frame{}, err
	}
	body := make([]byte, length)
	if _, err := io.ReadFull(reader, body); err != nil {
		return Frame{}, err
	}
	return Decode(body)
}

// WriteFrame writes one length-prefixed frame.
func WriteFrame(writer io.Writer, frame Frame) error {
	encoded, err := Encode(frame)
	if err != nil {
		return err
	}
	_, err = writer.Write(encoded)
	return err
}

// isJSONObject reports whether raw is a JSON object. A missing value or null is not.
func isJSONObject(raw json.RawMessage) bool {
	var object map[string]json.RawMessage
	return json.Unmarshal(raw, &object) == nil && object != nil
}

func decodeStrict(data []byte, target any) error {
	if err := checkShape(json.RawMessage(data), targetType(target)); err != nil {
		return err
	}
	decoder := json.NewDecoder(bytes.NewReader(data))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(target); err != nil {
		return fmt.Errorf("%w: %v", ErrInvalid, err)
	}
	if _, err := decoder.Token(); err != io.EOF {
		return fmt.Errorf("%w: trailing data", ErrMalformed)
	}
	return nil
}

func decodeBody(kind string, raw json.RawMessage, id WireUUID) (Body, error) {
	var body Body
	var err error
	switch kind {
	case "hello":
		var value Hello
		err = decodeStrict(raw, &value)
		body = value
	case "hello_ok":
		var value HelloOk
		err = decodeStrict(raw, &value)
		body = value
	case "login_start":
		var value LoginStart
		err = decodeStrict(raw, &value)
		body = value
	case "login_input":
		var value LoginInput
		err = decodeStrict(raw, &value)
		body = value
	case "login_cancel":
		var value LoginCancel
		err = decodeStrict(raw, &value)
		body = value
	case "login_step":
		var value LoginStepFrame
		err = decodeStrict(raw, &value)
		body = value
	case "account_state":
		var value AccountState
		err = decodeStrict(raw, &value)
		body = value
	case "event":
		var value Event
		err = decodeStrict(raw, &value)
		body = value
	case "ack":
		var value Ack
		err = decodeStrict(raw, &value)
		body = value
	case "media_fetch":
		var value MediaFetch
		err = decodeStrict(raw, &value)
		body = value
	case "media_chunk":
		var value MediaChunk
		err = decodeStrict(raw, &value)
		body = value
	case "media_error":
		var value MediaError
		err = decodeStrict(raw, &value)
		body = value
	case "media_cancel":
		var value MediaCancel
		err = decodeStrict(raw, &value)
		body = value
	case "send":
		var value Send
		err = decodeStrict(raw, &value)
		body = value
	case "send_result":
		var value SendResult
		err = decodeStrict(raw, &value)
		body = value
	case "logout":
		var value Logout
		err = decodeStrict(raw, &value)
		body = value
	case "pause":
		var value Pause
		err = decodeStrict(raw, &value)
		body = value
	case "resume":
		var value Resume
		err = decodeStrict(raw, &value)
		body = value
	case "error":
		var value ErrorBody
		err = decodeStrict(raw, &value)
		body = value
	default:
		return nil, UnsupportedError{ID: id}
	}
	if err != nil {
		return nil, err
	}
	return body, nil
}
