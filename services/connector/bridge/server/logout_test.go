package server

import (
	"context"
	"errors"
	"fmt"
	"net"
	"os"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// expectNoFrame asserts that no frame arrives within a short window after the expected replies.
func expectNoFrame(t *testing.T, w *wire) {
	t.Helper()
	_ = w.conn.SetReadDeadline(time.Now().Add(200 * time.Millisecond))
	frame, err := protocol.ReadFrame(w.conn)
	if err == nil {
		t.Fatalf("unexpected extra frame: %#v", frame.Body)
	}
	var netErr net.Error
	if !errors.As(err, &netErr) || !netErr.Timeout() {
		t.Fatalf("expected a quiet connection, got %v", err)
	}
}

// A successful logout replies once to the logout frame with the account's logged_out state, after
// the purge and the store deletion have run.
func TestLogoutSuccessRepliesOnceWithLoggedOutState(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)

	id := newID()
	conn.send(protocol.Frame{ID: id, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	frame := conn.next()
	state, ok := frame.Body.(protocol.AccountState)
	if !ok || state.State != "logged_out" || state.Network != testNetwork || state.AccountID != "acct-1" {
		t.Fatalf("expected logged_out account_state, got %#v", frame.Body)
	}
	if frame.ReplyTo == nil || *frame.ReplyTo != id {
		t.Fatalf("reply does not name the logout frame: %v", frame.ReplyTo)
	}
	if rig.host.purgedCount() != 1 || rig.accounts.deletedCount() != 1 {
		t.Fatal("confirmation sent before the purge and the store deletion ran")
	}
	expectNoFrame(t, conn)
}

func TestLogoutConsumesProviderLoggedOutCallback(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	sink := awaitSink(t, rig.module)
	rig.module.setLimitHooks(nil, func(ctx context.Context, accountID string) error {
		if err := sink.AccountState(ctx, network.AccountState{Network: testNetwork, AccountID: accountID, State: network.AccountConnected}); !errors.Is(err, errAccountFenced) {
			return fmt.Errorf("connected callback was not fenced: %v", err)
		}
		if err := sink.AccountState(ctx, network.AccountState{Network: testNetwork, AccountID: accountID, State: network.AccountLoggedOut, DisplayName: string(make([]byte, 129))}); err == nil {
			return errors.New("invalid callback was accepted")
		}
		return sink.AccountState(ctx, network.AccountState{Network: testNetwork, AccountID: accountID, State: network.AccountLoggedOut})
	})

	id := newID()
	conn.send(protocol.Frame{ID: id, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	frame := conn.next()
	if state, ok := frame.Body.(protocol.AccountState); !ok || state.State != "logged_out" || frame.ReplyTo == nil || *frame.ReplyTo != id {
		t.Fatalf("expected correlated confirmation, got %#v", frame)
	}
	if rig.host.purgedCount() != 1 || rig.accounts.deletedCount() != 1 {
		t.Fatal("confirmation must follow local erasure")
	}
	if err := sink.AccountState(context.Background(), network.AccountState{Network: testNetwork, AccountID: "acct-1", State: network.AccountLoggedOut}); !errors.Is(err, errAccountFenced) {
		t.Fatalf("callback after confirmation: %v", err)
	}
	expectNoFrame(t, conn)
}

func TestLogoutCallbackDoesNotProveProviderSuccess(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	sink := awaitSink(t, rig.module)
	rig.module.setLimitHooks(nil, func(ctx context.Context, accountID string) error {
		if err := sink.AccountState(ctx, network.AccountState{Network: testNetwork, AccountID: accountID, State: network.AccountLoggedOut}); err != nil {
			return err
		}
		return errors.New("provider failed after callback")
	})
	id := newID()
	conn.send(protocol.Frame{ID: id, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	frame := conn.next()
	if body, ok := frame.Body.(protocol.ErrorBody); !ok || body.Code != "logout_failed" || frame.ReplyTo == nil || *frame.ReplyTo != id {
		t.Fatalf("expected correlated failure, got %#v", frame)
	}
	if rig.host.purgedCount() != 0 || rig.accounts.deletedCount() != 0 {
		t.Fatal("provider failure must not purge")
	}
	if err := sink.AccountState(context.Background(), network.AccountState{Network: testNetwork, AccountID: "acct-1", State: network.AccountLoggedOut}); !errors.Is(err, errAccountFenced) {
		t.Fatalf("callback after failure: %v", err)
	}
	expectNoFrame(t, conn)
}

// A network that no longer has the account returns ErrUnknownAccount. The host still purges and
// deletes, and confirms the logout; a wrapped sentinel counts too.
func TestLogoutOfUnknownAccountConfirms(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	rig.module.setLimitHooks(nil, func(context.Context, string) error {
		return fmt.Errorf("fake: %w", network.ErrUnknownAccount)
	})

	id := newID()
	conn.send(protocol.Frame{ID: id, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	frame := conn.next()
	state, ok := frame.Body.(protocol.AccountState)
	if !ok || state.State != "logged_out" || state.AccountID != "acct-1" {
		t.Fatalf("expected logged_out account_state, got %#v", frame.Body)
	}
	if frame.ReplyTo == nil || *frame.ReplyTo != id {
		t.Fatalf("reply does not name the logout frame: %v", frame.ReplyTo)
	}
	if rig.host.purgedCount() != 1 || rig.accounts.deletedCount() != 1 {
		t.Fatal("unknown-account logout must still purge and delete")
	}
	expectNoFrame(t, conn)
}

// A logout whose confirmation was lost can be repeated. The network no longer has the account, so
// the repeat confirms again and the purge and deletion run again.
func TestRepeatedLogoutAfterLostConfirmationConfirmsAgain(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	rig.module.setLimitHooks(nil, func(context.Context, string) error { return network.ErrUnknownAccount })

	conn.send(protocol.Frame{ID: newID(), Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	conn.next() // the first confirmation is treated as lost

	id := newID()
	conn.send(protocol.Frame{ID: id, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	frame := conn.next()
	if state, ok := frame.Body.(protocol.AccountState); !ok || state.State != "logged_out" {
		t.Fatalf("repeated logout not confirmed: %#v", frame.Body)
	}
	if frame.ReplyTo == nil || *frame.ReplyTo != id {
		t.Fatalf("repeat confirmation does not name its logout frame: %v", frame.ReplyTo)
	}
	if rig.host.purgedCount() != 2 || rig.accounts.deletedCount() != 2 {
		t.Fatal("each logout must purge and delete again")
	}
	expectNoFrame(t, conn)
}

// Any other network error, even one that wraps unrelated text, still fails the logout.
func TestLogoutOtherNetworkErrorStaysFailed(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	rig.module.setLimitHooks(nil, func(context.Context, string) error {
		return fmt.Errorf("fake: %w", errors.New("network down"))
	})

	id := newID()
	conn.send(protocol.Frame{ID: id, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	frame := conn.next()
	if errBody, ok := frame.Body.(protocol.ErrorBody); !ok || errBody.Code != "logout_failed" {
		t.Fatalf("expected logout_failed, got %#v", frame.Body)
	}
	if frame.ReplyTo == nil || *frame.ReplyTo != id {
		t.Fatalf("error does not name the logout frame: %v", frame.ReplyTo)
	}
	expectNoFrame(t, conn)
}

// A refused logout retains the records for retry and replies once with logout_failed.
func TestLogoutFailureRepliesOnceWithError(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	rig.module.setLimitHooks(nil, func(context.Context, string) error { return errors.New("refused") })

	id := newID()
	conn.send(protocol.Frame{ID: id, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	frame := conn.next()
	errBody, ok := frame.Body.(protocol.ErrorBody)
	if !ok || errBody.Code != "logout_failed" {
		t.Fatalf("expected logout_failed, got %#v", frame.Body)
	}
	if frame.ReplyTo == nil || *frame.ReplyTo != id {
		t.Fatalf("error does not name the logout frame: %v", frame.ReplyTo)
	}
	if rig.host.purgedCount() != 0 || rig.accounts.deletedCount() != 0 {
		t.Fatal("failed provider logout must retain account records for retry")
	}
	rig.module.setLimitHooks(nil, func(context.Context, string) error { return nil })
	retryID := newID()
	conn.send(protocol.Frame{ID: retryID, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	retry := conn.next()
	if state, ok := retry.Body.(protocol.AccountState); !ok || state.State != "logged_out" || retry.ReplyTo == nil || *retry.ReplyTo != retryID {
		t.Fatalf("expected successful retry confirmation, got %#v", retry)
	}
	if rig.host.purgedCount() != 1 || rig.accounts.deletedCount() != 1 {
		t.Fatal("successful retry must purge and delete account records")
	}
	expectNoFrame(t, conn)
}
