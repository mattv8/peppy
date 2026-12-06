package wire

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"testing"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

// codeCases lists every code that maps to a sentinel, shared with the connection tests.
var codeCases = []struct {
	code string
	err  error
}{
	{CodeInvalid, network.ErrInvalid},
	{CodeUnknownAccount, network.ErrUnknownAccount},
	{CodeStoreFull, store.ErrFull},
	{CodeNoPending, store.ErrNoPending},
	{CodeAccountExists, store.ErrAccountExists},
	{CodeAccountFenced, network.ErrAccountFenced},
	{CodeUnknownLogin, network.ErrUnknownLogin},
	{CodeWrongNetwork, network.ErrWrongNetwork},
	{CodeTooLarge, network.ErrMediaTooLarge},
	{CodeHeldByPlugin, network.ErrHeldByPlugin},
	{CodeUnavailable, network.ErrPluginUnavailable},
	{CodeSessionClosed, network.ErrSessionClosed},
	{CodeCanceled, context.Canceled},
	{CodeDeadline, context.DeadlineExceeded},
	{CodeBusy, ErrBusy},
	{CodeUnknownMethod, ErrUnknownMethod},
}

func TestCodeOfAndErrorOfRoundTrip(t *testing.T) {
	for _, c := range codeCases {
		if got := CodeOf(c.err); got != c.code {
			t.Errorf("CodeOf(%v) = %q, want %q", c.err, got, c.code)
		}
		if got := CodeOf(fmt.Errorf("wrapped: %w", c.err)); got != c.code {
			t.Errorf("CodeOf(wrapped %v) = %q, want %q", c.err, got, c.code)
		}
		err := ErrorOf(c.code, "message")
		if !errors.Is(err, c.err) {
			t.Errorf("ErrorOf(%q) does not wrap %v", c.code, c.err)
		}
		if got := CodeOf(err); got != c.code {
			t.Errorf("CodeOf(ErrorOf(%q)) = %q", c.code, got)
		}
		if want := c.code + ": message"; err.Error() != want {
			t.Errorf("ErrorOf(%q) Error() = %q, want %q", c.code, err.Error(), want)
		}
		var re *RemoteError
		if !errors.As(err, &re) || re.Code != c.code {
			t.Errorf("ErrorOf(%q) is not a RemoteError with that code", c.code)
		}
	}
}

func TestCodeOfDefaultsToInternal(t *testing.T) {
	if got := CodeOf(errors.New("boom")); got != CodeInternal {
		t.Errorf("CodeOf(plain) = %q, want %q", got, CodeInternal)
	}
	if got := CodeOf(nil); got != CodeInternal {
		t.Errorf("CodeOf(nil) = %q, want %q", got, CodeInternal)
	}
}

func TestErrorOfUnknownCodeIsGeneric(t *testing.T) {
	err := ErrorOf("not_a_code", "boom")
	if err.Error() != "remote_error: boom" {
		t.Errorf("message = %q, want remote_error: boom", err.Error())
	}
	if got := CodeOf(err); got != CodeInternal {
		t.Errorf("CodeOf(generic) = %q, want %q", got, CodeInternal)
	}
	if got := CodeOf(ErrorOf(CodeInternal, "x")); got != CodeInternal {
		t.Errorf("CodeOf(internal) = %q", got)
	}
}

func TestRemoteErrorFromPeerReply(t *testing.T) {
	handler := func(context.Context, string, json.RawMessage) (any, error) {
		return nil, fmt.Errorf("handler: %w", network.ErrInvalid)
	}
	a, _ := pair(t, Options{}, Options{Handler: handler})
	err := a.Call(context.Background(), "x", nil, nil)
	var re *RemoteError
	if !errors.As(err, &re) {
		t.Fatalf("Call = %v, want *RemoteError", err)
	}
	if re.Code != CodeInvalid || re.Message != "handler: "+network.ErrInvalid.Error() {
		t.Errorf("RemoteError = %+v", re)
	}
	if !errors.Is(err, network.ErrInvalid) {
		t.Errorf("errors.Is(%v, network.ErrInvalid) = false", err)
	}
}

func TestRemoteErrorUnknownCode(t *testing.T) {
	err := ErrorOf("future_code", "boom")
	var re *RemoteError
	if !errors.As(err, &re) {
		t.Fatalf("ErrorOf = %T, want *RemoteError", err)
	}
	if re.Unwrap() != nil {
		t.Errorf("Unwrap = %v, want nil", re.Unwrap())
	}
	if got := CodeOf(err); got != CodeInternal {
		t.Errorf("CodeOf = %q, want %q", got, CodeInternal)
	}
	if err.Error() != "remote_error: boom" {
		t.Errorf("Error = %q, want remote_error: boom", err.Error())
	}
}

func TestRemoteErrorWithoutMessageUsesCode(t *testing.T) {
	if got := ErrorOf(CodeBusy, "").Error(); got != CodeBusy {
		t.Errorf("Error = %q, want %q", got, CodeBusy)
	}
}

func TestMethodConstantsMatchSpec(t *testing.T) {
	cases := []struct{ got, want string }{
		{MInit, "init"},
		{MStart, "start"},
		{MLoginStart, "login_start"},
		{MLoginInput, "login_input"},
		{MLoginCancel, "login_cancel"},
		{MSend, "send"},
		{MFetchMedia, "fetch_media"},
		{MLogout, "logout"},
		{MPause, "pause"},
		{MResume, "resume"},
		{MStop, "stop"},
		{MStoreClose, "store_close"},
		{MCancel, "cancel"},
		{MSinkLoginStep, "sink_login_step"},
		{MSinkAccountState, "sink_account_state"},
		{MSinkEvent, "sink_event"},
		{MMediaChunk, "media_chunk"},
		{MStoreLeaseAccount, "store_lease_account"},
		{MStoreLeasePending, "store_lease_pending"},
		{MStorePromotePending, "store_promote_pending"},
		{MStoreDeleteAccount, "store_delete_account"},
		{MStoreDeletePending, "store_delete_pending"},
	}
	for _, c := range cases {
		if c.got != c.want {
			t.Errorf("method constant = %q, want %q", c.got, c.want)
		}
	}
}
