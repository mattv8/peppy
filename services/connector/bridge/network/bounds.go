package network

import (
	"encoding/json"
	"errors"
	"fmt"
	"strings"

	"github.com/mattv8/peppy/services/connector/bridge/internal/validate"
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

// checkAccountID requires a valid account identifier: 1..validate.AccountIDMaxRunes characters
// and 1..validate.AccountIDMaxBytes bytes, without NUL. The byte cap matches the store's
// identifier budget, so any ID accepted here is also accepted by every store path.
func checkAccountID(field, value string) error {
	if !validate.AccountID(value) {
		return invalid(field)
	}
	return nil
}

// checkText requires valid UTF-8 without NUL whose length in characters lies in min..max.
func checkText(field, value string, min, max int) error {
	if !validate.Text(value, min, max) {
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
	if !validate.SnakeID(value, max) {
		return invalid(field)
	}
	return nil
}

// checkNetworkID requires 1 to 32 bytes of [a-z0-9-].
func checkNetworkID(field, value string) error {
	if !validate.NetworkID(value) {
		return invalid(field)
	}
	return nil
}

// checkUUID requires the canonical lowercase hyphenated form.
func checkUUID(field, value string) error {
	if !validate.UUID(value) {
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
	return validate.OneOf(value, allowed...)
}
