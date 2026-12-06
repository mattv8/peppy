package wire

import (
	"context"
	"errors"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

// Error codes carried in Error.Code. Each maps to one sentinel in both directions.
const (
	CodeInvalid        = "invalid"
	CodeUnknownAccount = "unknown_account"
	CodeStoreFull      = "store_full"
	CodeNoPending      = "no_pending"
	CodeAccountExists  = "account_exists"
	CodeAccountFenced  = "account_fenced"
	CodeUnknownLogin   = "unknown_login"
	CodeWrongNetwork   = "wrong_network"
	CodeTooLarge       = "too_large"
	CodeHeldByPlugin   = "held_by_plugin"
	CodeUnavailable    = "unavailable"
	CodeSessionClosed  = "session_closed"
	CodeCanceled       = "canceled"
	CodeDeadline       = "deadline"
	CodeBusy           = "busy"
	CodeUnknownMethod  = "unknown_method"
	CodeInternal       = "internal"
)

// maxRemoteMessageBytes bounds a peer's error message once it is stored or printed.
const maxRemoteMessageBytes = 256

// unknownRemoteCode is printed in place of a code outside the allowlist.
const unknownRemoteCode = "remote_error"

var (
	// ErrBusy reports that a side already has MaxInFlight requests in flight.
	ErrBusy = errors.New("wire: too many requests in flight")
	// ErrUnknownMethod reports a request for a method the peer does not serve.
	ErrUnknownMethod = errors.New("wire: unknown method")
	// ErrNotSent marks a Call that failed before its request was written; the peer never saw it.
	ErrNotSent = errors.New("wire: request not sent")
)

// codeSentinels pairs each sentinel with its code. CodeOf checks them in this order.
var codeSentinels = []struct {
	err  error
	code string
}{
	{network.ErrInvalid, CodeInvalid},
	{network.ErrUnknownAccount, CodeUnknownAccount},
	{network.ErrAccountFenced, CodeAccountFenced},
	{network.ErrUnknownLogin, CodeUnknownLogin},
	{network.ErrWrongNetwork, CodeWrongNetwork},
	{network.ErrMediaTooLarge, CodeTooLarge},
	{network.ErrHeldByPlugin, CodeHeldByPlugin},
	{network.ErrPluginUnavailable, CodeUnavailable},
	{network.ErrSessionClosed, CodeSessionClosed},
	{store.ErrFull, CodeStoreFull},
	{store.ErrNoPending, CodeNoPending},
	{store.ErrAccountExists, CodeAccountExists},
	{context.Canceled, CodeCanceled},
	{context.DeadlineExceeded, CodeDeadline},
	{ErrBusy, CodeBusy},
	{ErrUnknownMethod, CodeUnknownMethod},
}

// knownCodes is the allowlist of codes a RemoteError prints.
var knownCodes = func() map[string]bool {
	m := map[string]bool{CodeInternal: true}
	for _, p := range codeSentinels {
		m[p.code] = true
	}
	return m
}()

// RemoteError is an error reply from the peer. Unwrap returns the sentinel for Code (nil when the
// code is unknown), so errors.Is keeps working. ErrorOf returns *RemoteError for every code.
type RemoteError struct{ Code, Message string }

// Error returns "code: message", with the code restricted to the allowlist (anything else prints
// as remote_error) and the message sanitized. Without a message it returns the code alone.
func (e *RemoteError) Error() string {
	name := unknownRemoteCode
	if knownCodes[e.Code] {
		name = e.Code
	}
	message := sanitizeMessage(e.Message, maxRemoteMessageBytes)
	if message == "" {
		return name
	}
	return name + ": " + message
}

// Unwrap returns the sentinel for Code, or nil for an unknown code.
func (e *RemoteError) Unwrap() error {
	return sentinelOf(e.Code)
}

// CodeOf returns the wire code for err, or CodeInternal when no sentinel matches.
func CodeOf(err error) string {
	for _, p := range codeSentinels {
		if errors.Is(err, p.err) {
			return p.code
		}
	}
	return CodeInternal
}

// ErrorOf rebuilds the peer's error reply as a *RemoteError. Its message is sanitized and cut to
// maxRemoteMessageBytes. Its Unwrap yields the sentinel for a known code, so errors.Is holds; an
// unknown code yields a RemoteError without a sentinel.
func ErrorOf(code, message string) error {
	return &RemoteError{Code: code, Message: sanitizeMessage(message, maxRemoteMessageBytes)}
}

// sentinelOf returns the sentinel paired with code, or nil when the code is unknown.
func sentinelOf(code string) error {
	for _, p := range codeSentinels {
		if p.code == code {
			return p.err
		}
	}
	return nil
}

// sanitizeMessage removes control characters and cuts s to at most limit bytes, never splitting a
// UTF-8 sequence.
func sanitizeMessage(s string, limit int) string {
	var b strings.Builder
	for _, r := range s {
		if unicode.IsControl(r) {
			continue
		}
		if b.Len()+utf8.RuneLen(r) > limit {
			break
		}
		b.WriteRune(r)
	}
	return b.String()
}
