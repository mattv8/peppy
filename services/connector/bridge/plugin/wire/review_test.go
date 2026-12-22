package wire

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"runtime"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// gatedConn holds every Write until open is called, so a test controls when the writer is busy.
type gatedConn struct {
	net.Conn
	writes    atomic.Int32
	gate      chan struct{}
	closed    chan struct{}
	openOnce  sync.Once
	closeOnce sync.Once
}

func newGatedConn(c net.Conn) *gatedConn {
	return &gatedConn{Conn: c, gate: make(chan struct{}), closed: make(chan struct{})}
}

func (g *gatedConn) open() { g.openOnce.Do(func() { close(g.gate) }) }

func (g *gatedConn) Write(p []byte) (int, error) {
	g.writes.Add(1)
	select {
	case <-g.gate:
	case <-g.closed:
		return 0, net.ErrClosed
	}
	return g.Conn.Write(p)
}

func (g *gatedConn) Close() error {
	g.closeOnce.Do(func() { close(g.closed) })
	return g.Conn.Close()
}

func occupiedLen(c *Conn) int {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.occupied
}

func readFrame(t *testing.T, r net.Conn) Envelope {
	t.Helper()
	_ = r.SetReadDeadline(time.Now().Add(waitLimit))
	e, err := ReadFrame(r)
	if err != nil {
		t.Fatalf("read frame: %v", err)
	}
	return e
}

func writeFrame(t *testing.T, w net.Conn, e Envelope) {
	t.Helper()
	if err := WriteFrame(w, e); err != nil {
		t.Fatalf("write frame: %v", err)
	}
}

// writeRawFrame writes a length-prefixed body without validation, for malformed-frame tests.
func writeRawFrame(t *testing.T, w net.Conn, body string) {
	t.Helper()
	var buf bytes.Buffer
	_ = binary.Write(&buf, binary.BigEndian, uint32(len(body)))
	buf.WriteString(body)
	if _, err := w.Write(buf.Bytes()); err != nil {
		t.Fatalf("write raw frame: %v", err)
	}
}

func TestCancelledWhileQueuedIsNotSent(t *testing.T) {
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
	errB := make(chan error, 1)
	go func() { errB <- client.Call(ctxB, "second", nil, nil) }()
	waitFor(t, "second queued behind the writer", func() bool { return outboundLen(client) == 2 })
	cancelB()

	select {
	case err := <-errB:
		if !errors.Is(err, ErrNotSent) || !errors.Is(err, context.Canceled) {
			t.Fatalf("queued Call = %v, want ErrNotSent wrapping context.Canceled", err)
		}
	case <-time.After(waitLimit):
		t.Fatal("queued Call did not return after cancellation")
	}

	gate.open()
	if first := readFrame(t, fb); first.M != "first" {
		t.Fatalf("first frame = %q, want first", first.M)
	}
	_ = fb.SetReadDeadline(time.Now().Add(200 * time.Millisecond))
	if e, err := ReadFrame(fb); err == nil {
		t.Fatalf("withdrawn request reached the peer as %q", e.M)
	} else {
		var ne net.Error
		if !errors.As(err, &ne) || !ne.Timeout() {
			t.Fatalf("expected read timeout, got %v", err)
		}
	}
	if n := gate.writes.Load(); n != 1 {
		t.Fatalf("Write called %d times, want 1 (the withdrawn request must not be written)", n)
	}
}

func TestCancelDuringWriteReportsContextError(t *testing.T) {
	fa, fb := socketPair(t)
	defer fb.Close()
	gate := newGatedConn(fa)
	client := NewConn(gate, Options{})
	defer client.Close()

	ctx, cancel := context.WithCancel(context.Background())
	errc := make(chan error, 1)
	go func() { errc <- client.Call(ctx, "first", nil, nil) }()
	waitFor(t, "first frame held in Write", func() bool { return gate.writes.Load() == 1 })
	cancel()

	select {
	case err := <-errc:
		if !errors.Is(err, context.Canceled) || errors.Is(err, ErrNotSent) {
			t.Fatalf("in-flight Call = %v, want context.Canceled and not ErrNotSent", err)
		}
	case <-time.After(waitLimit):
		t.Fatal("Call did not return while its frame was being written")
	}

	gate.open()
	if first := readFrame(t, fb); first.M != "first" {
		t.Fatalf("first frame = %q, want first", first.M)
	}
	if cancelFrame := readFrame(t, fb); cancelFrame.M != MCancel {
		t.Fatalf("second frame = %q, want the cancel", cancelFrame.M)
	}
}

func TestOversizeRequestIsNotSent(t *testing.T) {
	fa, fb := socketPair(t)
	defer fb.Close()
	client := NewConn(fa, Options{})
	defer client.Close()

	big := strings.Repeat("a", MaxFrame)
	err := client.Call(context.Background(), "big", map[string]string{"s": big}, nil)
	if !errors.Is(err, ErrNotSent) {
		t.Fatalf("oversize Call = %v, want ErrNotSent", err)
	}
	if client.Err() != nil {
		t.Fatalf("oversize request ended the connection: %v", client.Err())
	}
	_ = fb.SetReadDeadline(time.Now().Add(200 * time.Millisecond))
	if _, err := ReadFrame(fb); err == nil {
		t.Fatal("oversize request reached the peer")
	} else {
		var ne net.Error
		if !errors.As(err, &ne) || !ne.Timeout() {
			t.Fatalf("expected read timeout, got %v", err)
		}
	}
}

// TestGoroutinesStayBoundedWhenPeerNeverReads floods a connection whose peer never reads replies
// and checks the peak goroutine count against the baseline plus MaxInFlight.
func TestGoroutinesStayBoundedWhenPeerNeverReads(t *testing.T) {
	const slack = 8
	runtime.GC()
	t.Run("handlers finish at once", func(t *testing.T) {
		fa, fb := socketPair(t)
		defer fb.Close()
		server := NewConn(fa, Options{Handler: echoHandler, WriteTimeout: 2 * time.Second})
		defer server.Close()
		limit := runtime.NumGoroutine() + MaxInFlight + slack

		peak := 0
		for i := 0; i < 5000; i++ {
			if err := WriteFrame(fb, rawRequest("echo")); err != nil {
				break
			}
			peak = max(peak, runtime.NumGoroutine())
		}
		waitDone(t, server)
		if peak > limit {
			t.Fatalf("goroutines peaked at %d, want at most %d", peak, limit)
		}
	})

	t.Run("handlers ignore cancellation", func(t *testing.T) {
		runtime.GC()
		var entered atomic.Int32
		release := make(chan struct{})
		releaseOnce := sync.OnceFunc(func() { close(release) })
		defer releaseOnce()
		stuck := func(context.Context, string, json.RawMessage) (any, error) {
			entered.Add(1)
			<-release
			return nil, nil
		}

		fa, fb := socketPair(t)
		defer fb.Close()
		server := NewConn(fa, Options{Handler: stuck, WriteTimeout: 2 * time.Second})
		defer server.Close()
		limit := runtime.NumGoroutine() + MaxInFlight + slack

		// Each request is cancelled at once, so its handler keeps its slot while the peer reuses
		// the ids of cancelled work. The slots must still bound the handler goroutines.
		peak := 0
		for i := 0; i < 5000; i++ {
			req := rawRequest("stuck")
			if err := WriteFrame(fb, req); err != nil {
				break
			}
			if err := WriteFrame(fb, cancelEnvelope(req.ID)); err != nil {
				break
			}
			peak = max(peak, runtime.NumGoroutine())
		}
		waitDone(t, server)
		releaseOnce()
		if peak > limit {
			t.Fatalf("goroutines peaked at %d, want at most %d", peak, limit)
		}
		if entered.Load() > MaxInFlight {
			t.Fatalf("%d handlers ran, want at most %d", entered.Load(), MaxInFlight)
		}
	})
}

func TestCloseDiscardsQueuedWorkAndReleasesSlots(t *testing.T) {
	t.Run("queued work", func(t *testing.T) {
		fa, fb := socketPair(t)
		defer fb.Close()
		entered := make(chan struct{}, 2)
		release := make(chan struct{})
		releaseOnce := sync.OnceFunc(func() { close(release) })
		defer releaseOnce()
		server := NewConn(fa, Options{MaxInFlight: 2, Handler: func(context.Context, string, json.RawMessage) (any, error) {
			entered <- struct{}{}
			<-release
			return nil, nil
		}})
		defer server.Close()
		server.handleRequest(rawRequest("running"))
		select {
		case <-entered:
		case <-time.After(waitLimit):
			t.Fatal("handler did not start")
		}

		// Model a second worker between completing its prior work and receiving again.
		server.mu.Lock()
		server.workers = 2
		server.mu.Unlock()
		body := json.RawMessage(`{"secret":"queued"}`)
		server.handleRequest(Envelope{V: Version, ID: newID(), M: "queued", B: body})
		if n := len(server.work); n != 1 {
			t.Fatalf("queued work = %d, want 1", n)
		}
		server.Close()
		if n := len(server.work); n != 0 {
			t.Fatalf("queued work after Close = %d, want 0", n)
		}
		if !bytes.Equal(body, make([]byte, len(body))) {
			t.Fatal("queued body was not cleared")
		}
		releaseOnce()
		waitFor(t, "all slots released", func() bool { return occupiedLen(server) == 0 })
		select {
		case <-entered:
			t.Fatal("queued work invoked the handler")
		default:
		}
	})

	t.Run("concurrent admission and close", func(t *testing.T) {
		fa, fb := socketPair(t)
		defer fb.Close()
		release := make(chan struct{})
		releaseOnce := sync.OnceFunc(func() { close(release) })
		defer releaseOnce()
		server := NewConn(fa, Options{MaxInFlight: 128, Handler: func(context.Context, string, json.RawMessage) (any, error) {
			<-release
			return nil, nil
		}})
		defer server.Close()
		started := make(chan struct{})
		finished := make(chan struct{})
		go func() {
			defer close(finished)
			close(started)
			for i := 0; i < 100; i++ {
				server.handleRequest(rawRequest("flood"))
			}
		}()
		<-started
		server.Close()
		if n := len(server.work); n != 0 {
			t.Fatalf("queued work after Close = %d, want 0", n)
		}
		<-finished
		if n := len(server.work); n != 0 {
			t.Fatalf("queued work after admissions finished = %d, want 0", n)
		}
		releaseOnce()
		waitFor(t, "all slots released", func() bool { return occupiedLen(server) == 0 })
	})
}

func TestCancelThenReuseIDKeepsNewSlot(t *testing.T) {
	fa, fb := socketPair(t)
	defer fb.Close()
	var entered atomic.Int32
	gates := map[string]chan struct{}{"first": make(chan struct{}), "second": make(chan struct{})}
	releaseFirst := sync.OnceFunc(func() { close(gates["first"]) })
	releaseSecond := sync.OnceFunc(func() { close(gates["second"]) })
	defer releaseFirst()
	defer releaseSecond()
	handler := func(_ context.Context, method string, _ json.RawMessage) (any, error) {
		entered.Add(1)
		<-gates[method] // ignores cancellation
		return map[string]string{"method": method}, nil
	}
	server := NewConn(fa, Options{Handler: handler})
	defer server.Close()

	id := newID()
	writeFrame(t, fb, Envelope{V: Version, ID: id, M: "first", B: json.RawMessage("{}")})
	waitFor(t, "first handler entered", func() bool { return entered.Load() == 1 })
	writeFrame(t, fb, cancelEnvelope(id))
	waitFor(t, "first request cancelled", func() bool { return inboundLen(server) == 0 })

	writeFrame(t, fb, Envelope{V: Version, ID: id, M: "second", B: json.RawMessage("{}")})
	waitFor(t, "second handler entered", func() bool { return entered.Load() == 2 })
	waitFor(t, "both instances occupying slots", func() bool { return occupiedLen(server) == 2 && inboundLen(server) == 1 })

	releaseFirst()
	waitFor(t, "cancelled instance finished", func() bool { return occupiedLen(server) == 1 })
	if n := inboundLen(server); n != 1 {
		t.Fatalf("active requests = %d after the cancelled instance finished, want the new one to remain", n)
	}

	releaseSecond()
	rep := readFrame(t, fb)
	if rep.Re != id || !strings.Contains(string(rep.B), `"second"`) {
		t.Fatalf("reply = %+v, want the reply of the second instance only", rep)
	}
	waitFor(t, "all slots released", func() bool { return occupiedLen(server) == 0 })
}

func TestMalformedRepliesCloseConnection(t *testing.T) {
	bad := map[string]string{
		"body and error":         `{"v":1,"id":"%[1]s","re":"%[2]s","b":{},"e":{"code":"invalid"}}`,
		"neither body nor error": `{"v":1,"id":"%[1]s","re":"%[2]s"}`,
		"empty error code":       `{"v":1,"id":"%[1]s","re":"%[2]s","e":{"code":""}}`,
		"newline in error code":  `{"v":1,"id":"%[1]s","re":"%[2]s","e":{"code":"bad\nline"}}`,
		"long error code":        `{"v":1,"id":"%[1]s","re":"%[2]s","e":{"code":"` + strings.Repeat("a", 65) + `"}}`,
		"long error message":     `{"v":1,"id":"%[1]s","re":"%[2]s","e":{"code":"invalid","message":"` + strings.Repeat("m", 1025) + `"}}`,
	}
	for name, tmpl := range bad {
		t.Run(name, func(t *testing.T) {
			fa, fb := socketPair(t)
			defer fb.Close()
			client := NewConn(fa, Options{})
			defer client.Close()

			errc := make(chan error, 1)
			go func() { errc <- client.Call(context.Background(), "pending", nil, nil) }()
			req := readFrame(t, fb)
			writeRawFrame(t, fb, fmt.Sprintf(tmpl, newID(), req.ID))

			select {
			case err := <-errc:
				if err == nil {
					t.Fatal("Call succeeded on a malformed reply")
				}
			case <-time.After(waitLimit):
				t.Fatal("pending call was not failed")
			}
			waitDone(t, client)
		})
	}
}

func TestEnvelopeShapeRules(t *testing.T) {
	const id = "a33d1591-698e-4277-a382-7cb9a5770111"
	body := json.RawMessage("{}")
	cases := []struct {
		name string
		env  Envelope
		ok   bool
	}{
		{"request with body", Envelope{V: Version, ID: id, M: "init", B: body}, true},
		{"request without body", Envelope{V: Version, ID: id, M: "init"}, false},
		{"request with error", Envelope{V: Version, ID: id, M: "init", B: body, E: &Error{Code: "invalid"}}, false},
		{"reply with body", Envelope{V: Version, ID: id, Re: id, B: body}, true},
		{"reply with error", Envelope{V: Version, ID: id, Re: id, E: &Error{Code: "busy"}}, true},
		{"reply with neither", Envelope{V: Version, ID: id, Re: id}, false},
		{"reply with both", Envelope{V: Version, ID: id, Re: id, B: body, E: &Error{Code: "busy"}}, false},
		{"reply with method", Envelope{V: Version, ID: id, Re: id, M: "init", B: body}, false},
		{"error code uppercase", Envelope{V: Version, ID: id, Re: id, E: &Error{Code: "Busy"}}, false},
		{"error code with space", Envelope{V: Version, ID: id, Re: id, E: &Error{Code: "a b"}}, false},
		{"error code 64 bytes", Envelope{V: Version, ID: id, Re: id, E: &Error{Code: "a" + strings.Repeat("b", 63)}}, true},
		{"error code 65 bytes", Envelope{V: Version, ID: id, Re: id, E: &Error{Code: "a" + strings.Repeat("b", 64)}}, false},
		{"error message 1 KiB", Envelope{V: Version, ID: id, Re: id, E: &Error{Code: "busy", Message: strings.Repeat("m", 1<<10)}}, true},
		{"error message over 1 KiB", Envelope{V: Version, ID: id, Re: id, E: &Error{Code: "busy", Message: strings.Repeat("m", 1<<10+1)}}, false},
	}
	for _, c := range cases {
		if err := validateFrame(c.env); (err == nil) != c.ok {
			t.Errorf("%s: validateFrame = %v, want ok=%v", c.name, err, c.ok)
		}
	}
}

func TestRemoteErrorTextIsSanitized(t *testing.T) {
	err := ErrorOf(CodeInvalid, "bad\nthing\x00\x1b["+strings.Repeat("é", 300))
	var re *RemoteError
	if !errors.As(err, &re) {
		t.Fatalf("ErrorOf returned %T, want *RemoteError", err)
	}
	if len(re.Message) > maxRemoteMessageBytes || !utf8.ValidString(re.Message) {
		t.Fatalf("message is %d bytes (valid UTF-8 %v), want at most %d", len(re.Message), utf8.ValidString(re.Message), maxRemoteMessageBytes)
	}
	if !strings.HasPrefix(re.Message, "badthing[") {
		t.Fatalf("message = %q, control characters were not stripped", re.Message)
	}
	if text := err.Error(); !strings.HasPrefix(text, "invalid: badthing[") || strings.ContainsAny(text, "\n\x00\x1b") {
		t.Fatalf("Error() = %q", text)
	}
	if !errors.Is(err, network.ErrInvalid) {
		t.Fatal("sanitized error lost its sentinel")
	}

	unknown := ErrorOf("Not A Code", "msg")
	if got := unknown.Error(); got != "remote_error: msg" {
		t.Fatalf("unknown code Error() = %q, want remote_error: msg", got)
	}
	if got := ErrorOf(CodeBusy, "").Error(); got != CodeBusy {
		t.Fatalf("empty message Error() = %q, want the code alone", got)
	}
}

func TestSendResultRefusesExplicitEmptyFields(t *testing.T) {
	empty := ""
	id := protocol.WireUUID(newID())
	cases := map[string]SendResult{
		"empty remoteId":  {RequestID: id, Outcome: "sent", RemoteID: &empty},
		"empty errorCode": {RequestID: id, Outcome: "failed", ErrorCode: &empty},
	}
	for name, res := range cases {
		if _, err := SendResultFromWire(res); !errors.Is(err, network.ErrInvalid) {
			t.Errorf("%s: err = %v, want network.ErrInvalid", name, err)
		}
	}
	if _, err := SendResultFromWire(SendResult{RequestID: id, Outcome: "unknown"}); err != nil {
		t.Errorf("absent optional fields rejected: %v", err)
	}
}

func TestCancelReleasesOutgoingSlot(t *testing.T) {
	var entered atomic.Int32
	release := make(chan struct{})
	releaseOnce := sync.OnceFunc(func() { close(release) })
	defer releaseOnce()
	client, _ := pair(t, Options{}, Options{Handler: blockingHandler(&entered, release)})

	ctx, cancel := context.WithCancel(context.Background())
	errc := make(chan error, 1)
	go func() { errc <- client.Call(ctx, "block", nil, nil) }()
	waitFor(t, "handler entered", func() bool { return entered.Load() == 1 })
	cancel()
	if err := <-errc; !errors.Is(err, context.Canceled) {
		t.Fatalf("cancelled Call = %v", err)
	}
	waitFor(t, "outgoing slot released", func() bool { return outboundLen(client) == 0 })
	releaseOnce()
	if err := client.Call(context.Background(), "echo", nil, nil); err != nil {
		t.Fatalf("call after cancellation: %v", err)
	}
}
