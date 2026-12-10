package wire

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"os"
	"runtime"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"testing"
	"time"
)

type pingBody struct {
	N int    `json:"n"`
	S string `json:"s"`
}

const waitLimit = 5 * time.Second

func echoHandler(_ context.Context, _ string, body json.RawMessage) (any, error) {
	return body, nil
}

// socketPair returns two connected Unix stream sockets. Unlike net.Pipe they honour write deadlines.
func socketPair(t *testing.T) (net.Conn, net.Conn) {
	t.Helper()
	fds, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM, 0)
	if err != nil {
		t.Fatal(err)
	}
	fa := os.NewFile(uintptr(fds[0]), "wire-a")
	fb := os.NewFile(uintptr(fds[1]), "wire-b")
	defer fa.Close()
	defer fb.Close()
	a, err := net.FileConn(fa)
	if err != nil {
		t.Fatal(err)
	}
	b, err := net.FileConn(fb)
	if err != nil {
		a.Close()
		t.Fatal(err)
	}
	return a, b
}

// pair connects a client and a server Conn over a socketpair; both are closed at cleanup.
func pair(t *testing.T, client, server Options) (*Conn, *Conn) {
	t.Helper()
	fa, fb := socketPair(t)
	c := NewConn(fa, client)
	s := NewConn(fb, server)
	t.Cleanup(func() {
		c.Close()
		s.Close()
	})
	return c, s
}

func waitFor(t *testing.T, what string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(waitLimit)
	for !cond() {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(time.Millisecond)
	}
}

func outboundLen(c *Conn) int {
	c.mu.Lock()
	defer c.mu.Unlock()
	return len(c.outbound)
}

func inboundLen(c *Conn) int {
	c.mu.Lock()
	defer c.mu.Unlock()
	return len(c.inbound)
}

func waitDone(t *testing.T, c *Conn) {
	t.Helper()
	select {
	case <-c.Done():
	case <-time.After(waitLimit):
		t.Fatal("connection did not end")
	}
}

// blockingHandler counts entries, then waits for release or the request's cancellation.
func blockingHandler(entered *atomic.Int32, release <-chan struct{}) Handler {
	return func(ctx context.Context, _ string, _ json.RawMessage) (any, error) {
		entered.Add(1)
		select {
		case <-release:
			return nil, nil
		case <-ctx.Done():
			return nil, ctx.Err()
		}
	}
}

func TestCallsInBothDirectionsConcurrently(t *testing.T) {
	a, b := pair(t, Options{Handler: echoHandler}, Options{Handler: echoHandler})
	var wg sync.WaitGroup
	for _, side := range []*Conn{a, b} {
		for g := 0; g < 16; g++ {
			wg.Add(1)
			go func(c *Conn, g int) {
				defer wg.Done()
				for i := 0; i < 20; i++ {
					in := pingBody{N: g*100 + i, S: "hello"}
					var out pingBody
					if err := c.Call(context.Background(), "echo", in, &out); err != nil {
						t.Errorf("call %d/%d: %v", g, i, err)
						return
					}
					if out != in {
						t.Errorf("echo = %+v, want %+v", out, in)
					}
				}
			}(side, g)
		}
	}
	wg.Wait()
}

func TestCallWithNilOutAndNilInput(t *testing.T) {
	a, _ := pair(t, Options{}, Options{Handler: func(context.Context, string, json.RawMessage) (any, error) {
		return nil, nil
	}})
	if err := a.Call(context.Background(), "ping", nil, nil); err != nil {
		t.Fatalf("Call: %v", err)
	}
}

func TestErrorRepliesMapToSentinels(t *testing.T) {
	handler := func(_ context.Context, method string, _ json.RawMessage) (any, error) {
		for _, c := range codeCases {
			if c.code == method {
				return nil, fmt.Errorf("handler: %w", c.err)
			}
		}
		return nil, errors.New("plain failure")
	}
	a, _ := pair(t, Options{}, Options{Handler: handler})
	for _, c := range codeCases {
		err := a.Call(context.Background(), c.code, nil, nil)
		if !errors.Is(err, c.err) {
			t.Errorf("%s: errors.Is(%v, sentinel) = false", c.code, err)
		}
		if got := CodeOf(err); got != c.code {
			t.Errorf("%s: CodeOf = %q", c.code, got)
		}
	}
	err := a.Call(context.Background(), "plain", nil, nil)
	if err == nil || CodeOf(err) != CodeInternal {
		t.Errorf("plain handler error: %v (code %q), want internal", err, CodeOf(err))
	}
}

func TestMissingHandlerRepliesUnknownMethod(t *testing.T) {
	a, _ := pair(t, Options{}, Options{})
	err := a.Call(context.Background(), "nope", nil, nil)
	if !errors.Is(err, ErrUnknownMethod) {
		t.Fatalf("Call = %v, want ErrUnknownMethod", err)
	}
	if CodeOf(err) != CodeUnknownMethod {
		t.Fatalf("code = %q, want %q", CodeOf(err), CodeUnknownMethod)
	}
}

func TestIncomingBusyAtLimit(t *testing.T) {
	var entered atomic.Int32
	release := make(chan struct{})
	releaseOnce := sync.OnceFunc(func() { close(release) })
	defer releaseOnce()

	// The client allows more outgoing requests than the server allows incoming ones.
	client, _ := pair(t, Options{MaxInFlight: 2 * MaxInFlight}, Options{Handler: blockingHandler(&entered, release)})

	var wg sync.WaitGroup
	errs := make(chan error, MaxInFlight)
	for i := 0; i < MaxInFlight; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			errs <- client.Call(context.Background(), "block", nil, nil)
		}()
	}
	waitFor(t, "64 blocked handlers", func() bool { return entered.Load() == MaxInFlight })

	err := client.Call(context.Background(), "echo", nil, nil)
	if !errors.Is(err, ErrBusy) {
		t.Fatalf("65th incoming call = %v, want ErrBusy", err)
	}

	releaseOnce()
	wg.Wait()
	close(errs)
	for err := range errs {
		if err != nil {
			t.Errorf("blocked call returned %v", err)
		}
	}
}

func TestOutgoingBusyAtLimit(t *testing.T) {
	var entered atomic.Int32
	release := make(chan struct{})
	releaseOnce := sync.OnceFunc(func() { close(release) })
	defer releaseOnce()

	client, _ := pair(t, Options{}, Options{Handler: blockingHandler(&entered, release)})

	var wg sync.WaitGroup
	errs := make(chan error, MaxInFlight)
	for i := 0; i < MaxInFlight; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			errs <- client.Call(context.Background(), "block", nil, nil)
		}()
	}
	waitFor(t, "64 outgoing requests", func() bool { return outboundLen(client) == MaxInFlight })

	err := client.Call(context.Background(), "echo", nil, nil)
	if !errors.Is(err, ErrBusy) {
		t.Fatalf("65th outgoing call = %v, want ErrBusy", err)
	}

	releaseOnce()
	wg.Wait()
	close(errs)
	for err := range errs {
		if err != nil {
			t.Errorf("blocked call returned %v", err)
		}
	}
}

func TestCancelReachesHandlerAndCallReturnsAtOnce(t *testing.T) {
	var entered atomic.Int32
	seen := make(chan error, 1)
	handler := func(ctx context.Context, _ string, _ json.RawMessage) (any, error) {
		entered.Add(1)
		<-ctx.Done()
		seen <- ctx.Err()
		return nil, ctx.Err()
	}
	client, server := pair(t, Options{}, Options{Handler: handler})

	ctx, cancel := context.WithCancel(context.Background())
	errc := make(chan error, 1)
	go func() { errc <- client.Call(ctx, "block", nil, nil) }()
	waitFor(t, "handler entry", func() bool { return entered.Load() == 1 })

	cancel()
	select {
	case err := <-errc:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("Call = %v, want context.Canceled", err)
		}
	case <-time.After(waitLimit):
		t.Fatal("Call did not return after cancellation")
	}
	select {
	case err := <-seen:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("handler context error = %v, want context.Canceled", err)
		}
	case <-time.After(waitLimit):
		t.Fatal("handler context was not cancelled")
	}
	waitFor(t, "incoming slot freed", func() bool { return inboundLen(server) == 0 })
}

func TestLateReplyAfterCancelIsDropped(t *testing.T) {
	var entered atomic.Int32
	release := make(chan struct{})
	client, _ := pair(t, Options{}, Options{Handler: func(_ context.Context, _ string, _ json.RawMessage) (any, error) {
		entered.Add(1)
		<-release
		return map[string]string{"late": "yes"}, nil
	}})

	ctx, cancel := context.WithCancel(context.Background())
	errc := make(chan error, 1)
	go func() { errc <- client.Call(ctx, "slow", nil, nil) }()
	waitFor(t, "handler entry", func() bool { return entered.Load() == 1 })
	cancel()
	if err := <-errc; !errors.Is(err, context.Canceled) {
		t.Fatalf("Call = %v, want context.Canceled", err)
	}
	waitFor(t, "outgoing slot freed", func() bool { return outboundLen(client) == 0 })

	close(release) // the server now replies to a request the client has forgotten
	if err := client.Call(context.Background(), "echo", nil, nil); err != nil {
		t.Fatalf("connection unusable after late reply: %v", err)
	}
	if err := client.Err(); err != nil {
		t.Fatalf("late reply ended the connection: %v", err)
	}
}

func TestWriteDeadlineMissClosesConnection(t *testing.T) {
	fa, fb := socketPair(t)
	defer fb.Close() // the peer never reads
	var fired atomic.Int32
	client := NewConn(fa, Options{
		WriteTimeout:   100 * time.Millisecond,
		OnWriteTimeout: func() { fired.Add(1) },
	})
	defer client.Close()

	big := strings.Repeat("a", 1000<<10) // under MaxFrame, far above the socket buffer
	if err := client.Call(context.Background(), "big", map[string]string{"s": big}, nil); err == nil {
		t.Fatal("Call succeeded although the write deadline passed")
	}
	waitDone(t, client)
	if n := fired.Load(); n != 1 {
		t.Fatalf("OnWriteTimeout called %d times, want 1", n)
	}
}

func TestMalformedFrameFailsConnectionAndPendingCalls(t *testing.T) {
	fa, fb := socketPair(t)
	defer fb.Close()
	client := NewConn(fa, Options{})
	defer client.Close()

	errc := make(chan error, 1)
	go func() { errc <- client.Call(context.Background(), "pending", nil, nil) }()
	waitFor(t, "request in flight", func() bool { return outboundLen(client) == 1 })

	// A 3-byte body that is not JSON.
	if _, err := fb.Write([]byte{0, 0, 0, 3, 'a', 'b', 'c'}); err != nil {
		t.Fatal(err)
	}
	select {
	case err := <-errc:
		if err == nil {
			t.Fatal("pending call succeeded on a malformed frame")
		}
	case <-time.After(waitLimit):
		t.Fatal("pending call was not failed")
	}
	waitDone(t, client)
	if client.Err() == nil {
		t.Fatal("Err() is nil after the connection ended")
	}
}

func TestErrNotSentWhenConnectionClosed(t *testing.T) {
	a, _ := pair(t, Options{}, Options{})
	if err := a.Close(); err != nil {
		t.Fatal(err)
	}
	err := a.Call(context.Background(), "x", nil, nil)
	if !errors.Is(err, ErrNotSent) || !errors.Is(err, errClosed) {
		t.Fatalf("Call on closed conn = %v, want ErrNotSent wrapping errClosed", err)
	}
}

func TestErrNotSentWhenContextAlreadyDone(t *testing.T) {
	a, _ := pair(t, Options{}, Options{Handler: echoHandler})
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	err := a.Call(ctx, "echo", nil, nil)
	if !errors.Is(err, ErrNotSent) || !errors.Is(err, context.Canceled) {
		t.Fatalf("Call with done ctx = %v, want ErrNotSent wrapping context.Canceled", err)
	}
}

func TestErrNotSentWhenOutgoingBusy(t *testing.T) {
	var entered atomic.Int32
	release := make(chan struct{})
	releaseOnce := sync.OnceFunc(func() { close(release) })
	defer releaseOnce()

	client, _ := pair(t, Options{}, Options{Handler: blockingHandler(&entered, release)})

	var wg sync.WaitGroup
	for i := 0; i < MaxInFlight; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_ = client.Call(context.Background(), "block", nil, nil)
		}()
	}
	waitFor(t, "64 outgoing requests", func() bool { return outboundLen(client) == MaxInFlight })

	err := client.Call(context.Background(), "echo", nil, nil)
	if !errors.Is(err, ErrNotSent) || !errors.Is(err, ErrBusy) {
		t.Fatalf("65th outgoing call = %v, want ErrNotSent wrapping ErrBusy", err)
	}

	releaseOnce()
	wg.Wait()
}

func TestErrNotSentForEmptyMethod(t *testing.T) {
	a, _ := pair(t, Options{}, Options{Handler: echoHandler})
	if err := a.Call(context.Background(), "", nil, nil); !errors.Is(err, ErrNotSent) {
		t.Fatalf("empty method = %v, want ErrNotSent", err)
	}
}

func TestErrNotSentForMarshalError(t *testing.T) {
	a, _ := pair(t, Options{}, Options{Handler: echoHandler})
	if err := a.Call(context.Background(), "x", make(chan int), nil); !errors.Is(err, ErrNotSent) {
		t.Fatalf("unmarshalable input = %v, want ErrNotSent", err)
	}
}

func TestNoErrNotSentWhenPeerClosesAfterReading(t *testing.T) {
	fa, fb := socketPair(t)
	client := NewConn(fa, Options{})
	defer client.Close()
	go func() {
		_, _ = ReadFrame(fb) // the request was written; the peer reads it and hangs up
		fb.Close()
	}()
	err := client.Call(context.Background(), "x", nil, nil)
	if err == nil {
		t.Fatal("Call succeeded without a reply")
	}
	if errors.Is(err, ErrNotSent) {
		t.Fatalf("Call = %v, marked ErrNotSent after the request was written", err)
	}
}

func rawRequest(method string) Envelope {
	return Envelope{V: Version, ID: newID(), M: method, B: json.RawMessage("{}")}
}

func TestFloodEndsConnectionAndBoundsGoroutines(t *testing.T) {
	var entered atomic.Int32
	release := make(chan struct{})
	releaseOnce := sync.OnceFunc(func() { close(release) })
	defer releaseOnce()

	fa, fb := socketPair(t)
	defer fb.Close() // the raw peer never reads
	server := NewConn(fa, Options{Handler: blockingHandler(&entered, release)})
	defer server.Close()
	baseline := runtime.NumGoroutine()

	for i := 0; i < MaxInFlight; i++ {
		if err := WriteFrame(fb, rawRequest("block")); err != nil {
			t.Fatal(err)
		}
	}
	waitFor(t, "64 blocked handlers", func() bool { return entered.Load() == MaxInFlight })

	// Each over-limit request gets a busy reply, but the peer never reads them, so the writes stall.
	// The connection must end with errFlood rather than queue unbounded busy writers.
	maxGoroutines := baseline + 2*MaxInFlight + 32
	for i := 0; i < 5000; i++ {
		if err := WriteFrame(fb, rawRequest("echo")); err != nil {
			break // the server has ended the connection
		}
		if n := runtime.NumGoroutine(); n > maxGoroutines {
			t.Fatalf("goroutines = %d, want at most %d", n, maxGoroutines)
		}
	}
	waitDone(t, server)
	if !errors.Is(server.Err(), errFlood) {
		t.Fatalf("Err() = %v, want errFlood", server.Err())
	}
	releaseOnce()
}

func TestCloseIsIdempotent(t *testing.T) {
	a, _ := pair(t, Options{}, Options{})
	if err := a.Close(); err != nil {
		t.Fatalf("first Close: %v", err)
	}
	if err := a.Close(); err != nil {
		t.Fatalf("second Close: %v", err)
	}
	waitDone(t, a)
	if err := a.Call(context.Background(), "x", nil, nil); err == nil {
		t.Fatal("Call on a closed connection succeeded")
	}
}
