package server

import (
	"context"
	"encoding/json"
	"net"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

type observingPendingHost struct {
	*fakeHost
	limits chan int
}

func (h *observingPendingHost) Pending(ctx context.Context, after uint64, limit int) ([]StoredEvent, error) {
	h.limits <- limit
	return h.fakeHost.Pending(ctx, after, limit)
}

func TestDeliverLoopRespectsAvailableCallbackSlots(t *testing.T) {
	host := &observingPendingHost{fakeHost: newFakeHost(), limits: make(chan int, 4)}
	host.nextSeq = protocol.MaxQueuedCallback
	event := protocol.Event{Network: testNetwork, AccountID: "acct-1", Kind: "message", Payload: json.RawMessage(`{"text":"hi"}`)}
	for range 2 {
		if _, err := host.AppendEvent(context.Background(), event); err != nil {
			t.Fatal(err)
		}
	}

	conn, peer := net.Pipe()
	defer conn.Close()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Host: host}, nil)
	var firstID protocol.WireUUID
	for seq := 1; seq < protocol.MaxQueuedCallback; seq++ {
		id := newID()
		s.eventIDs[id] = uint64(seq)
		if seq == 1 {
			firstID = id
		}
	}
	done := make(chan struct{})
	go func() {
		defer close(done)
		s.deliverLoop(protocol.MaxQueuedCallback - 1)
	}()
	defer func() {
		s.cancel()
		<-done
	}()

	nextLimit := func() int {
		t.Helper()
		select {
		case limit := <-host.limits:
			return limit
		case <-time.After(5 * time.Second):
			t.Fatal("timed out waiting for Pending")
			return 0
		}
	}
	nextEvent := func() protocol.Event {
		t.Helper()
		select {
		case out := <-s.outbox:
			frame, err := protocol.Decode(out.encoded[4:])
			if err != nil {
				t.Fatal(err)
			}
			ev, ok := frame.Body.(protocol.Event)
			if !ok {
				t.Fatalf("expected event, got %T", frame.Body)
			}
			return ev
		case <-time.After(5 * time.Second):
			t.Fatal("timed out waiting for delivery")
			return protocol.Event{}
		}
	}

	if limit := nextLimit(); limit != 1 {
		t.Fatalf("Pending limit = %d, want 1", limit)
	}
	if ev := nextEvent(); ev.Seq != protocol.MaxQueuedCallback {
		t.Fatalf("first delivered sequence = %d", ev.Seq)
	}
	s.mu.Lock()
	count := len(s.eventIDs)
	s.mu.Unlock()
	if count != protocol.MaxQueuedCallback {
		t.Fatalf("unacknowledged count = %d, want %d", count, protocol.MaxQueuedCallback)
	}
	if err := s.acknowledge(protocol.Frame{ReplyTo: &firstID}, protocol.Ack{Seq: 1}); err != nil {
		t.Fatal(err)
	}
	if limit := nextLimit(); limit != 1 {
		t.Fatalf("Pending limit after ack = %d, want 1", limit)
	}
	if ev := nextEvent(); ev.Seq != protocol.MaxQueuedCallback+1 {
		t.Fatalf("second delivered sequence = %d", ev.Seq)
	}
}
