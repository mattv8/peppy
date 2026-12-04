package server

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// startServer serves cfg until the test ends.
func startServer(t *testing.T, cfg Config) {
	t.Helper()
	startServerWith(t, cfg, nil)
}

// startServerWith serves cfg with a write observer until the test ends.
func startServerWith(t *testing.T, cfg Config, observe func([]byte, bool)) {
	t.Helper()
	srv, err := New(cfg)
	if err != nil {
		t.Fatal(err)
	}
	srv.observeWrite = observe
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = srv.Serve(ctx)
	}()
	t.Cleanup(func() {
		cancel()
		_ = srv.Close()
		<-done
	})
}

// unsupportedModule is the fake network with the send capability withheld.
type unsupportedModule struct{ *fakeModule }

func (m unsupportedModule) Descriptor() network.NetworkDescriptor {
	descriptor := m.fakeModule.Descriptor()
	descriptor.SendSupported = false
	return descriptor
}

func (h *fakeHost) result(requestID string) (protocol.SendResult, bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	result, ok := h.results[requestID]
	return result, ok
}

// pairSetup connects one session and stores two events, delivered as seq 1 and seq 2.
func pairSetup(t *testing.T) (*rig, *wire, protocol.Frame, protocol.Frame) {
	t.Helper()
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	sink := awaitSink(t, rig.module)
	for _, accountID := range []string{"acct-1", "acct-2"} {
		event := network.Event{Network: testNetwork, AccountID: accountID, Kind: network.EventMessage, Payload: json.RawMessage(`{"text":"hi"}`)}
		if err := sink.Event(context.Background(), event); err != nil {
			t.Fatal(err)
		}
	}
	first := conn.next()
	second := conn.next()
	return rig, conn, first, second
}

// expectHangup requires the server to close the connection. A read timeout means it stayed open,
// which fails the test, unlike expectClosed.
func expectHangup(t *testing.T, conn net.Conn) {
	t.Helper()
	_ = conn.SetReadDeadline(time.Now().Add(2 * time.Second))
	_, err := io.Copy(io.Discard, conn)
	var timeout net.Error
	if errors.As(err, &timeout) && timeout.Timeout() {
		t.Fatal("server kept the connection open after a protocol error")
	}
}

func ackFrame(replyTo *protocol.WireUUID, seq uint64) protocol.Frame {
	return protocol.Frame{ID: newID(), ReplyTo: replyTo, Body: protocol.Ack{Seq: protocol.DecimalU64(seq)}}
}

func TestSendToUnsupportedNetworkFailsBeforeAnyNetworkCall(t *testing.T) {
	rig := newRig(t)
	cfg := rig.config(uint32(os.Geteuid()))
	cfg.Networks = []Network{unsupportedModule{rig.module}}
	startServer(t, cfg)
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)

	requestID := newID()
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Send{
		RequestID: requestID, Network: testNetwork, AccountID: "acct-1", ConversationRef: "conv-1", Text: "hello",
	}})
	reply := conn.next()
	result, ok := reply.Body.(protocol.SendResult)
	if !ok || result.Outcome != "failed" || result.ErrorCode == nil || *result.ErrorCode != "unsupported" {
		t.Fatalf("expected failed/unsupported send_result, got %#v", reply.Body)
	}
	if calls := rig.module.sendCallCount(); calls != 0 {
		t.Fatalf("network Send called %d times; want 0", calls)
	}
	stored, ok := rig.host.result(string(requestID))
	if !ok || stored.Outcome != "failed" || stored.ErrorCode == nil || *stored.ErrorCode != "unsupported" {
		t.Fatalf("ledger must hold the terminal failure, got %#v (present %v)", stored, ok)
	}
}

func TestAckWithoutReplyToClosesConnection(t *testing.T) {
	rig, conn, _, _ := pairSetup(t)
	conn.send(ackFrame(nil, 1))
	expectHangup(t, conn.conn)
	if got := rig.host.pendingSeqs(); len(got) != 2 {
		t.Fatalf("pending events %v; want both kept", got)
	}
}

func TestAckWithEventOneIDForEventTwoPreservesEventTwo(t *testing.T) {
	rig, conn, first, _ := pairSetup(t)
	conn.send(ackFrame(&first.ID, 2))
	expectHangup(t, conn.conn)
	if got := rig.host.pendingSeqs(); len(got) != 2 {
		t.Fatalf("pending events %v; want seq 1 and 2 kept", got)
	}
}

func TestAckWithMissingIDPreservesEvents(t *testing.T) {
	rig, conn, _, _ := pairSetup(t)
	missing := newID()
	conn.send(ackFrame(&missing, 2))
	expectHangup(t, conn.conn)
	if got := rig.host.pendingSeqs(); len(got) != 2 {
		t.Fatalf("pending events %v; want both kept", got)
	}
}

func TestStaleIDWithHighSeqPreservesEventTwo(t *testing.T) {
	rig, conn, first, _ := pairSetup(t)
	conn.send(ackFrame(&first.ID, 1))
	waitFor(t, "event 1 acknowledged", func() bool { return len(rig.host.pendingSeqs()) == 1 })
	conn.send(ackFrame(&first.ID, 2))
	expectHangup(t, conn.conn)
	if got := rig.host.pendingSeqs(); len(got) != 1 || got[0] != 2 {
		t.Fatalf("pending events %v; want only seq 2 kept", got)
	}
}

func TestDuplicateAckIsIdempotent(t *testing.T) {
	rig, conn, first, second := pairSetup(t)
	conn.send(ackFrame(&first.ID, 1))
	waitFor(t, "event 1 acknowledged", func() bool { return len(rig.host.pendingSeqs()) == 1 })
	conn.send(ackFrame(&first.ID, 1))
	conn.send(ackFrame(&second.ID, 2))
	waitFor(t, "event 2 acknowledged", func() bool { return len(rig.host.pendingSeqs()) == 0 })
}

// A hello cursor beyond the issued sequences is clamped to the store's bound. The connection stays
// open, nothing past the bound is kept, and new events continue after the bound.
func TestHelloAckedThroughBeyondStoredBoundsClampsAndContinues(t *testing.T) {
	rig, conn, _, _ := pairSetup(t)
	_ = conn.conn.Close()

	token := newToken(t)
	rig.writeToken(t, token)
	beyond := protocol.DecimalU64(99)
	reconnect := rig.dial(t)
	reconnect.hello(token, &beyond)
	sink := awaitSink(t, rig.module)
	if got := rig.host.pendingSeqs(); len(got) != 0 {
		t.Fatalf("pending events %v after a clamped cursor; want none past the bound", got)
	}
	event := network.Event{Network: testNetwork, AccountID: "acct-3", Kind: network.EventMessage, Payload: json.RawMessage(`{"text":"hi"}`)}
	if err := sink.Event(context.Background(), event); err != nil {
		t.Fatal(err)
	}
	next := reconnect.next()
	if body, ok := next.Body.(protocol.Event); !ok || body.Seq != 3 {
		t.Fatalf("expected event seq 3 after the bound, got %#v", next.Body)
	}
}

func TestInvalidEventsAreRefusedBeforeStorageAndLaterEventsDeliver(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	sink := awaitSink(t, rig.module)

	invalid := map[string]string{
		"nested duplicate key": `{"a":{"b":1,"b":2}}`,
		"lone surrogate":       `{"text":"\ud800"}`,
		"oversized payload":    `{"text":"` + strings.Repeat("a", protocol.EventPayloadMaxBytes) + `"}`,
	}
	for name, payload := range invalid {
		event := network.Event{Network: testNetwork, AccountID: "acct-1", Kind: network.EventMessage, Payload: json.RawMessage(payload)}
		if err := sink.Event(context.Background(), event); err == nil {
			t.Fatalf("%s: event accepted", name)
		}
	}
	if got := rig.host.pendingSeqs(); len(got) != 0 {
		t.Fatalf("refused events left pending rows %v", got)
	}

	valid := network.Event{Network: testNetwork, AccountID: "acct-1", Kind: network.EventMessage, Payload: json.RawMessage(`{"text":"ok"}`)}
	if err := sink.Event(context.Background(), valid); err != nil {
		t.Fatal(err)
	}
	frame := conn.next()
	if body, ok := frame.Body.(protocol.Event); !ok || body.Seq != 1 {
		t.Fatalf("later valid event must deliver as seq 1, got %#v", frame.Body)
	}
}
