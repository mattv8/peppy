package network

import (
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"unicode/utf8"

	"github.com/google/uuid"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// LoginFlowsMax bounds the login flows one network advertises. It matches the hello_ok bound.
const LoginFlowsMax = 8

// ErrInvalid reports a value that breaks a bound. The wrapped text names the field.
var ErrInvalid = errors.New("network value rejected")

// ErrUnknownAccount is returned by a network's Logout when it no longer has the account, for
// example after a lost confirmation. The host treats it as network-step success: it still purges
// and deletes the local records, and then confirms the logout.
var ErrUnknownAccount = errors.New("network: unknown account")

// validator is satisfied by every DTO. Constructors return the value only when Validate passes.
type validator interface {
	Validate() error
}

// checked returns value when it validates, and the zero value with the error otherwise.
func checked[T validator](value T) (T, error) {
	if err := value.Validate(); err != nil {
		var zero T
		return zero, err
	}
	return value, nil
}

func invalid(field string) error {
	return fmt.Errorf("%w: %s", ErrInvalid, field)
}

// checkText requires valid UTF-8 without NUL whose length in characters lies in min..max.
func checkText(field, value string, min, max int) error {
	chars := utf8.RuneCountInString(value)
	if !utf8.ValidString(value) || chars < min || chars > max || strings.IndexByte(value, 0) >= 0 {
		return invalid(field)
	}
	return nil
}

// checkOptionalText accepts the empty string as absent and otherwise applies checkText with 1..max.
func checkOptionalText(field, value string, max int) error {
	if value == "" {
		return nil
	}
	return checkText(field, value, 1, max)
}

// checkSnakeID requires 1 to max bytes of [a-z0-9_].
func checkSnakeID(field, value string, max int) error {
	if len(value) < 1 || len(value) > max {
		return invalid(field)
	}
	for i := 0; i < len(value); i++ {
		c := value[i]
		if !(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '_') {
			return invalid(field)
		}
	}
	return nil
}

// checkNetworkID requires 1 to 32 bytes of [a-z0-9-].
func checkNetworkID(field, value string) error {
	if len(value) < 1 || len(value) > 32 {
		return invalid(field)
	}
	for i := 0; i < len(value); i++ {
		c := value[i]
		if !(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '-') {
			return invalid(field)
		}
	}
	return nil
}

// checkUUID requires the canonical lowercase hyphenated form.
func checkUUID(field, value string) error {
	id, err := uuid.Parse(value)
	if err != nil || id.String() != value {
		return invalid(field)
	}
	return nil
}

// checkJSONObject requires a JSON object no larger than the event payload cap, as written.
func checkJSONObject(field string, raw json.RawMessage) error {
	if len(raw) > protocol.EventPayloadMaxBytes {
		return invalid(field + " size")
	}
	trimmed := strings.TrimLeft(string(raw), " \t\r\n")
	if !strings.HasPrefix(trimmed, "{") || !json.Valid(raw) {
		return invalid(field)
	}
	return nil
}

func oneOf[T ~string](value T, allowed ...T) bool {
	for _, candidate := range allowed {
		if value == candidate {
			return true
		}
	}
	return false
}
