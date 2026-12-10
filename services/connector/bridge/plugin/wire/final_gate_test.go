package wire

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"testing"
	"time"
)

// TestWriterSkipsQueuedRequestWhoseContextEnded holds the writer on an earlier frame, queues a
// request with its own context, and cancels that context while the writer is held. The request
// is queued without a caller that could withdraw it, so only the writer can decide. The writer
// must skip it: the frame is never written and the item ends skipped.
func TestWriterSkipsQueuedRequestWhoseContextEnded(t *testing.T) {
	fa, fb := socketPair(t)
	defer fb.Close()
	gate := newGatedConn(fa)
	client := NewConn(gate, Options{})
	defer client.Close()

	ctxA, cancelA := context.WithCancel(context.Background())
	defer cancelA()
	go func() { _ = client.Call(ctxA, "first", nil, nil) }()
	waitFor(t, "first frame held in Write", func() bool { return gate.writes.Load() == 1 })

	ctxB, cancelB := context.WithCancel(context.Background())
	frame, err := encodeFrame(Envelope{V: Version, ID: newID(), M: "second", B: json.RawMessage("{}")})
	if err != nil {
		t.Fatal(err)
	}
	item := &outgoing{frame: frame, ctx: ctxB}
	client.requests <- item
	cancelB()
	gate.open()

	waitFor(t, "writer decided the queued item", func() bool { return item.state.Load() != itemQueued })
	if got := item.state.Load(); got != itemSkipped {
		t.Fatalf("item state = %d, want skipped (%d)", got, itemSkipped)
	}
	if first := readFrame(t, fb); first.M != "first" {
		t.Fatalf("first frame = %q, want first", first.M)
	}
	_ = fb.SetReadDeadline(time.Now().Add(200 * time.Millisecond))
	if e, err := ReadFrame(fb); err == nil {
		t.Fatalf("skipped request reached the peer as %q", e.M)
	} else {
		var ne net.Error
		if !errors.As(err, &ne) || !ne.Timeout() {
			t.Fatalf("expected read timeout, got %v", err)
		}
	}
	if n := gate.writes.Load(); n != 1 {
		t.Fatalf("Write called %d times, want 1", n)
	}

	// The connection keeps working after the skip.
	ctxLive, cancelLive := context.WithCancel(context.Background())
	defer cancelLive()
	go func() { _ = client.Call(ctxLive, "live", nil, nil) }()
	if live := readFrame(t, fb); live.M != "live" {
		t.Fatalf("frame after the skip = %q, want live", live.M)
	}
}

// TestWithdrawDecision pins the state rule the caller and the writer share: a queued request can be
// withdrawn, an already skipped one still reports withdrawn, and a started one cannot.
func TestWithdrawDecision(t *testing.T) {
	cases := []struct {
		state int32
		want  bool
		after int32
	}{
		{itemQueued, true, itemSkipped},
		{itemSkipped, true, itemSkipped},
		{itemWriting, false, itemWriting},
		{itemWritten, false, itemWritten},
	}
	for _, c := range cases {
		it := &outgoing{}
		it.state.Store(c.state)
		if got := withdraw(it); got != c.want {
			t.Errorf("withdraw(state %d) = %v, want %v", c.state, got, c.want)
		}
		if got := it.state.Load(); got != c.after {
			t.Errorf("state after withdraw(%d) = %d, want %d", c.state, got, c.after)
		}
	}
}
