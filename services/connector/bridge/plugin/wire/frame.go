// Package wire implements the plugin transport protocol.
package wire

import (
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"regexp"
	"time"
	"unicode/utf8"
)

const (
	Version      = 1
	MaxFrame     = 1 << 20
	MaxInFlight  = 64
	WriteTimeout = 10 * time.Second
	MaxChunk     = 256 << 10
)

type Envelope struct {
	V  int             `json:"v"`
	ID string          `json:"id"`
	Re string          `json:"re,omitempty"`
	M  string          `json:"m,omitempty"`
	B  json.RawMessage `json:"b,omitempty"`
	E  *Error          `json:"e,omitempty"`
}

type Error struct {
	Code    string `json:"code"`
	Message string `json:"message,omitempty"`
}

var uuidV4 = regexp.MustCompile(`^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-4[0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}$`)

const (
	maxErrorCodeBytes    = 64
	maxErrorMessageBytes = 1 << 10
)

var errorCodePattern = regexp.MustCompile(`^[a-z][a-z0-9_]*$`)

// validateFrame enforces the envelope shape. A request carries a body and no error. A reply
// carries exactly one of a body or an error, and an error has a short snake_case code and a
// bounded message.
func validateFrame(e Envelope) error {
	if e.V != Version || !uuidV4.MatchString(e.ID) {
		return errors.New("wire: invalid envelope")
	}
	if e.Re == "" {
		if e.M == "" || e.E != nil || len(e.B) == 0 {
			return errors.New("wire: invalid request")
		}
		return nil
	}
	if e.M != "" || !uuidV4.MatchString(e.Re) || (len(e.B) == 0) == (e.E == nil) {
		return errors.New("wire: invalid reply")
	}
	if e.E != nil {
		return validateError(*e.E)
	}
	return nil
}

func validateError(e Error) error {
	if len(e.Code) > maxErrorCodeBytes || !errorCodePattern.MatchString(e.Code) {
		return errors.New("wire: invalid error code")
	}
	if len(e.Message) > maxErrorMessageBytes {
		return errors.New("wire: error message too long")
	}
	return nil
}

func ReadFrame(r io.Reader) (Envelope, error) {
	var e Envelope
	var n uint32
	if err := binary.Read(r, binary.BigEndian, &n); err != nil {
		return e, err
	}
	if n > MaxFrame {
		return e, errors.New("wire: oversized frame")
	}
	body := make([]byte, n)
	defer clear(body)
	if _, err := io.ReadFull(r, body); err != nil {
		return e, err
	}
	if !utf8.Valid(body) {
		return e, errors.New("wire: invalid UTF-8")
	}
	if err := json.Unmarshal(body, &e); err != nil {
		return e, err
	}
	return e, validateFrame(e)
}

func WriteFrame(w io.Writer, e Envelope) error {
	if err := validateFrame(e); err != nil {
		return err
	}
	body, err := json.Marshal(e)
	if err != nil {
		return err
	}
	if len(body) > MaxFrame {
		return errors.New("wire: oversized frame")
	}
	defer clear(body)
	frame := make([]byte, 4+len(body))
	defer clear(frame)
	binary.BigEndian.PutUint32(frame, uint32(len(body)))
	copy(frame[4:], body)
	n, err := w.Write(frame)
	if err != nil {
		return err
	}
	if n != len(frame) {
		return fmt.Errorf("wire: %w", io.ErrShortWrite)
	}
	return nil
}
