package server

import (
	"context"
	"os"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

func TestLogoutWaitsForAdmittedSendAndRefusesNewSend(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)

	entered, unblock := make(chan struct{}, 2), make(chan struct{})
	t.Cleanup(func() {
		select {
		case <-unblock:
		default:
			close(unblock)
		}
	})
	rig.module.setHooks(nil, func(_ context.Context, req network.SendRequest) network.SendResult {
		entered <- struct{}{}
		<-unblock
		return network.SendResult{RequestID: req.RequestID, Outcome: network.SendSent, RemoteID: "remote"}
	}, nil)
	send := func(id protocol.WireUUID) {
		conn.send(protocol.Frame{ID: newID(), Body: protocol.Send{RequestID: id, Network: testNetwork, AccountID: "acct-1", ConversationRef: "conv-1", Text: "hello"}})
	}
	first := newID()
	send(first)
	select {
	case <-entered:
	case <-time.After(5 * time.Second):
		t.Fatal("send did not enter provider")
	}
	logoutID := newID()
	conn.send(protocol.Frame{ID: logoutID, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	duplicateID := newID()
	conn.send(protocol.Frame{ID: duplicateID, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	duplicate := conn.next()
	if failure, ok := duplicate.Body.(protocol.ErrorBody); !ok || failure.Code != "busy" || duplicate.ReplyTo == nil || *duplicate.ReplyTo != duplicateID {
		t.Fatalf("expected duplicate logout refusal, got %#v", duplicate)
	}
	second := newID()
	send(second)
	refused := conn.next()
	result, ok := refused.Body.(protocol.SendResult)
	if !ok || result.RequestID != second || result.Outcome != "failed" {
		t.Fatalf("expected refused second send, got %#v", refused.Body)
	}
	if rig.module.sendCallCount() != 1 || rig.module.logoutCount() != 0 || rig.host.purgedCount() != 0 {
		t.Fatal("logout or second send overtook admitted send")
	}
	close(unblock)
	sent := conn.next()
	if result, ok := sent.Body.(protocol.SendResult); !ok || result.RequestID != first {
		t.Fatalf("expected first send result before logout, got %#v", sent.Body)
	}
	confirmed := conn.next()
	if state, ok := confirmed.Body.(protocol.AccountState); !ok || state.State != "logged_out" || confirmed.ReplyTo == nil || *confirmed.ReplyTo != logoutID {
		t.Fatalf("expected logout confirmation, got %#v", confirmed)
	}
	if rig.module.logoutCount() != 1 || rig.host.purgedCount() != 1 || rig.accounts.deletedCount() != 1 {
		t.Fatal("confirmation preceded provider logout or purge")
	}
}

func TestLogoutSendDrainTimeoutRetainsFenceAndCustody(t *testing.T) {
	shortCleanupBounds(t)
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	sink := awaitSink(t, rig.module)

	entered, unblock := make(chan struct{}), make(chan struct{})
	t.Cleanup(func() { close(unblock) })
	rig.module.setHooks(nil, func(_ context.Context, req network.SendRequest) network.SendResult {
		close(entered)
		<-unblock
		return network.SendResult{RequestID: req.RequestID, Outcome: network.SendSent, RemoteID: "remote"}
	}, nil)
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Send{RequestID: newID(), Network: testNetwork, AccountID: "acct-1", ConversationRef: "conv-1", Text: "hello"}})
	select {
	case <-entered:
	case <-time.After(5 * time.Second):
		t.Fatal("send did not enter provider")
	}
	logoutID := newID()
	conn.send(protocol.Frame{ID: logoutID, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	_ = conn.conn.SetReadDeadline(time.Now().Add(cleanupTimeout + 5*time.Second))
	frame, err := protocol.ReadFrame(conn.conn)
	if err != nil {
		t.Fatalf("read timeout response: %v", err)
	}
	if failure, ok := frame.Body.(protocol.ErrorBody); !ok || failure.Code != "logout_failed" || frame.ReplyTo == nil || *frame.ReplyTo != logoutID {
		t.Fatalf("expected drain timeout failure, got %#v", frame)
	}
	if rig.module.logoutCount() != 0 || rig.host.purgedCount() != 0 || rig.accounts.deletedCount() != 0 {
		t.Fatal("drain timeout called logout or purged account")
	}
	rig.module.setHooks(func(ctx context.Context, id string, _ network.EventSink) error {
		return sink.LoginStep(ctx, id, network.Complete{AccountID: "acct-1", DisplayName: "Ann"})
	}, nil, nil)
	conn.send(protocol.Frame{ID: newID(), Body: protocol.LoginStart{LoginID: newID(), Network: testNetwork, Flow: "qr_login"}})
	if _, ok := conn.next().Body.(protocol.LoginStepFrame); !ok {
		t.Fatal("login did not complete")
	}
	second := newID()
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Send{RequestID: second, Network: testNetwork, AccountID: "acct-1", ConversationRef: "conv-1", Text: "hello"}})
	frame = conn.next()
	if result, ok := frame.Body.(protocol.SendResult); !ok || result.RequestID != second || result.Outcome != "failed" {
		t.Fatalf("expected send refused after timeout, got %#v", frame.Body)
	}
}

func TestSuccessfulLogoutReopensOnlyForMatchingCompletedLogin(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	sink := awaitSink(t, rig.module)

	conn.send(protocol.Frame{ID: newID(), Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	if _, ok := conn.next().Body.(protocol.AccountState); !ok {
		t.Fatal("logout did not confirm")
	}
	login := func(account string) {
		rig.module.setHooks(func(ctx context.Context, id string, _ network.EventSink) error {
			return sink.LoginStep(ctx, id, network.Complete{AccountID: account, DisplayName: "Ann"})
		}, nil, nil)
		conn.send(protocol.Frame{ID: newID(), Body: protocol.LoginStart{LoginID: newID(), Network: testNetwork, Flow: "qr_login"}})
		if _, ok := conn.next().Body.(protocol.LoginStepFrame); !ok {
			t.Fatal("login did not complete")
		}
	}
	send := func() protocol.SendResult {
		id := newID()
		conn.send(protocol.Frame{ID: newID(), Body: protocol.Send{RequestID: id, Network: testNetwork, AccountID: "acct-1", ConversationRef: "conv-1", Text: "hello"}})
		frame := conn.next()
		result, ok := frame.Body.(protocol.SendResult)
		if !ok || result.RequestID != id {
			t.Fatalf("expected send result, got %#v", frame.Body)
		}
		return result
	}
	login("other")
	if result := send(); result.Outcome != "failed" || rig.module.sendCallCount() != 0 {
		t.Fatal("unrelated completed login reopened the fence")
	}
	login("acct-1")
	if result := send(); result.Outcome != "sent" || rig.module.sendCallCount() != 1 {
		t.Fatal("matching completed login did not reopen the fence")
	}
}
