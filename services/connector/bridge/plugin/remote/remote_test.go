package remote

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"os"
	"slices"
	"sync"
	"sync/atomic"
	"syscall"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/wire"
)

const (
	testRequestID  = "1b9d6bcd-bbfd-4b2d-9e5b-3c5a9c9d9e01"
	otherRequestID = "6f1f0a3e-8b1d-4c57-9a55-2d6b1e2f3a4b"
	testFetchID    = "9c1f3e2a-7d4b-4e8f-8a6c-5b2d1e0f9a8b"
	testLoginA     = "0b7a9c4e-6f3d-4a51-8e2b-1c9d7f6e5a41"
	testLoginB     = "2e4d6f8a-1b3c-4d5e-9f70-a1b2c3d4e5f6"
)

// handler is a scripted plugin method. pc is the plugin's end of the connection, for calls the
// plugin makes back to the host.
type handler func(ctx context.Context, pc *wire.Conn, body json.RawMessage) (any, error)

func must[T any](value T, err error) T {
	if err != nil {
		panic(err)
	}
	return value
}

func strPtr(s string) *string { return &s }

func waitFor(t *testing.T, what string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for !cond() {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(5 * time.Millisecond)
	}
}

// socketPair returns two connected Unix stream sockets.
func socketPair(t *testing.T) (net.Conn, net.Conn) {
	t.Helper()
	fds, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM, 0)
	if err != nil {
		t.Fatal(err)
	}
	fa := os.NewFile(uintptr(fds[0]), "remote-a")
	fb := os.NewFile(uintptr(fds[1]), "remote-b")
	defer fa.Close()
	defer fb.Close()
	a, err := net.FileConn(fa)
	if err != nil {
		t.Fatal(err)
	}
	b, err := net.FileConn(fb)
	if err != nil {
		_ = a.Close()
		t.Fatal(err)
	}
	return a, b
}

// fakeProc is a plugin process whose end of the socket is served by a fake plugin. Kill ends the
// plugin side and closes Done, as an exited process would.
type fakeProc struct {
	host, plug net.Conn
	done       chan struct{}
	stop       chan struct{}
	once       sync.Once
	delay      time.Duration // Done closes this long after Kill, when set
	kills      atomic.Int32  // how many times Kill was called
}

func (p *fakeProc) Conn() net.Conn { return p.host }

func (p *fakeProc) Kill() error {
	p.kills.Add(1)
	p.once.Do(func() {
		_ = p.plug.Close()
		if p.delay == 0 {
			close(p.done)
			return
		}
		go func() {
			timer := time.NewTimer(p.delay)
			defer timer.Stop()
			select {
			case <-timer.C:
			case <-p.stop:
			}
			close(p.done)
		}()
	})
	return nil
}

func (p *fakeProc) Done() <-chan struct{} { return p.done }

func (p *fakeProc) killed() bool {
	select {
	case <-p.done:
		return true
	default:
		return false
	}
}

// fakePlugin serves the plugin end of a fakeProc with scripted handlers. init is answered with desc
// unless handlers overrides it.
type fakePlugin struct {
	proc *fakeProc
	conn atomic.Pointer[wire.Conn]
}

func newFakePlugin(t *testing.T, desc network.NetworkDescriptor, handlers map[string]handler) *fakePlugin {
	t.Helper()
	return newFakePluginWith(t, desc, handlers, 0)
}

// newFakePluginWith is newFakePlugin whose Done closes killDelay after Kill.
func newFakePluginWith(t *testing.T, desc network.NetworkDescriptor, handlers map[string]handler, killDelay time.Duration) *fakePlugin {
	t.Helper()
	host, plug := socketPair(t)
	fp := &fakePlugin{proc: &fakeProc{host: host, plug: plug, done: make(chan struct{}), stop: make(chan struct{}), delay: killDelay}}
	t.Cleanup(func() {
		_ = fp.proc.Kill()
		close(fp.proc.stop)
		<-fp.proc.done
	})
	conn := wire.NewConn(plug, wire.Options{Handler: func(ctx context.Context, method string, body json.RawMessage) (any, error) {
		if h, ok := handlers[method]; ok {
			return h(ctx, fp.conn.Load(), body)
		}
		switch method {
		case wire.MInit:
			return wire.InitReply{API: wire.Version, Descriptor: wire.DescriptorToWire(desc)}, nil
		case wire.MStart, wire.MStop, wire.MPause, wire.MResume:
			return nil, nil
		default:
			return nil, wire.ErrUnknownMethod
		}
	}})
	fp.conn.Store(conn)
	return fp
}

func (fp *fakePlugin) call() *wire.Conn { return fp.conn.Load() }

func testDescriptor(id string) network.NetworkDescriptor {
	flow := must(network.NewLoginFlow("qr", "QR code", network.LoginFlowQR))
	return must(network.NewNetworkDescriptor(id, "Fake", []network.LoginFlow{flow}, true))
}

func testOptions() Options {
	return Options{
		PluginID:     "pro.peppy.fake",
		Version:      "0.1.0",
		NetworkID:    "fake",
		AccountsDir:  "/var/lib/peppy/accounts",
		InitTimeout:  2 * time.Second,
		StartTimeout: 2 * time.Second,
		CloseTimeout: 200 * time.Millisecond,
	}
}

// gated waits for release (or for the request to be cancelled) before it runs next.
func gated(release <-chan struct{}, next handler) handler {
	return func(ctx context.Context, pc *wire.Conn, body json.RawMessage) (any, error) {
		select {
		case <-release:
		case <-ctx.Done():
			return nil, nil
		}
		return next(ctx, pc, body)
	}
}

func noReply(context.Context, *wire.Conn, json.RawMessage) (any, error) { return nil, nil }

// sendAck answers a send with the request's own id, as sent.
func sendAck(_ context.Context, _ *wire.Conn, body json.RawMessage) (any, error) {
	var req wire.SendRequest
	if err := json.Unmarshal(body, &req); err != nil {
		return nil, err
	}
	return wire.SendResult{RequestID: req.RequestID, Outcome: "sent", RemoteID: strPtr("r-1")}, nil
}

// sendChunks writes each chunk of the fetch before it replies.
func sendChunks(chunks ...[]byte) handler {
	return func(ctx context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
		for _, data := range chunks {
			if err := pc.Call(ctx, wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: data}, nil); err != nil {
				return nil, err
			}
		}
		return nil, nil
	}
}

// callLog records the session methods a fake plugin receives, in order.
type callLog struct {
	mu    sync.Mutex
	calls []string
}

func (l *callLog) add(method string) {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.calls = append(l.calls, method)
}

func (l *callLog) list() []string {
	l.mu.Lock()
	defer l.mu.Unlock()
	return slices.Clone(l.calls)
}

func recordCalls(log *callLog) map[string]handler {
	record := func(method string) handler {
		return func(context.Context, *wire.Conn, json.RawMessage) (any, error) {
			log.add(method)
			return nil, nil
		}
	}
	return map[string]handler{
		wire.MStart:  record(wire.MStart),
		wire.MPause:  record(wire.MPause),
		wire.MResume: record(wire.MResume),
		wire.MStop:   record(wire.MStop),
	}
}

// recordSink keeps the login steps, account states and events the adapter delivers.
type recordSink struct {
	mu     sync.Mutex
	steps  []recordedStep
	reject func(network.LoginStep) bool // optional: refused steps are not recorded
}

type recordedStep struct {
	loginID string
	step    network.LoginStep
}

func (s *recordSink) LoginStep(_ context.Context, loginID string, step network.LoginStep) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.reject != nil && s.reject(step) {
		return errors.New("sink refused the step")
	}
	s.steps = append(s.steps, recordedStep{loginID: loginID, step: step})
	return nil
}

func (s *recordSink) AccountState(context.Context, network.AccountState) error { return nil }

func (s *recordSink) Event(context.Context, network.Event) error { return nil }

func (s *recordSink) snapshot() []recordedStep {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.steps)
}

func failedWith(steps []recordedStep, loginID, code string) bool {
	for _, s := range steps {
		if f, ok := s.step.(network.Failed); ok && s.loginID == loginID && f.Code == code {
			return true
		}
	}
	return false
}

// recordStore records the host-side store calls the plugin makes.
type recordStore struct {
	mu    sync.Mutex
	calls []string
}

func (s *recordStore) record(call string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.calls = append(s.calls, call)
}

func (s *recordStore) list() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.calls)
}

func (s *recordStore) OpenAccount(context.Context, string, string) (*sql.DB, error) {
	return nil, errors.New("not used by these tests")
}

func (s *recordStore) OpenPending(context.Context, string, string) (*sql.DB, error) {
	return nil, errors.New("not used by these tests")
}

func (s *recordStore) PromotePending(_ context.Context, _, loginID, accountID string) error {
	s.record("promote " + loginID + " " + accountID)
	return nil
}

func (s *recordStore) DeleteAccount(_ context.Context, _, accountID string) error {
	s.record("delete_account " + accountID)
	return nil
}

func (s *recordStore) DeletePending(_ context.Context, _, loginID string) error {
	s.record("delete_pending " + loginID)
	return nil
}

// keyedStore is a recordStore that also leases databases.
type keyedStore struct {
	recordStore
	path string
}

func (s *keyedStore) LeaseAccount(context.Context, string, string) (network.DatabaseLease, error) {
	return network.DatabaseLease{Path: s.path, Key: bytes.Repeat([]byte{7}, 32)}, nil
}

func (s *keyedStore) LeasePending(context.Context, string, string) (network.DatabaseLease, error) {
	return network.DatabaseLease{Path: s.path, Key: bytes.Repeat([]byte{7}, 32)}, nil
}

// recordMedia keeps the chunks a fetch delivers. entered and gate are optional: a write signals
// entered when it starts and waits for gate to close.
type recordMedia struct {
	mu      sync.Mutex
	chunks  [][]byte
	entered chan struct{}
	gate    chan struct{}
}

func (m *recordMedia) WriteChunk(ctx context.Context, data []byte) error {
	if m.entered != nil {
		select {
		case m.entered <- struct{}{}:
		default:
		}
	}
	if m.gate != nil {
		select {
		case <-m.gate:
		case <-ctx.Done():
			return ctx.Err()
		}
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	m.chunks = append(m.chunks, bytes.Clone(data))
	return nil
}

func (m *recordMedia) snapshot() [][]byte {
	m.mu.Lock()
	defer m.mu.Unlock()
	return slices.Clone(m.chunks)
}

type harness struct {
	n    *Network
	fp   *fakePlugin
	sink *recordSink
}

// started connects a fake plugin and starts a session with a fresh sink and store.
func started(t *testing.T, handlers map[string]handler, store network.AccountStore) *harness {
	t.Helper()
	fp := newFakePlugin(t, testDescriptor("fake"), handlers)
	n, err := New(context.Background(), fp.proc, testOptions())
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	sink := &recordSink{}
	if err := n.Start(context.Background(), sink, store); err != nil {
		t.Fatalf("Start: %v", err)
	}
	return &harness{n: n, fp: fp, sink: sink}
}

func sendRequest() network.SendRequest {
	return must(network.NewSendRequest(testRequestID, "fake", "acc-1", "conv-1", "hello", ""))
}

func mediaRequest() network.MediaRequest {
	return must(network.NewMediaRequest(testFetchID, "fake", "acc-1", "media-1", 1<<20))
}

func loginStepRaw(step network.LoginStep) json.RawMessage {
	return must(wire.LoginStepToWire(step))
}

func TestNewRunsInit(t *testing.T) {
	fp := newFakePlugin(t, testDescriptor("fake"), nil)
	n, err := New(context.Background(), fp.proc, testOptions())
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	if got := n.Descriptor().ID; got != "fake" {
		t.Fatalf("descriptor ID = %q, want fake", got)
	}
	if !n.Active() {
		t.Fatal("expected an active process")
	}
}

func TestNewRejectsOtherNetworkAndKills(t *testing.T) {
	fp := newFakePlugin(t, testDescriptor("other"), nil)
	if _, err := New(context.Background(), fp.proc, testOptions()); err == nil {
		t.Fatal("expected an error for another network")
	}
	if !fp.proc.killed() {
		t.Fatal("plugin was not killed")
	}
}

func TestNewInitTimeoutKills(t *testing.T) {
	release := make(chan struct{})
	t.Cleanup(func() { close(release) })
	fp := newFakePlugin(t, testDescriptor("fake"), map[string]handler{wire.MInit: gated(release, noReply)})
	opts := testOptions()
	opts.InitTimeout = 100 * time.Millisecond
	if _, err := New(context.Background(), fp.proc, opts); err == nil {
		t.Fatal("expected an init timeout")
	}
	if !fp.proc.killed() {
		t.Fatal("plugin was not killed")
	}
}

func TestStartPluginErrorKillsAndStaysNil(t *testing.T) {
	fp := newFakePlugin(t, testDescriptor("fake"), map[string]handler{
		wire.MStart: func(context.Context, *wire.Conn, json.RawMessage) (any, error) {
			return nil, errors.New("boom")
		},
	})
	n, err := New(context.Background(), fp.proc, testOptions())
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	if err := n.Start(context.Background(), &recordSink{}, &recordStore{}); !errors.Is(err, ErrStartRefused) {
		t.Fatalf("Start returned %v, want ErrStartRefused", err)
	}
	if !fp.proc.killed() {
		t.Fatal("plugin was not killed")
	}
	if err := n.Logout(context.Background(), "acc-1"); !errors.Is(err, network.ErrPluginUnavailable) {
		t.Fatalf("Logout = %v, want ErrPluginUnavailable", err)
	}
}

func TestStartTimeoutKillsAndStaysNil(t *testing.T) {
	release := make(chan struct{})
	t.Cleanup(func() { close(release) })
	fp := newFakePlugin(t, testDescriptor("fake"), map[string]handler{wire.MStart: gated(release, noReply)})
	opts := testOptions()
	opts.StartTimeout = 100 * time.Millisecond
	n, err := New(context.Background(), fp.proc, opts)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	if err := n.Start(context.Background(), &recordSink{}, &recordStore{}); err != nil {
		t.Fatalf("Start returned %v, want nil", err)
	}
	if !fp.proc.killed() {
		t.Fatal("plugin was not killed")
	}
	if err := n.Pause(context.Background()); !errors.Is(err, network.ErrPluginUnavailable) {
		t.Fatalf("Pause = %v, want ErrPluginUnavailable", err)
	}
}

func TestStartWithoutProcessReturnsNil(t *testing.T) {
	fp := newFakePlugin(t, testDescriptor("fake"), nil)
	n, err := New(context.Background(), fp.proc, testOptions())
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	n.Detach()
	if err := n.Start(context.Background(), &recordSink{}, &recordStore{}); err != nil {
		t.Fatalf("Start without a process = %v, want nil", err)
	}
	if err := n.Pause(context.Background()); !errors.Is(err, network.ErrPluginUnavailable) {
		t.Fatalf("Pause = %v, want ErrPluginUnavailable", err)
	}
}

func TestStopEndsSessionForPlugin(t *testing.T) {
	h := started(t, nil, &recordStore{})
	if err := h.n.Stop(context.Background()); err != nil {
		t.Fatalf("Stop: %v", err)
	}
	err := h.fp.call().Call(context.Background(), wire.MStoreDeleteAccount, wire.DeleteAccountRequest{Network: "fake", AccountID: "acc-1"}, nil)
	if !errors.Is(err, network.ErrSessionClosed) {
		t.Fatalf("store call after Stop = %v, want ErrSessionClosed", err)
	}
}

func TestAttachMidSessionStartsAndRepausesSession(t *testing.T) {
	desc := testDescriptor("fake")
	first, second := &callLog{}, &callLog{}
	fp1 := newFakePlugin(t, desc, recordCalls(first))
	n, err := New(context.Background(), fp1.proc, testOptions())
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	if err := n.Start(context.Background(), &recordSink{}, &recordStore{}); err != nil {
		t.Fatalf("Start: %v", err)
	}
	if err := n.Pause(context.Background()); err != nil {
		t.Fatalf("Pause: %v", err)
	}

	busy := newFakePlugin(t, desc, nil)
	if err := n.Attach(context.Background(), busy.proc); err == nil {
		t.Fatal("Attach while a process is current must fail")
	}
	if !busy.proc.killed() {
		t.Fatal("refused process was not killed")
	}

	if err := n.Stop(context.Background()); err != nil {
		t.Fatalf("Stop: %v", err)
	}
	n.Detach()
	if fp1.proc.killed() {
		t.Fatal("Detach must leave a retired process to its caller")
	}
	_ = fp1.proc.Kill() // the supervisor ends the old process
	if err := n.Start(context.Background(), &recordSink{}, &recordStore{}); err != nil {
		t.Fatalf("Start in the gap: %v", err)
	}
	if err := n.Pause(context.Background()); !errors.Is(err, network.ErrPluginUnavailable) {
		t.Fatalf("Pause in the gap = %v, want ErrPluginUnavailable", err)
	}
	next := newFakePlugin(t, desc, recordCalls(second))
	if err := n.Attach(context.Background(), next.proc); err != nil {
		t.Fatalf("Attach: %v", err)
	}
	if !n.Active() {
		t.Fatal("expected the attached process to be active")
	}
	if got, want := second.list(), []string{wire.MStart, wire.MPause}; !slices.Equal(got, want) {
		t.Fatalf("new process calls = %v, want %v", got, want)
	}
	if got, want := first.list(), []string{wire.MStart, wire.MPause, wire.MStop}; !slices.Equal(got, want) {
		t.Fatalf("old process calls = %v, want %v", got, want)
	}
}

func TestAttachRejectsOtherDescriptorAndKills(t *testing.T) {
	fp := newFakePlugin(t, testDescriptor("fake"), nil)
	n, err := New(context.Background(), fp.proc, testOptions())
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	n.Detach()
	other := newFakePlugin(t, testDescriptor("other"), nil)
	if err := n.Attach(context.Background(), other.proc); err == nil {
		t.Fatal("Attach with another descriptor must fail")
	}
	if !other.proc.killed() {
		t.Fatal("plugin was not killed")
	}
}

func TestSendAnswered(t *testing.T) {
	h := started(t, map[string]handler{wire.MSend: sendAck}, &recordStore{})
	res := h.n.Send(context.Background(), sendRequest())
	if res.Outcome != network.SendSent || res.RemoteID != "r-1" || res.RequestID != testRequestID {
		t.Fatalf("Send = %+v, want sent with remote id r-1", res)
	}
}

func TestSendPluginGoneBeforeCallIsUnavailable(t *testing.T) {
	h := started(t, nil, &recordStore{})
	_ = h.fp.proc.Kill()
	waitFor(t, "the process to end", func() bool { return !h.n.Active() })
	res := h.n.Send(context.Background(), sendRequest())
	if res.Outcome != network.SendFailed || res.ErrorCode != wire.CodeUnavailable {
		t.Fatalf("Send = %+v, want failed/unavailable", res)
	}
}

func TestSendConnectionLostAfterWriteIsUnknown(t *testing.T) {
	h := started(t, map[string]handler{
		wire.MSend: func(_ context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
			_ = pc.Close()
			return nil, nil
		},
	}, &recordStore{})
	res := h.n.Send(context.Background(), sendRequest())
	if res.Outcome != network.SendUnknown {
		t.Fatalf("Send = %+v, want unknown", res)
	}
}

func TestSendRemoteErrorIsFailed(t *testing.T) {
	h := started(t, map[string]handler{
		wire.MSend: func(context.Context, *wire.Conn, json.RawMessage) (any, error) {
			return nil, wire.ErrUnknownMethod
		},
	}, &recordStore{})
	res := h.n.Send(context.Background(), sendRequest())
	if res.Outcome != network.SendFailed || res.ErrorCode != wire.CodeUnavailable {
		t.Fatalf("Send = %+v, want failed/unavailable", res)
	}
}

func TestSendOtherRequestIDIsUnknown(t *testing.T) {
	h := started(t, map[string]handler{
		wire.MSend: func(context.Context, *wire.Conn, json.RawMessage) (any, error) {
			return wire.SendResult{RequestID: otherRequestID, Outcome: "sent"}, nil
		},
	}, &recordStore{})
	res := h.n.Send(context.Background(), sendRequest())
	if res.Outcome != network.SendUnknown {
		t.Fatalf("Send = %+v, want unknown", res)
	}
}

func TestSendCancelledWhileWaitingIsUnknownAtOnce(t *testing.T) {
	release := make(chan struct{})
	t.Cleanup(func() { close(release) })
	h := started(t, map[string]handler{wire.MSend: gated(release, sendAck)}, &recordStore{})
	ctx, cancel := context.WithTimeout(context.Background(), 50*time.Millisecond)
	defer cancel()
	began := time.Now()
	res := h.n.Send(ctx, sendRequest())
	if elapsed := time.Since(began); elapsed > 2*time.Second {
		t.Fatalf("Send took %v after cancellation", elapsed)
	}
	if res.Outcome != network.SendUnknown {
		t.Fatalf("Send = %+v, want unknown", res)
	}
}

func TestLoginsFailWhenPluginDies(t *testing.T) {
	h := started(t, map[string]handler{wire.MLoginStart: noReply}, &recordStore{})
	for _, id := range []string{testLoginA, testLoginB} {
		if err := h.n.LoginStart(context.Background(), id, "qr"); err != nil {
			t.Fatalf("LoginStart: %v", err)
		}
	}
	_ = h.fp.proc.Kill()
	waitFor(t, "both logins to fail", func() bool {
		steps := h.sink.snapshot()
		return failedWith(steps, testLoginA, exitedCode) && failedWith(steps, testLoginB, exitedCode)
	})
}

func TestCompletedLoginIsNotReported(t *testing.T) {
	h := started(t, map[string]handler{wire.MLoginStart: noReply}, &recordStore{})
	for _, id := range []string{testLoginA, testLoginB} {
		if err := h.n.LoginStart(context.Background(), id, "qr"); err != nil {
			t.Fatalf("LoginStart: %v", err)
		}
	}
	complete := must(network.NewComplete("acc-1", "Ann"))
	notice := wire.LoginStepNotice{LoginID: testLoginA, Step: loginStepRaw(complete)}
	if err := h.fp.call().Call(context.Background(), wire.MSinkLoginStep, notice, nil); err != nil {
		t.Fatalf("sink_login_step: %v", err)
	}
	_ = h.fp.proc.Kill()
	waitFor(t, "the open login to fail", func() bool {
		return failedWith(h.sink.snapshot(), testLoginB, exitedCode)
	})
	if failedWith(h.sink.snapshot(), testLoginA, exitedCode) {
		t.Fatal("a completed login was reported as failed")
	}
}

func TestMediaChunksReachSinkInOrder(t *testing.T) {
	chunks := [][]byte{[]byte("one"), []byte("two"), []byte("three")}
	h := started(t, map[string]handler{wire.MFetchMedia: sendChunks(chunks...)}, &recordStore{})
	sink := &recordMedia{}
	if err := h.n.FetchMedia(context.Background(), mediaRequest(), sink); err != nil {
		t.Fatalf("FetchMedia: %v", err)
	}
	got := sink.snapshot()
	if len(got) != len(chunks) {
		t.Fatalf("got %d chunks, want %d", len(got), len(chunks))
	}
	for i := range chunks {
		if !bytes.Equal(got[i], chunks[i]) {
			t.Fatalf("chunk %d = %q, want %q", i, got[i], chunks[i])
		}
	}
}

func TestMediaChunkForUnknownFetchIsInvalid(t *testing.T) {
	h := started(t, nil, &recordStore{})
	err := h.fp.call().Call(context.Background(), wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: []byte("x")}, nil)
	if !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("chunk for unknown fetch = %v, want ErrInvalid", err)
	}
}

func TestMediaConcurrentChunkIsInvalid(t *testing.T) {
	opened := make(chan struct{}, 1)
	finish := make(chan struct{})
	h := started(t, map[string]handler{
		wire.MFetchMedia: func(context.Context, *wire.Conn, json.RawMessage) (any, error) {
			opened <- struct{}{}
			<-finish
			return nil, nil
		},
	}, &recordStore{})
	gate := make(chan struct{})
	entered := make(chan struct{}, 1)
	sink := &recordMedia{entered: entered, gate: gate}
	fetchErr := make(chan error, 1)
	go func() { fetchErr <- h.n.FetchMedia(context.Background(), mediaRequest(), sink) }()
	select {
	case <-opened:
	case <-time.After(5 * time.Second):
		t.Fatal("fetch_media never reached the plugin")
	}

	first := make(chan error, 1)
	go func() {
		first <- h.fp.call().Call(context.Background(), wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: []byte("a")}, nil)
	}()
	select {
	case <-entered:
	case <-time.After(5 * time.Second):
		t.Fatal("the first chunk never reached the sink")
	}
	err := h.fp.call().Call(context.Background(), wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: []byte("b")}, nil)
	if !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("second chunk while the first is in progress = %v, want ErrInvalid", err)
	}
	close(gate)
	if err := <-first; err != nil {
		t.Fatalf("first chunk: %v", err)
	}
	close(finish)
	// The refused overlap is latched, so the fetch fails even though the first write succeeded.
	if err := <-fetchErr; !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("FetchMedia after an overlapping chunk = %v, want ErrInvalid", err)
	}
}

func TestMediaChunkAfterFetchReturnedIsInvalid(t *testing.T) {
	h := started(t, map[string]handler{wire.MFetchMedia: sendChunks()}, &recordStore{})
	if err := h.n.FetchMedia(context.Background(), mediaRequest(), &recordMedia{}); err != nil {
		t.Fatalf("FetchMedia: %v", err)
	}
	err := h.fp.call().Call(context.Background(), wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: []byte("late")}, nil)
	if !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("chunk after FetchMedia returned = %v, want ErrInvalid", err)
	}
}

func TestFetchMediaWaitsForChunkInProgress(t *testing.T) {
	entered := make(chan struct{}, 1)
	h := started(t, map[string]handler{
		wire.MFetchMedia: func(_ context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
			// The chunk is sent off-thread, and the reply goes out once the write has started.
			go func() {
				_ = pc.Call(context.Background(), wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: []byte("a")}, nil)
			}()
			<-entered
			return nil, nil
		},
	}, &recordStore{})
	gate := make(chan struct{})
	sink := &recordMedia{entered: entered, gate: gate}
	done := make(chan error, 1)
	go func() { done <- h.n.FetchMedia(context.Background(), mediaRequest(), sink) }()

	time.Sleep(50 * time.Millisecond)
	select {
	case <-done:
		t.Fatal("FetchMedia returned while a chunk was still being written")
	default:
	}
	close(gate)
	if err := <-done; err != nil {
		t.Fatalf("FetchMedia: %v", err)
	}
	if got := len(sink.snapshot()); got != 1 {
		t.Fatalf("sink holds %d chunks after FetchMedia returned, want 1", got)
	}
}

func TestStoreLeaseReturnsPathAndKey(t *testing.T) {
	store := &keyedStore{path: "/var/lib/peppy/accounts/acc-1.db"}
	h := started(t, nil, store)
	var reply wire.LeaseReply
	req := wire.LeaseAccountRequest{Network: "fake", AccountID: "acc-1"}
	if err := h.fp.call().Call(context.Background(), wire.MStoreLeaseAccount, req, &reply); err != nil {
		t.Fatalf("lease: %v", err)
	}
	if reply.Path != store.path {
		t.Fatalf("lease path = %q, want %q", reply.Path, store.path)
	}
	if !bytes.Equal(reply.Key, bytes.Repeat([]byte{7}, 32)) {
		t.Fatalf("lease key = %x", reply.Key)
	}
}

func TestStoreWrongNetworkIsRefused(t *testing.T) {
	h := started(t, nil, &keyedStore{})
	req := wire.LeaseAccountRequest{Network: "other", AccountID: "acc-1"}
	err := h.fp.call().Call(context.Background(), wire.MStoreLeaseAccount, req, nil)
	if !errors.Is(err, network.ErrWrongNetwork) {
		t.Fatalf("lease for another network = %v, want ErrWrongNetwork", err)
	}
}

func TestStoreWithoutLeasesIsHeldByPlugin(t *testing.T) {
	h := started(t, nil, &recordStore{})
	req := wire.LeasePendingRequest{Network: "fake", LoginID: testLoginA}
	err := h.fp.call().Call(context.Background(), wire.MStoreLeasePending, req, nil)
	if !errors.Is(err, network.ErrHeldByPlugin) {
		t.Fatalf("lease from a store without leases = %v, want ErrHeldByPlugin", err)
	}
}

func TestStorePromoteAndDeleteReachStore(t *testing.T) {
	store := &recordStore{}
	h := started(t, nil, store)
	ctx := context.Background()
	calls := []struct {
		method string
		body   any
	}{
		{wire.MStorePromotePending, wire.PromotePendingRequest{Network: "fake", LoginID: testLoginA, AccountID: "acc-1"}},
		{wire.MStoreDeleteAccount, wire.DeleteAccountRequest{Network: "fake", AccountID: "acc-1"}},
		{wire.MStoreDeletePending, wire.DeletePendingRequest{Network: "fake", LoginID: testLoginB}},
	}
	for _, c := range calls {
		if err := h.fp.call().Call(ctx, c.method, c.body, nil); err != nil {
			t.Fatalf("%s: %v", c.method, err)
		}
	}
	want := []string{"promote " + testLoginA + " acc-1", "delete_account acc-1", "delete_pending " + testLoginB}
	if got := store.list(); !slices.Equal(got, want) {
		t.Fatalf("store calls = %v, want %v", got, want)
	}
}

func TestStoreCallsWithoutSessionAreClosed(t *testing.T) {
	fp := newFakePlugin(t, testDescriptor("fake"), nil)
	if _, err := New(context.Background(), fp.proc, testOptions()); err != nil {
		t.Fatalf("New: %v", err)
	}
	ctx := context.Background()
	err := fp.call().Call(ctx, wire.MStoreDeleteAccount, wire.DeleteAccountRequest{Network: "fake", AccountID: "acc-1"}, nil)
	if !errors.Is(err, network.ErrSessionClosed) {
		t.Fatalf("store call without a session = %v, want ErrSessionClosed", err)
	}
	err = fp.call().Call(ctx, wire.MSinkEvent, nil, nil)
	if !errors.Is(err, network.ErrSessionClosed) {
		t.Fatalf("sink call without a session = %v, want ErrSessionClosed", err)
	}
}

func TestCloseDatabaseAckedKeepsProcess(t *testing.T) {
	h := started(t, map[string]handler{wire.MStoreClose: noReply}, &recordStore{})
	if err := h.n.CloseDatabase(context.Background(), wire.StoreKindAccount, "acc-1"); err != nil {
		t.Fatalf("CloseDatabase: %v", err)
	}
	if h.fp.proc.killed() {
		t.Fatal("an acknowledged close must not kill the process")
	}
}

func TestCloseDatabaseTimeoutKillsAndReturnsNil(t *testing.T) {
	release := make(chan struct{})
	t.Cleanup(func() { close(release) })
	h := started(t, map[string]handler{wire.MStoreClose: gated(release, noReply)}, &recordStore{})
	if err := h.n.CloseDatabase(context.Background(), wire.StoreKindPending, testLoginA); err != nil {
		t.Fatalf("CloseDatabase = %v, want nil after the process ends", err)
	}
	if !h.fp.proc.killed() {
		t.Fatal("a close that times out must kill the process")
	}
}

func TestCloseDatabaseWithoutProcessIsNil(t *testing.T) {
	fp := newFakePlugin(t, testDescriptor("fake"), nil)
	n, err := New(context.Background(), fp.proc, testOptions())
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	n.Detach()
	_ = fp.proc.Kill() // the supervisor ends the detached process
	if err := n.CloseDatabase(context.Background(), wire.StoreKindAccount, "acc-1"); err != nil {
		t.Fatalf("CloseDatabase without a process = %v, want nil", err)
	}
}

func TestInFlightWhileSendBlocks(t *testing.T) {
	release := make(chan struct{})
	h := started(t, map[string]handler{wire.MSend: gated(release, sendAck)}, &recordStore{})
	res := make(chan network.SendResult, 1)
	go func() { res <- h.n.Send(context.Background(), sendRequest()) }()
	waitFor(t, "the send to be in flight", h.n.InFlight)
	if !h.n.Active() {
		t.Fatal("expected an active process while the send is in flight")
	}
	close(release)
	if got := <-res; got.Outcome != network.SendSent {
		t.Fatalf("Send = %+v, want sent", got)
	}
	waitFor(t, "the send to finish", func() bool { return !h.n.InFlight() })
}

func TestActiveFalseAfterProcessExits(t *testing.T) {
	h := started(t, nil, &recordStore{})
	if !h.n.Active() {
		t.Fatal("expected an active process")
	}
	_ = h.fp.proc.Kill()
	waitFor(t, "Active to turn false", func() bool { return !h.n.Active() })
}

// setDeadline overrides one operation deadline for the rest of the test.
func setDeadline(t *testing.T, d *time.Duration, v time.Duration) {
	t.Helper()
	old := *d
	*d = v
	t.Cleanup(func() { *d = old })
}

// recvErr waits for one result from a goroutine.
func recvErr(t *testing.T, ch <-chan error) error {
	t.Helper()
	select {
	case err := <-ch:
		return err
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for a result")
		return nil
	}
}

// startedSink is started with a caller-built sink.
func startedSink(t *testing.T, fp *fakePlugin, store network.AccountStore, sink *recordSink) *harness {
	t.Helper()
	n, err := New(context.Background(), fp.proc, testOptions())
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	if err := n.Start(context.Background(), sink, store); err != nil {
		t.Fatalf("Start: %v", err)
	}
	return &harness{n: n, fp: fp, sink: sink}
}

// logBuffer collects Options.Logf output.
type logBuffer struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (l *logBuffer) logf(format string, args ...any) {
	l.mu.Lock()
	defer l.mu.Unlock()
	fmt.Fprintf(&l.buf, format+"\n", args...)
}

func (l *logBuffer) String() string {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.buf.String()
}

// Detach hands the process to its caller: the watcher does not kill it.
func TestDetachLeavesProcessToCaller(t *testing.T) {
	fp := newFakePlugin(t, testDescriptor("fake"), nil)
	n, err := New(context.Background(), fp.proc, testOptions())
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	n.Detach()
	time.Sleep(100 * time.Millisecond) // give the watcher time to act, if it were going to
	if got := fp.proc.kills.Load(); got != 0 {
		t.Fatalf("Detach killed the process %d times, want 0", got)
	}
}

// An unexpected conn end still kills the process.
func TestUnexpectedConnCloseKillsProcess(t *testing.T) {
	fp := newFakePlugin(t, testDescriptor("fake"), nil)
	if _, err := New(context.Background(), fp.proc, testOptions()); err != nil {
		t.Fatalf("New: %v", err)
	}
	_ = fp.call().Close() // the plugin side drops the connection
	waitFor(t, "the watcher to kill the process", func() bool { return fp.proc.kills.Load() > 0 })
}

// A rapid reconnect never reuses the retired process, even before the supervisor attaches.
func TestRapidReconnectNeverReusesRetiredProcess(t *testing.T) {
	desc := testDescriptor("fake")
	old, next := &callLog{}, &callLog{}
	fp1 := newFakePlugin(t, desc, recordCalls(old))
	n, err := New(context.Background(), fp1.proc, testOptions())
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	ctx := context.Background()
	if err := n.Start(ctx, &recordSink{}, &recordStore{}); err != nil {
		t.Fatalf("Start: %v", err)
	}
	if err := n.Stop(ctx); err != nil {
		t.Fatalf("Stop: %v", err)
	}
	if err := n.Start(ctx, &recordSink{}, &recordStore{}); err != nil {
		t.Fatalf("Start after Stop: %v", err)
	}
	if n.Active() {
		t.Fatal("a retired process must not be active")
	}
	if err := n.LoginStart(ctx, testLoginA, "qr"); !errors.Is(err, network.ErrPluginUnavailable) {
		t.Fatalf("LoginStart in the gap = %v, want ErrPluginUnavailable", err)
	}
	fp2 := newFakePlugin(t, desc, recordCalls(next))
	if err := n.Attach(ctx, fp2.proc); err != nil {
		t.Fatalf("Attach: %v", err)
	}
	if got, want := next.list(), []string{wire.MStart}; !slices.Equal(got, want) {
		t.Fatalf("new process calls = %v, want %v", got, want)
	}
	if got, want := old.list(), []string{wire.MStart, wire.MStop}; !slices.Equal(got, want) {
		t.Fatalf("old process calls = %v, want %v", got, want)
	}
	n.Detach() // a late Detach must not end the live, started process
	time.Sleep(50 * time.Millisecond)
	if got := fp2.proc.kills.Load(); got != 0 {
		t.Fatalf("late Detach killed the live process %d times", got)
	}
}

// CloseDatabase waits for the exit when the connection drops before the process ends.
func TestCloseDatabaseWaitsForExitAfterEOF(t *testing.T) {
	desc := testDescriptor("fake")
	fp := newFakePluginWith(t, desc, map[string]handler{
		wire.MStoreClose: func(_ context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
			_ = pc.Close() // EOF before the process has exited
			return nil, nil
		},
	}, 100*time.Millisecond)
	h := startedSink(t, fp, &recordStore{}, &recordSink{})
	if err := h.n.CloseDatabase(context.Background(), wire.StoreKindAccount, "acc-1"); err != nil {
		t.Fatalf("CloseDatabase: %v", err)
	}
	if !fp.proc.killed() {
		t.Fatal("CloseDatabase returned before the process exited")
	}
}

// A plugin that reads but never answers a send is retired at the deadline; another network is not
// affected.
func TestSilentPluginSendDeadlineRetiresOnlyThatPlugin(t *testing.T) {
	setDeadline(t, &sendDeadline, 100*time.Millisecond)
	release := make(chan struct{})
	t.Cleanup(func() { close(release) })
	silent := started(t, map[string]handler{wire.MSend: gated(release, noReply)}, &recordStore{})
	other := started(t, map[string]handler{wire.MSend: sendAck}, &recordStore{})

	res := silent.n.Send(context.Background(), sendRequest())
	if res.Outcome != network.SendUnknown {
		t.Fatalf("silent send = %+v, want unknown", res)
	}
	if silent.fp.proc.kills.Load() == 0 {
		t.Fatal("the silent plugin was not killed")
	}
	if got := other.n.Send(context.Background(), sendRequest()); got.Outcome != network.SendSent {
		t.Fatalf("other network's send = %+v, want sent", got)
	}
}

// A silent pause times out without blocking, and the process is retired.
func TestSilentPluginPauseTimesOut(t *testing.T) {
	setDeadline(t, &pauseDeadline, 100*time.Millisecond)
	release := make(chan struct{})
	t.Cleanup(func() { close(release) })
	h := started(t, map[string]handler{wire.MPause: gated(release, noReply)}, &recordStore{})
	began := time.Now()
	if err := h.n.Pause(context.Background()); err == nil {
		t.Fatal("a silent pause must fail")
	}
	if elapsed := time.Since(began); elapsed > 3*time.Second {
		t.Fatalf("Pause took %v", elapsed)
	}
	if h.fp.proc.kills.Load() == 0 {
		t.Fatal("the silent plugin was not killed")
	}
}

// A silent fetch ends at its idle deadline and the process is retired.
func TestSilentFetchIdleDeadlineRetires(t *testing.T) {
	setDeadline(t, &fetchIdleDeadline, 100*time.Millisecond)
	release := make(chan struct{})
	t.Cleanup(func() { close(release) })
	h := started(t, map[string]handler{wire.MFetchMedia: gated(release, noReply)}, &recordStore{})
	err := h.n.FetchMedia(context.Background(), mediaRequest(), &recordMedia{})
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("FetchMedia = %v, want DeadlineExceeded", err)
	}
	if h.fp.proc.kills.Load() == 0 {
		t.Fatal("the silent plugin was not killed")
	}
}

// A terminal step the sink refuses leaves the login open, so the exit notice is the only terminal
// delivered.
func TestLoginTerminalRejectedThenExitDeliversOnce(t *testing.T) {
	sink := &recordSink{reject: func(step network.LoginStep) bool {
		_, ok := step.(network.Complete)
		return ok
	}}
	fp := newFakePlugin(t, testDescriptor("fake"), map[string]handler{wire.MLoginStart: noReply})
	h := startedSink(t, fp, &recordStore{}, sink)
	ctx := context.Background()
	if err := h.n.LoginStart(ctx, testLoginA, "qr"); err != nil {
		t.Fatalf("LoginStart: %v", err)
	}
	complete := must(network.NewComplete("acc-1", "Ann"))
	notice := wire.LoginStepNotice{LoginID: testLoginA, Step: loginStepRaw(complete)}
	if err := fp.call().Call(ctx, wire.MSinkLoginStep, notice, nil); err == nil {
		t.Fatal("the refused terminal step must report an error to the plugin")
	}
	_ = fp.proc.Kill()
	waitFor(t, "the exit notice", func() bool { return failedWith(sink.snapshot(), testLoginA, exitedCode) })
	accepted := 0
	for _, s := range sink.snapshot() {
		if s.loginID == testLoginA {
			accepted++
		}
	}
	if accepted != 1 {
		t.Fatalf("accepted terminal steps for the login = %d, want 1", accepted)
	}
}

// LoginCancel keeps the login tracked until a terminal step or the exit arrives.
func TestLoginCancelKeepsTrackingUntilTerminal(t *testing.T) {
	fp := newFakePlugin(t, testDescriptor("fake"), map[string]handler{
		wire.MLoginStart:  noReply,
		wire.MLoginCancel: noReply,
	})
	h := startedSink(t, fp, &recordStore{}, &recordSink{})
	ctx := context.Background()
	if err := h.n.LoginStart(ctx, testLoginA, "qr"); err != nil {
		t.Fatalf("LoginStart: %v", err)
	}
	if err := h.n.LoginCancel(ctx, testLoginA); err != nil {
		t.Fatalf("LoginCancel: %v", err)
	}
	_ = fp.proc.Kill()
	waitFor(t, "the exit notice after a cancel", func() bool {
		return failedWith(h.sink.snapshot(), testLoginA, exitedCode)
	})
}

// A Pause issued while Attach is blocked in start is not lost: Attach applies it before it
// publishes the process.
func TestPauseDuringBlockedAttachIsReconciled(t *testing.T) {
	desc := testDescriptor("fake")
	ctx := context.Background()
	idle := newFakePlugin(t, desc, nil)
	n, err := New(ctx, idle.proc, testOptions())
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	n.Detach()
	if err := n.Start(ctx, &recordSink{}, &recordStore{}); err != nil {
		t.Fatalf("Start: %v", err)
	}

	log := &callLog{}
	entered := make(chan struct{}, 1)
	release := make(chan struct{})
	handlers := recordCalls(log)
	handlers[wire.MStart] = func(context.Context, *wire.Conn, json.RawMessage) (any, error) {
		entered <- struct{}{}
		<-release
		log.add(wire.MStart)
		return nil, nil
	}
	fp := newFakePlugin(t, desc, handlers)
	attachErr := make(chan error, 1)
	go func() { attachErr <- n.Attach(ctx, fp.proc) }()
	select {
	case <-entered:
	case <-time.After(5 * time.Second):
		t.Fatal("Attach never started the process")
	}
	if err := n.Pause(ctx); !errors.Is(err, network.ErrPluginUnavailable) {
		t.Fatalf("Pause during Attach = %v, want ErrPluginUnavailable", err)
	}
	close(release)
	if err := recvErr(t, attachErr); err != nil {
		t.Fatalf("Attach: %v", err)
	}
	if got, want := log.list(), []string{wire.MStart, wire.MPause}; !slices.Equal(got, want) {
		t.Fatalf("calls on the new process = %v, want %v", got, want)
	}
}

// A chunk from a retired process is refused, and nothing reaches the sink.
func TestMediaChunkFromRetiredProcessRefused(t *testing.T) {
	opened := make(chan struct{}, 1)
	finish := make(chan struct{})
	h := started(t, map[string]handler{
		wire.MFetchMedia: func(context.Context, *wire.Conn, json.RawMessage) (any, error) {
			opened <- struct{}{}
			<-finish
			return nil, nil
		},
	}, &recordStore{})
	sink := &recordMedia{}
	done := make(chan error, 1)
	go func() { done <- h.n.FetchMedia(context.Background(), mediaRequest(), sink) }()
	select {
	case <-opened:
	case <-time.After(5 * time.Second):
		t.Fatal("fetch_media never reached the plugin")
	}
	ctx := context.Background()
	if err := h.n.Stop(ctx); err != nil {
		t.Fatalf("Stop: %v", err)
	}
	err := h.fp.call().Call(ctx, wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: []byte("late")}, nil)
	if !errors.Is(err, network.ErrSessionClosed) {
		t.Fatalf("chunk from a retired process = %v, want ErrSessionClosed", err)
	}
	close(finish)
	if err := recvErr(t, done); err != nil {
		t.Fatalf("FetchMedia: %v", err)
	}
	if got := len(sink.snapshot()); got != 0 {
		t.Fatalf("sink received %d chunks from a retired process", got)
	}
}

// The total is capped at MaxBytes, and a rejected chunk is latched: the next chunk, which would fit,
// is refused with the same error, and so is the fetch.
func TestMediaMaxBytesEnforcedAndLatched(t *testing.T) {
	req := must(network.NewMediaRequest(testFetchID, "fake", "acc-1", "media-1", 5))
	errs := make(chan error, 2)
	h := started(t, map[string]handler{
		wire.MFetchMedia: func(ctx context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
			if err := pc.Call(ctx, wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: []byte("abc")}, nil); err != nil {
				return nil, err
			}
			errs <- pc.Call(ctx, wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: []byte("defg")}, nil)
			errs <- pc.Call(ctx, wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: []byte("x")}, nil)
			return nil, nil
		},
	}, &recordStore{})
	sink := &recordMedia{}
	if err := h.n.FetchMedia(context.Background(), req, sink); !errors.Is(err, network.ErrMediaTooLarge) {
		t.Fatalf("FetchMedia = %v, want ErrMediaTooLarge", err)
	}
	for i := 0; i < 2; i++ {
		if err := recvErr(t, errs); !errors.Is(err, network.ErrMediaTooLarge) {
			t.Fatalf("chunk %d after the cap = %v, want ErrMediaTooLarge", i, err)
		}
	}
	got := sink.snapshot()
	if len(got) != 1 || string(got[0]) != "abc" {
		t.Fatalf("sink chunks = %q, want only \"abc\"", got)
	}
}

// Callbacks sent during init are refused, so a new process cannot reach the session's store early.
func TestCallbacksDuringInitRefused(t *testing.T) {
	desc := testDescriptor("fake")
	initErr := make(chan error, 1)
	fp := newFakePlugin(t, desc, map[string]handler{
		wire.MInit: func(ctx context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
			initErr <- pc.Call(ctx, wire.MStoreDeleteAccount, wire.DeleteAccountRequest{Network: "fake", AccountID: "acc-1"}, nil)
			return wire.InitReply{API: wire.Version, Descriptor: wire.DescriptorToWire(desc)}, nil
		},
	})
	if _, err := New(context.Background(), fp.proc, testOptions()); err != nil {
		t.Fatalf("New: %v", err)
	}
	if err := recvErr(t, initErr); !errors.Is(err, network.ErrSessionClosed) {
		t.Fatalf("callback during init = %v, want ErrSessionClosed", err)
	}
}

// Logs carry the plugin id and a local reason, never the peer's message.
func TestLogsNeverCarryPeerText(t *testing.T) {
	logs := &logBuffer{}
	opts := testOptions()
	opts.Logf = logs.logf
	fp := newFakePlugin(t, testDescriptor("fake"), map[string]handler{
		wire.MStart: func(context.Context, *wire.Conn, json.RawMessage) (any, error) {
			return nil, errors.New("sekrit\nmessage")
		},
	})
	n, err := New(context.Background(), fp.proc, opts)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	if err := n.Start(context.Background(), &recordSink{}, &recordStore{}); !errors.Is(err, ErrStartRefused) {
		t.Fatalf("Start: %v", err)
	}
	text := logs.String()
	if bytes.Contains([]byte(text), []byte("sekrit")) {
		t.Fatalf("log carries peer text: %q", text)
	}
	if !bytes.Contains([]byte(text), []byte("pro.peppy.fake")) || !bytes.Contains([]byte(text), []byte("plugin_error")) {
		t.Fatalf("log lacks the plugin id or local reason: %q", text)
	}
}

// An expired caller ctx does not shorten the teardown wait: CloseDatabase waits for a held Done
// within the teardown budget, then returns nil.
func TestCloseDatabaseExpiredCallerWaitsForHeldDone(t *testing.T) {
	fp := newFakePluginWith(t, testDescriptor("fake"), nil, 300*time.Millisecond)
	h := startedSink(t, fp, &recordStore{}, &recordSink{})
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if err := h.n.CloseDatabaseBy(ctx, time.Now().Add(2*time.Second), wire.StoreKindAccount, "acc-1"); err != nil {
		t.Fatalf("CloseDatabase = %v, want nil once Done closes", err)
	}
	if !fp.proc.killed() {
		t.Fatal("CloseDatabase returned before the process exited")
	}
}

// A holder whose Done stays open past the teardown budget makes CloseDatabase fail.
func TestCloseDatabaseFailsWhenExitNotConfirmedInBudget(t *testing.T) {
	fp := newFakePluginWith(t, testDescriptor("fake"), nil, 3*time.Second)
	h := startedSink(t, fp, &recordStore{}, &recordSink{})
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	started := time.Now()
	if err := h.n.CloseDatabaseBy(ctx, time.Now().Add(100*time.Millisecond), wire.StoreKindAccount, "acc-1"); !errors.Is(err, network.ErrCloseUnconfirmed) {
		t.Fatalf("CloseDatabase = %v, want ErrCloseUnconfirmed", err)
	}
	if elapsed := time.Since(started); elapsed < 80*time.Millisecond || elapsed > time.Second {
		t.Fatalf("close took %v, want approximately one budget", elapsed)
	}
}

func TestCloseDatabaseByUsesSuppliedDeadline(t *testing.T) {
	fp := newFakePluginWith(t, testDescriptor("fake"), map[string]handler{
		wire.MStoreClose: func(ctx context.Context, _ *wire.Conn, _ json.RawMessage) (any, error) {
			<-ctx.Done()
			return nil, ctx.Err()
		},
	}, 3*time.Second)
	h := startedSink(t, fp, &recordStore{}, &recordSink{})
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	started := time.Now()
	err := h.n.CloseDatabaseBy(ctx, started.Add(100*time.Millisecond), wire.StoreKindAccount, "acc-1")
	if !errors.Is(err, network.ErrCloseUnconfirmed) {
		t.Fatalf("CloseDatabaseBy = %v, want ErrCloseUnconfirmed", err)
	}
	if elapsed := time.Since(started); elapsed < 80*time.Millisecond || elapsed > time.Second {
		t.Fatalf("close took %v, want approximately the supplied deadline", elapsed)
	}
}

// The plugin sends the first login step, then dies before answering login_start. The login is
// reported once, as plugin_exited, and the start call returns nil.
func TestLoginStartCrashAfterFirstStepReportsExitOnce(t *testing.T) {
	release := make(chan struct{})
	t.Cleanup(func() { close(release) })
	stepSent := make(chan struct{}, 1)
	fp := newFakePlugin(t, testDescriptor("fake"), map[string]handler{
		wire.MLoginStart: func(ctx context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
			qr := must(network.NewDisplayQR("qr-data", "2030-01-01T00:00:00Z"))
			if err := pc.Call(ctx, wire.MSinkLoginStep, wire.LoginStepNotice{LoginID: testLoginA, Step: loginStepRaw(qr)}, nil); err != nil {
				return nil, err
			}
			stepSent <- struct{}{}
			<-release
			return nil, nil
		},
	})
	sink := &recordSink{}
	h := startedSink(t, fp, &recordStore{}, sink)
	started := make(chan error, 1)
	go func() { started <- h.n.LoginStart(context.Background(), testLoginA, "qr") }()
	select {
	case <-stepSent:
	case <-time.After(5 * time.Second):
		t.Fatal("the first login step never arrived")
	}
	_ = fp.proc.Kill() // dies before the login_start reply
	if err := recvErr(t, started); err != nil {
		t.Fatalf("LoginStart after the request was written = %v, want nil", err)
	}
	waitFor(t, "the exit notice", func() bool { return failedWith(sink.snapshot(), testLoginA, exitedCode) })
	failures := 0
	for _, s := range sink.snapshot() {
		if _, ok := s.step.(network.Failed); ok && s.loginID == testLoginA {
			failures++
		}
	}
	if failures != 1 {
		t.Fatalf("terminal steps for the login = %d, want exactly 1", failures)
	}
}

// A refused login_start (an error reply) forgets the login, so the exit reports nothing for it.
func TestLoginStartRefusedIsForgotten(t *testing.T) {
	fp := newFakePlugin(t, testDescriptor("fake"), map[string]handler{
		wire.MLoginStart: func(context.Context, *wire.Conn, json.RawMessage) (any, error) {
			return nil, wire.ErrUnknownMethod
		},
	})
	sink := &recordSink{}
	h := startedSink(t, fp, &recordStore{}, sink)
	if err := h.n.LoginStart(context.Background(), testLoginA, "qr"); err == nil {
		t.Fatal("a refused login_start must return the error")
	}
	_ = fp.proc.Kill()
	waitFor(t, "the process to end", func() bool { return !h.n.Active() })
	if len(sink.snapshot()) != 0 {
		t.Fatalf("exit reported %d steps for a refused login", len(sink.snapshot()))
	}
}

// While stop is in flight, the plugin may delete the pending database of a login the session left
// open. Any other callback is refused.
func TestStopDeletesPendingForOpenLogin(t *testing.T) {
	deleted := make(chan error, 1)
	otherDeleted := make(chan error, 1)
	fp := newFakePlugin(t, testDescriptor("fake"), map[string]handler{
		wire.MLoginStart: noReply,
		wire.MStop: func(ctx context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
			deleted <- pc.Call(ctx, wire.MStoreDeletePending, wire.DeletePendingRequest{Network: "fake", LoginID: testLoginA}, nil)
			otherDeleted <- pc.Call(ctx, wire.MStoreDeletePending, wire.DeletePendingRequest{Network: "fake", LoginID: testLoginB}, nil)
			return nil, nil
		},
	})
	store := &recordStore{}
	h := startedSink(t, fp, store, &recordSink{})
	ctx := context.Background()
	if err := h.n.LoginStart(ctx, testLoginA, "qr"); err != nil {
		t.Fatalf("LoginStart: %v", err)
	}
	if err := h.n.Stop(ctx); err != nil {
		t.Fatalf("Stop: %v", err)
	}
	if err := recvErr(t, deleted); err != nil {
		t.Fatalf("pending delete of an open login during stop = %v, want nil", err)
	}
	if err := recvErr(t, otherDeleted); !errors.Is(err, network.ErrSessionClosed) {
		t.Fatalf("pending delete of another login during stop = %v, want ErrSessionClosed", err)
	}
	if got, want := store.list(), []string{"delete_pending " + testLoginA}; !slices.Equal(got, want) {
		t.Fatalf("store calls = %v, want %v", got, want)
	}
}

// A close that arrives while a replacement's start holds a lease reaches the replacement.
func TestCloseReachesReplacementHeldInStart(t *testing.T) {
	desc := testDescriptor("fake")
	ctx := context.Background()
	idle := newFakePlugin(t, desc, nil)
	n, err := New(ctx, idle.proc, testOptions())
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	n.Detach()
	_ = idle.proc.Kill() // the supervisor ends the detached idle process
	store := &keyedStore{path: "/var/lib/peppy/accounts/acc-1.db"}
	if err := n.Start(ctx, &recordSink{}, store); err != nil {
		t.Fatalf("Start: %v", err)
	}

	leased := make(chan struct{}, 1)
	closed := make(chan struct{}, 1)
	release := make(chan struct{})
	t.Cleanup(func() { close(release) })
	fp := newFakePlugin(t, desc, map[string]handler{
		wire.MStart: func(ctx context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
			var reply wire.LeaseReply
			if err := pc.Call(ctx, wire.MStoreLeaseAccount, wire.LeaseAccountRequest{Network: "fake", AccountID: "acc-1"}, &reply); err != nil {
				return nil, err
			}
			leased <- struct{}{}
			<-release
			return nil, nil
		},
		wire.MStoreClose: func(context.Context, *wire.Conn, json.RawMessage) (any, error) {
			closed <- struct{}{}
			return nil, nil
		},
	})
	attachErr := make(chan error, 1)
	go func() { attachErr <- n.Attach(ctx, fp.proc) }()
	select {
	case <-leased:
	case <-time.After(5 * time.Second):
		t.Fatal("the replacement never took its lease")
	}
	if err := n.CloseDatabase(ctx, wire.StoreKindAccount, "acc-1"); err != nil {
		t.Fatalf("CloseDatabase: %v", err)
	}
	select {
	case <-closed:
	default:
		t.Fatal("the close did not reach the replacement held in start")
	}
	release <- struct{}{}
	if err := recvErr(t, attachErr); err != nil {
		t.Fatalf("Attach: %v", err)
	}
}

// A sink blocked on its context is released when the fetch's idle deadline expires, and the
// process is retired.
func TestIdleExpiryCancelsBlockedSink(t *testing.T) {
	setDeadline(t, &fetchIdleDeadline, 100*time.Millisecond)
	entered := make(chan struct{}, 1)
	gate := make(chan struct{})
	t.Cleanup(func() { close(gate) })
	h := started(t, map[string]handler{
		wire.MFetchMedia: func(_ context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
			go func() {
				_ = pc.Call(context.Background(), wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: []byte("a")}, nil)
			}()
			<-entered
			return nil, nil
		},
	}, &recordStore{})
	err := h.n.FetchMedia(context.Background(), mediaRequest(), &recordMedia{entered: entered, gate: gate})
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("FetchMedia = %v, want DeadlineExceeded", err)
	}
	if h.fp.proc.kills.Load() == 0 {
		t.Fatal("the blocked plugin was not killed")
	}
}

// A zero-byte chunk is refused as invalid, and the fetch fails even though the reply succeeds.
func TestZeroByteChunkIsInvalidAndLatched(t *testing.T) {
	errs := make(chan error, 1)
	h := started(t, map[string]handler{
		wire.MFetchMedia: func(ctx context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
			errs <- pc.Call(ctx, wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: []byte{}}, nil)
			return nil, nil
		},
	}, &recordStore{})
	sink := &recordMedia{}
	if err := h.n.FetchMedia(context.Background(), mediaRequest(), sink); !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("FetchMedia = %v, want ErrInvalid", err)
	}
	if err := recvErr(t, errs); !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("zero-byte chunk = %v, want ErrInvalid", err)
	}
	if got := len(sink.snapshot()); got != 0 {
		t.Fatalf("sink received %d chunks, want none", got)
	}
}

// A chunk that fails validation after its fetch is known is latched. A later success reply does not
// turn the truncated fetch into a success.
func TestOversizedChunkLatchedDespiteSuccessReply(t *testing.T) {
	opened := make(chan struct{}, 1)
	finish := make(chan struct{})
	h := started(t, map[string]handler{
		wire.MFetchMedia: func(context.Context, *wire.Conn, json.RawMessage) (any, error) {
			opened <- struct{}{}
			<-finish
			return nil, nil
		},
	}, &recordStore{})
	fetchErr := make(chan error, 1)
	go func() { fetchErr <- h.n.FetchMedia(context.Background(), mediaRequest(), &recordMedia{}) }()
	select {
	case <-opened:
	case <-time.After(5 * time.Second):
		t.Fatal("fetch_media never reached the plugin")
	}
	// The plugin's own encoder refuses an oversized chunk, so the frame is written raw.
	data := base64.StdEncoding.EncodeToString(make([]byte, wire.MaxChunk+1))
	body := fmt.Sprintf(`{"call":%q,"data":%q}`, testFetchID, data)
	if _, err := h.fp.proc.plug.Write(rawFrame(fmt.Sprintf("%q", wire.MMediaChunk), body)); err != nil {
		t.Fatalf("raw write: %v", err)
	}
	waitFor(t, "the oversized chunk to be latched", func() bool {
		h.n.mu.Lock()
		defer h.n.mu.Unlock()
		for _, f := range h.n.fetches {
			return f.err != nil
		}
		return false
	})
	close(finish)
	if err := recvErr(t, fetchErr); !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("FetchMedia after an oversized chunk = %v, want ErrInvalid", err)
	}
}

// rawFrame builds one wire frame: a 4-byte big-endian length, then the envelope.
func rawFrame(method, body string) []byte {
	env := fmt.Sprintf(`{"v":1,"id":"3f2b8c1e-4d5a-4b6c-8d7e-9f0a1b2c3d4e","m":%s,"b":%s}`, method, body)
	out := make([]byte, 4, 4+len(env))
	binary.BigEndian.PutUint32(out, uint32(len(env)))
	return append(out, env...)
}

// A fetch that trickles chunks forever is still bounded by its overall limit, even though each
// chunk resets the idle deadline.
func TestOverallLimitCutsTrickle(t *testing.T) {
	setDeadline(t, &fetchIdleDeadline, 500*time.Millisecond)
	setDeadline(t, &fetchLimit, 300*time.Millisecond)
	h := started(t, map[string]handler{
		wire.MFetchMedia: func(ctx context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
			for {
				if err := pc.Call(ctx, wire.MMediaChunk, wire.MediaChunk{Call: testFetchID, Data: []byte("x")}, nil); err != nil {
					return nil, nil
				}
				time.Sleep(20 * time.Millisecond)
			}
		},
	}, &recordStore{})
	err := h.n.FetchMedia(context.Background(), mediaRequest(), &recordMedia{})
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("FetchMedia = %v, want DeadlineExceeded from the overall limit", err)
	}
	if h.fp.proc.kills.Load() == 0 {
		t.Fatal("the trickling plugin was not killed")
	}
}

func TestCloseDuringReplacementInitDoesNotWait(t *testing.T) {
	desc := testDescriptor("fake")
	idle := newFakePlugin(t, desc, nil)
	n, err := New(context.Background(), idle.proc, testOptions())
	if err != nil {
		t.Fatal(err)
	}
	n.Detach()
	if err := n.Start(context.Background(), &recordSink{}, &recordStore{}); err != nil {
		t.Fatal(err)
	}
	entered := make(chan struct{})
	release := make(chan struct{})
	fp := newFakePlugin(t, desc, map[string]handler{
		wire.MInit: func(ctx context.Context, _ *wire.Conn, _ json.RawMessage) (any, error) {
			close(entered)
			select {
			case <-release:
				return wire.InitReply{API: wire.Version, Descriptor: wire.DescriptorToWire(desc)}, nil
			case <-ctx.Done():
				return nil, ctx.Err()
			}
		},
	})
	done := make(chan error, 1)
	go func() { done <- n.Attach(context.Background(), fp.proc) }()
	<-entered
	begin := time.Now()
	if err := n.CloseDatabase(context.Background(), wire.StoreKindAccount, "acc-1"); err != nil {
		t.Fatal(err)
	}
	if time.Since(begin) > time.Second {
		t.Fatal("close waited for a candidate still in init")
	}
	close(release)
	if err := recvErr(t, done); err != nil {
		t.Fatal(err)
	}
	if !n.Active() {
		t.Fatal("replacement should remain healthy")
	}
}

func TestStartConnectionLossIsNotRefusal(t *testing.T) {
	fp := newFakePlugin(t, testDescriptor("fake"), map[string]handler{
		wire.MStart: func(_ context.Context, pc *wire.Conn, _ json.RawMessage) (any, error) {
			_ = pc.Close()
			return nil, nil
		},
	})
	n, err := New(context.Background(), fp.proc, testOptions())
	if err != nil {
		t.Fatal(err)
	}
	if err := n.Start(context.Background(), &recordSink{}, &recordStore{}); errors.Is(err, ErrStartRefused) {
		t.Fatalf("connection loss classified as refusal: %v", err)
	}
}
