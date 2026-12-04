package server

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// A stalled partial length prefix is closed at the frame deadline, and the socket is free for the
// next worker.
func TestStalledPrefixTimesOutAndSecondClientReconnects(t *testing.T) {
	previous := frameBodyTimeout
	frameBodyTimeout = 200 * time.Millisecond
	t.Cleanup(func() { frameBodyTimeout = previous })
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	stalled := rig.dial(t)
	stalled.hello(token, nil)
	if _, err := stalled.conn.Write([]byte{0x00, 0x00}); err != nil {
		t.Fatal(err)
	}
	expectClosed(t, stalled.conn)

	next := newToken(t)
	rig.writeToken(t, next)
	second := rig.dial(t)
	second.hello(next, nil)
}

// Cancelling Serve ends an idle authenticated connection and returns promptly.
func TestCancelServeReturnsPromptly(t *testing.T) {
	rig := newRig(t)
	srv, err := New(rig.config(uint32(os.Geteuid())))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = srv.Close() })
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() { done <- srv.Serve(ctx) }()
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	cancel()
	select {
	case <-done:
	case <-time.After(3 * time.Second):
		t.Fatal("Serve did not return after cancel with an idle connection")
	}
}

// Logout purges the host's records even when the network refuses the logout.
func TestLogoutPurgesWhenNetworkRefuses(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	rig.module.setLimitHooks(nil, func(context.Context, string) error { return errors.New("refused") })

	conn.send(protocol.Frame{ID: newID(), Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	frame := conn.next()
	if errBody, ok := frame.Body.(protocol.ErrorBody); !ok || errBody.Code != "logout_failed" {
		t.Fatalf("expected logout_failed, got %#v", frame.Body)
	}
	if rig.host.purgedCount() != 1 {
		t.Fatal("logout must purge the host's records whatever the network returned")
	}
	if rig.accounts.deletedCount() != 1 {
		t.Fatal("logout must erase the account store whatever the network returned")
	}
}

// Logouts past the cap are refused with a bounded busy error while the first ones are still running.
func TestLogoutOverCapIsRefused(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	rig.module.setLimitHooks(nil, func(ctx context.Context, _ string) error {
		<-ctx.Done()
		return nil
	})

	for range maxLogoutCalls {
		conn.send(protocol.Frame{ID: newID(), Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	}
	third := newID()
	conn.send(protocol.Frame{ID: third, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	frame := conn.next()
	if errBody, ok := frame.Body.(protocol.ErrorBody); !ok || errBody.Code != "busy" {
		t.Fatalf("expected busy, got %#v", frame.Body)
	}
	if frame.ReplyTo == nil || *frame.ReplyTo != third {
		t.Fatal("busy must reply to the refused logout")
	}
}

// Login inputs past the cap are refused while the first ones are blocked in the network.
func TestLoginInputOverCapIsRefused(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	rig.module.setHooks(func(ctx context.Context, _ string, _ network.EventSink) error {
		<-ctx.Done()
		return nil
	}, nil, nil)
	loginID := newID()
	conn.send(protocol.Frame{ID: newID(), Body: protocol.LoginStart{LoginID: loginID, Network: testNetwork, Flow: "qr_login"}})
	rig.module.setLimitHooks(func(ctx context.Context, _ string, _ map[string]string) error {
		<-ctx.Done()
		return nil
	}, nil)

	for range maxLoginCalls {
		conn.send(protocol.Frame{ID: newID(), Body: protocol.LoginInput{LoginID: loginID, Fields: map[string]string{"code": "1"}}})
	}
	third := newID()
	conn.send(protocol.Frame{ID: third, Body: protocol.LoginInput{LoginID: loginID, Fields: map[string]string{"code": "1"}}})
	frame := conn.next()
	if errBody, ok := frame.Body.(protocol.ErrorBody); !ok || errBody.Code != "busy" {
		t.Fatalf("expected busy, got %#v", frame.Body)
	}
	if frame.ReplyTo == nil || *frame.ReplyTo != third {
		t.Fatal("busy must reply to the refused login input")
	}
}

// Sends past the in-flight cap get a bounded failed result and never reach the network.
func TestSendOverCapIsRefused(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	rig.module.setHooks(nil, func(ctx context.Context, _ network.SendRequest) network.SendResult {
		<-ctx.Done()
		return network.SendResult{}
	}, nil)

	send := func(requestID protocol.WireUUID) protocol.Frame {
		return protocol.Frame{ID: newID(), Body: protocol.Send{
			RequestID: requestID, Network: testNetwork, AccountID: "acct-1", ConversationRef: "conv-1", Text: "hello",
		}}
	}
	for range maxSendsInFlight {
		conn.send(send(newID()))
	}
	over := newID()
	conn.send(send(over))
	frame := conn.next()
	result, ok := frame.Body.(protocol.SendResult)
	if !ok || result.RequestID != over || result.Outcome != "failed" || result.ErrorCode == nil || *result.ErrorCode != "busy" {
		t.Fatalf("expected failed/busy for the refused send, got %#v", frame.Body)
	}
	waitFor(t, "in-flight sends", func() bool { return rig.module.sendCallCount() == maxSendsInFlight })
	if calls := rig.module.sendCallCount(); calls != maxSendsInFlight {
		t.Fatalf("network Send called %d times; the refused send must not reach it", calls)
	}
}

// A network may step only logins it started, and it may not emit another network's events.
func TestScopedNetworksRefuseForeignLoginStepsAndEvents(t *testing.T) {
	rig := newRig(t)
	other := newNamedModule("other")
	cfg := rig.config(uint32(os.Geteuid()))
	cfg.Networks = []Network{rig.module, other}
	startServer(t, cfg)
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	sink := awaitSink(t, rig.module)
	otherSink := awaitSink(t, other)

	ready := make(chan struct{})
	rig.module.setHooks(func(ctx context.Context, _ string, _ network.EventSink) error {
		close(ready)
		<-ctx.Done()
		return nil
	}, nil, nil)
	loginID := newID()
	conn.send(protocol.Frame{ID: newID(), Body: protocol.LoginStart{LoginID: loginID, Network: testNetwork, Flow: "qr_login"}})
	select {
	case <-ready:
	case <-time.After(5 * time.Second):
		t.Fatal("login was not started")
	}

	ctx := context.Background()
	if err := otherSink.LoginStep(ctx, string(loginID), network.Wait{}); err == nil {
		t.Fatal("a network must not step a login another network started")
	}
	foreign := network.Event{Network: testNetwork, AccountID: "acct-1", Kind: network.EventRead, Payload: json.RawMessage(`{}`)}
	if err := otherSink.Event(ctx, foreign); !errors.Is(err, network.ErrWrongNetwork) {
		t.Fatalf("a foreign event must be refused by scope, got %v", err)
	}
	if err := sink.LoginStep(ctx, string(loginID), network.Wait{}); err != nil {
		t.Fatal(err)
	}
	frame := conn.next()
	step, ok := frame.Body.(protocol.LoginStepFrame)
	if !ok || step.StepSeq != 1 || stepType(step.Step) != "wait" {
		t.Fatalf("only the owning network's step may reach the client, got %#v", frame.Body)
	}
}

// A disconnect during a blocked network logout waits for the purge, so the stores stay open until
// the account rows are gone.
func TestDisconnectWaitsForPendingLogoutPurge(t *testing.T) {
	rig := newRig(t)
	token := newToken(t)
	rig.writeToken(t, token)
	entered := make(chan struct{})
	release := make(chan struct{})
	rig.module.setLimitHooks(nil, func(context.Context, string) error {
		close(entered)
		<-release
		return nil
	})
	cfg := rig.config(uint32(os.Geteuid()))
	cfg.OpenStores = func(key []byte) (Stores, error) {
		zero(key)
		return Stores{Host: rig.host, Accounts: rig.accounts, Close: func() error {
			rig.host.markClosed()
			return nil
		}}, nil
	}
	startServer(t, cfg)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	select {
	case <-entered:
	case <-time.After(5 * time.Second):
		t.Fatal("logout did not reach the network")
	}
	_ = conn.conn.Close()
	time.Sleep(200 * time.Millisecond)
	if rig.host.isClosed() {
		t.Fatal("stores closed while the logout purge was still pending")
	}
	close(release)
	waitFor(t, "logout purge", func() bool {
		return rig.host.purgedCount() == 1 && rig.accounts.deletedCount() == 1
	})
	if rig.host.purgedAfterClose() {
		t.Fatal("logout purge ran after the stores were closed")
	}
}

// A cursor beyond the store means the store was recreated: the hello is clamped to what the store
// issued, and a fresh store delivers its new events from seq 1.
func TestHelloAckedThroughBeyondFreshStoreDelivers(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	acked := protocol.DecimalU64(1000)
	conn.hello(token, &acked)
	sink := awaitSink(t, rig.module)
	event := network.Event{Network: testNetwork, AccountID: "acct-1", Kind: network.EventMessage, Payload: json.RawMessage(`{"text":"hi"}`)}
	if err := sink.Event(context.Background(), event); err != nil {
		t.Fatal(err)
	}
	delivered := conn.next()
	if body, ok := delivered.Body.(protocol.Event); !ok || body.Seq != 1 {
		t.Fatalf("expected event seq 1 after a clamped cursor, got %#v", delivered.Body)
	}
}

// Media chunk frames are zeroed once the writer has finished with them, and the observer sees the
// zeroed buffer.
func TestMediaChunkBufferIsZeroedAfterWrite(t *testing.T) {
	rig := newRig(t)
	token := newToken(t)
	rig.writeToken(t, token)
	rig.module.setHooks(nil, nil, func(ctx context.Context, _ network.MediaRequest, sink network.MediaSink) error {
		return sink.WriteChunk(ctx, []byte("media-bytes-that-must-not-survive"))
	})
	observed := make(chan []byte, 4)
	startServerWith(t, rig.config(uint32(os.Geteuid())), func(encoded []byte, sensitive bool) {
		if sensitive {
			observed <- bytes.Clone(encoded)
		}
	})
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	conn.send(protocol.Frame{ID: newID(), Body: protocol.MediaFetch{
		FetchID: newID(), Network: testNetwork, AccountID: "acct-1", MediaRef: "ref-1", MaxBytes: 1 << 20,
	}})
	for i := 0; i < 2; i++ {
		select {
		case buf := <-observed:
			if !bytes.Equal(buf, make([]byte, len(buf))) {
				t.Fatalf("media chunk buffer %d still holds bytes after write", i)
			}
		case <-time.After(5 * time.Second):
			t.Fatal("no media chunk frame was written")
		}
	}
}
