package server

import (
	"bytes"
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"slices"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

const testNetwork = "fake"

// storeKeyB64 is a valid 32-byte store key in base64.
var storeKeyB64 = base64.StdEncoding.EncodeToString(make([]byte, 32))

// fakeHost implements store.HostDB in memory. It can be shared by several server instances to
// model a restart.
type fakeHost struct {
	mu           sync.Mutex
	full         bool
	nextSeq      uint64
	events       []store.StoredEvent
	seen         map[string]bool
	inflight     map[string]bool
	results      map[string]protocol.SendResult
	sendAccounts map[string]string
	purged       []string
	closed       bool
	// purgedClosed records a purge that ran after Close.
	purgedClosed bool
}

func newFakeHost() *fakeHost {
	return &fakeHost{
		nextSeq:      1,
		seen:         map[string]bool{},
		inflight:     map[string]bool{},
		results:      map[string]protocol.SendResult{},
		sendAccounts: map[string]string{},
	}
}

func (h *fakeHost) setFull(full bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.full = full
}

func (h *fakeHost) AppendEvent(_ context.Context, ev protocol.Event) (uint64, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.full {
		return 0, store.ErrFull
	}
	seq := h.nextSeq
	h.nextSeq++
	ev.Seq = protocol.DecimalU64(seq)
	h.events = append(h.events, store.StoredEvent{Seq: seq, Body: ev})
	return seq, nil
}

func (h *fakeHost) Pending(_ context.Context, after uint64, limit int) ([]store.StoredEvent, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	var out []store.StoredEvent
	for _, event := range h.events {
		if event.Seq > after && len(out) < limit {
			out = append(out, event)
		}
	}
	return out, nil
}

// AckThrough mirrors the store: it deletes events up to seq and refuses a seq never appended.
func (h *fakeHost) AckThrough(_ context.Context, seq uint64) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	if seq >= h.nextSeq {
		return store.ErrAckAhead
	}
	kept := h.events[:0]
	for _, event := range h.events {
		if event.Seq > seq {
			kept = append(kept, event)
		}
	}
	h.events = kept
	return nil
}

// pendingSeqs lists the stored, unacknowledged event sequence numbers.
func (h *fakeHost) pendingSeqs() []uint64 {
	h.mu.Lock()
	defer h.mu.Unlock()
	var seqs []uint64
	for _, event := range h.events {
		seqs = append(seqs, event.Seq)
	}
	return seqs
}

func (h *fakeHost) BeginSend(_ context.Context, requestID, network, accountID string) (bool, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.seen[requestID] {
		return false, nil
	}
	h.seen[requestID] = true
	h.inflight[requestID] = true
	h.sendAccounts[requestID] = network + "\x00" + accountID
	return true, nil
}

func (h *fakeHost) FinishSend(_ context.Context, requestID string, result protocol.SendResult) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	if !h.seen[requestID] {
		return store.ErrUnknownSend
	}
	delete(h.inflight, requestID)
	h.results[requestID] = result
	return nil
}

// PurgeAccount records the purge so logout tests can check it ran.
func (h *fakeHost) PurgeAccount(_ context.Context, network, accountID string) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.purged = append(h.purged, network+"/"+accountID)
	kept := h.events[:0]
	for _, event := range h.events {
		if event.Body.Network != network || event.Body.AccountID != accountID {
			kept = append(kept, event)
		}
	}
	h.events = kept
	for id, account := range h.sendAccounts {
		if account == network+"\x00"+accountID {
			delete(h.inflight, id)
			delete(h.results, id)
			delete(h.sendAccounts, id)
		}
	}
	if h.closed {
		h.purgedClosed = true
	}
	return nil
}

func (h *fakeHost) purgedCount() int {
	h.mu.Lock()
	defer h.mu.Unlock()
	return len(h.purged)
}

func (h *fakeHost) InFlightSends(context.Context) ([]string, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	var ids []string
	for id := range h.inflight {
		ids = append(ids, id)
	}
	return ids, nil
}

// MaxSeq returns the highest sequence issued, 0 when none was.
func (h *fakeHost) MaxSeq(context.Context) (uint64, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.nextSeq - 1, nil
}

func (h *fakeHost) Close() error {
	h.markClosed()
	return nil
}

func (h *fakeHost) markClosed() {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.closed = true
}

func (h *fakeHost) isClosed() bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.closed
}

// purgedAfterClose reports a purge that reached the host after it was closed.
func (h *fakeHost) purgedAfterClose() bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.purgedClosed
}

// fakeAccounts implements network.AccountStore and records deletions.
type fakeAccounts struct {
	mu      sync.Mutex
	deleted []string
}

func (a *fakeAccounts) OpenAccount(context.Context, string, string) (*sql.DB, error) {
	return nil, errors.New("not used")
}

func (a *fakeAccounts) OpenPending(context.Context, string, string) (*sql.DB, error) {
	return nil, errors.New("not used")
}

func (a *fakeAccounts) PromotePending(context.Context, string, string, string) error { return nil }

func (a *fakeAccounts) DeleteAccount(_ context.Context, module, accountID string) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.deleted = append(a.deleted, module+"/"+accountID)
	return nil
}

func (a *fakeAccounts) DeletePending(context.Context, string, string) error { return nil }

func (a *fakeAccounts) deletedCount() int {
	a.mu.Lock()
	defer a.mu.Unlock()
	return len(a.deleted)
}

// fakeModule implements network.Network with test hooks.
type fakeModule struct {
	id    string
	sinks chan network.EventSink

	mu        sync.Mutex
	sink      network.EventSink
	onLogin   func(ctx context.Context, loginID string, sink network.EventSink) error
	onInput   func(ctx context.Context, loginID string, fields map[string]string) error
	onLogout  func(ctx context.Context, accountID string) error
	onSend    func(ctx context.Context, req network.SendRequest) network.SendResult
	onMedia   func(ctx context.Context, req network.MediaRequest, sink network.MediaSink) error
	sendCalls int
	pauses    int
	resumes   int
	logouts   []string
}

func newFakeModule() *fakeModule {
	return newNamedModule(testNetwork)
}

// newNamedModule returns a fake that registers under id, so a test can run two networks.
func newNamedModule(id string) *fakeModule {
	return &fakeModule{id: id, sinks: make(chan network.EventSink, 16)}
}

func (m *fakeModule) Descriptor() network.NetworkDescriptor {
	return network.NetworkDescriptor{
		ID:            m.id,
		Name:          "Fake",
		SendSupported: true,
		LoginFlows: []network.LoginFlow{
			{ID: "qr_login", Label: "QR code", Kind: network.LoginFlowQR},
		},
	}
}

func (m *fakeModule) Start(_ context.Context, sink network.EventSink, _ network.AccountStore) error {
	m.mu.Lock()
	m.sink = sink
	m.mu.Unlock()
	select {
	case m.sinks <- sink:
	default:
	}
	return nil
}

func (m *fakeModule) LoginStart(ctx context.Context, loginID, _ string) error {
	m.mu.Lock()
	sink, onLogin := m.sink, m.onLogin
	m.mu.Unlock()
	if onLogin == nil {
		return nil
	}
	return onLogin(ctx, loginID, sink)
}

func (m *fakeModule) LoginInput(ctx context.Context, loginID string, fields map[string]string) error {
	m.mu.Lock()
	onInput := m.onInput
	m.mu.Unlock()
	if onInput == nil {
		return nil
	}
	return onInput(ctx, loginID, fields)
}

func (m *fakeModule) LoginCancel(context.Context, string) error { return nil }

func (m *fakeModule) Send(ctx context.Context, req network.SendRequest) network.SendResult {
	m.mu.Lock()
	m.sendCalls++
	onSend := m.onSend
	m.mu.Unlock()
	if onSend != nil {
		return onSend(ctx, req)
	}
	return network.SendResult{RequestID: req.RequestID, Outcome: network.SendSent, RemoteID: "remote-1"}
}

func (m *fakeModule) FetchMedia(ctx context.Context, req network.MediaRequest, sink network.MediaSink) error {
	m.mu.Lock()
	onMedia := m.onMedia
	m.mu.Unlock()
	if onMedia == nil {
		return errors.New("no media")
	}
	return onMedia(ctx, req, sink)
}

func (m *fakeModule) Logout(ctx context.Context, accountID string) error {
	m.mu.Lock()
	m.logouts = append(m.logouts, accountID)
	onLogout := m.onLogout
	m.mu.Unlock()
	if onLogout == nil {
		return nil
	}
	return onLogout(ctx, accountID)
}

func (m *fakeModule) Pause(context.Context) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.pauses++
	return nil
}

func (m *fakeModule) Resume(context.Context) error {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.resumes++
	return nil
}
func (m *fakeModule) Stop(context.Context) error { return nil }

func (m *fakeModule) sendCallCount() int {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.sendCalls
}

func (m *fakeModule) pauseCount() int {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.pauses
}

func (m *fakeModule) resumeCount() int {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.resumes
}

func (m *fakeModule) logoutCount() int {
	m.mu.Lock()
	defer m.mu.Unlock()
	return len(m.logouts)
}

func (m *fakeModule) setHooks(onLogin func(context.Context, string, network.EventSink) error,
	onSend func(context.Context, network.SendRequest) network.SendResult,
	onMedia func(context.Context, network.MediaRequest, network.MediaSink) error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.onLogin = onLogin
	m.onSend = onSend
	m.onMedia = onMedia
}

// setLimitHooks sets the login input and logout hooks.
func (m *fakeModule) setLimitHooks(
	onInput func(context.Context, string, map[string]string) error,
	onLogout func(context.Context, string) error,
) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.onInput = onInput
	m.onLogout = onLogout
}

// rig is a socket directory and a separate runtime directory for the token, with one bridge host
// and its fakes. The layout matches the deployment: the bridge and runtime directories differ.
type rig struct {
	dir      string
	tokenDir string
	socket   string
	host     *fakeHost
	accounts *fakeAccounts
	module   *fakeModule
}

func newRig(t *testing.T) *rig {
	t.Helper()
	dir := makeTestDir(t)
	tokenDir := makeTestDir(t)
	return &rig{
		dir:      dir,
		tokenDir: tokenDir,
		socket:   filepath.Join(dir, "bridge.sock"),
		host:     newFakeHost(),
		accounts: &fakeAccounts{},
		module:   newFakeModule(),
	}
}

func makeTestDir(t *testing.T) string {
	t.Helper()
	dir, err := os.MkdirTemp("/tmp", "pbridge")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	if err := os.Chmod(dir, socketDirMode); err != nil {
		t.Fatal(err)
	}
	return dir
}

func (r *rig) config(peerUID uint32) Config {
	return Config{
		SocketPath:    r.socket,
		TokenDir:      r.tokenDir,
		PeerUID:       peerUID,
		BridgeVersion: "test",
		Networks:      []Network{r.module},
		OpenStores: func(key []byte) (Stores, error) {
			zero(key)
			return Stores{Host: r.host, Accounts: r.accounts}, nil
		},
	}
}

// start serves the rig until the test ends.
func (r *rig) start(t *testing.T, peerUID uint32) {
	t.Helper()
	srv, err := New(r.config(peerUID))
	if err != nil {
		t.Fatal(err)
	}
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

func (r *rig) tokenPath() string {
	return filepath.Join(r.tokenDir, bootTokenName)
}

// writeToken creates the boot token file the way the worker does: exclusive, mode 0440. Rust
// unlinks the previous file after each attempt, so this removes any leftover first.
func (r *rig) writeToken(t *testing.T, token string) {
	t.Helper()
	if err := os.Remove(r.tokenPath()); err != nil && !errors.Is(err, os.ErrNotExist) {
		t.Fatal(err)
	}
	file, err := os.OpenFile(r.tokenPath(), os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o440)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := file.WriteString(token); err != nil {
		t.Fatal(err)
	}
	if err := file.Close(); err != nil {
		t.Fatal(err)
	}
}

func newToken(t *testing.T) string {
	t.Helper()
	raw := make([]byte, 32)
	if _, err := rand.Read(raw); err != nil {
		t.Fatal(err)
	}
	return base64.StdEncoding.EncodeToString(raw)
}

func newID() protocol.WireUUID {
	return protocol.NewWireUUID(uuid.New())
}

// wire is a test client speaking the frame protocol.
type wire struct {
	t    *testing.T
	conn *net.UnixConn
}

func (r *rig) dial(t *testing.T) *wire {
	t.Helper()
	conn, err := net.DialUnix("unix", nil, &net.UnixAddr{Name: r.socket, Net: "unix"})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	return &wire{t: t, conn: conn}
}

func (w *wire) send(frame protocol.Frame) {
	w.t.Helper()
	_ = w.conn.SetWriteDeadline(time.Now().Add(5 * time.Second))
	if err := protocol.WriteFrame(w.conn, frame); err != nil {
		w.t.Fatalf("write frame: %v", err)
	}
}

func (w *wire) sendRaw(body []byte) {
	w.t.Helper()
	header := make([]byte, 4)
	binary.BigEndian.PutUint32(header, uint32(len(body)))
	if _, err := w.conn.Write(append(header, body...)); err != nil {
		w.t.Fatalf("write raw: %v", err)
	}
}

func (w *wire) next() protocol.Frame {
	w.t.Helper()
	_ = w.conn.SetReadDeadline(time.Now().Add(5 * time.Second))
	frame, err := protocol.ReadFrame(w.conn)
	if err != nil {
		w.t.Fatalf("read frame: %v", err)
	}
	return frame
}

// hello performs the handshake and returns hello_ok.
func (w *wire) hello(token string, acked *protocol.DecimalU64) protocol.HelloOk {
	w.t.Helper()
	w.send(protocol.Frame{ID: newID(), Body: protocol.Hello{Token: token, StoreKey: storeKeyB64, AckedThrough: acked}})
	frame := w.next()
	ok, isOK := frame.Body.(protocol.HelloOk)
	if !isOK {
		w.t.Fatalf("expected hello_ok, got %T", frame.Body)
	}
	return ok
}

// expectClosed checks that the server closed the connection without sending anything.
func expectClosed(t *testing.T, conn net.Conn) {
	t.Helper()
	if err := conn.SetReadDeadline(time.Now().Add(5 * time.Second)); err != nil {
		t.Fatalf("set read deadline: %v", err)
	}
	// A reset is also a close; what matters is that no bytes arrived.
	data, err := io.ReadAll(conn)
	if len(data) != 0 {
		t.Fatalf("server sent %d bytes to a refused peer", len(data))
	}
	if err != nil && !errors.Is(err, syscall.ECONNRESET) {
		t.Fatalf("read waiting for connection close: %v", err)
	}
}

func waitFor(t *testing.T, what string, condition func() bool) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for !condition() {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(5 * time.Millisecond)
	}
}

func awaitSink(t *testing.T, module *fakeModule) network.EventSink {
	t.Helper()
	select {
	case sink := <-module.sinks:
		return sink
	case <-time.After(5 * time.Second):
		t.Fatal("network was not started")
		return nil
	}
}

func TestWrongPeerUIDReceivesNoBytes(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid())+1)
	rig.writeToken(t, newToken(t))
	conn, err := net.DialUnix("unix", nil, &net.UnixAddr{Name: rig.socket, Net: "unix"})
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	// The server may close before this write lands, so its error is not checked.
	_ = protocol.WriteFrame(conn, protocol.Frame{ID: newID(), Body: protocol.Hello{Token: newToken(t), StoreKey: storeKeyB64}})
	expectClosed(t, conn)
	if _, err := os.Stat(rig.tokenPath()); err != nil {
		t.Fatal("a refused peer must not consume the boot token")
	}
}

// A wrong token is refused. Go never unlinks the file, so the file stays for Rust to remove; but
// Go has read it, so the same file is refused on any later attempt.
func TestWrongTokenIsRefusedAndNeverUnlinked(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	real := newToken(t)
	rig.writeToken(t, real)
	conn := rig.dial(t)
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Hello{Token: newToken(t), StoreKey: storeKeyB64}})
	expectClosed(t, conn.conn)
	if _, err := os.Stat(rig.tokenPath()); err != nil {
		t.Fatal("Go must not unlink the boot token")
	}
	retry := rig.dial(t)
	retry.send(protocol.Frame{ID: newID(), Body: protocol.Hello{Token: real, StoreKey: storeKeyB64}})
	expectClosed(t, retry.conn)
}

func TestHardlinkedTokenIsRefused(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	if err := os.Link(rig.tokenPath(), filepath.Join(rig.tokenDir, "copy")); err != nil {
		t.Skipf("hard links unavailable: %v", err)
	}
	conn := rig.dial(t)
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Hello{Token: token, StoreKey: storeKeyB64}})
	expectClosed(t, conn.conn)
}

func TestWrongOwnerTokenIsRefused(t *testing.T) {
	// Only the peer UID may own the token. The socket peer is this process, so the owner check is
	// exercised directly with a different expected UID.
	rig := newRig(t)
	token := newToken(t)
	rig.writeToken(t, token)
	if _, err := readBootToken(rig.tokenDir, uint32(os.Geteuid())+1); !errors.Is(err, errTokenRefused) {
		t.Fatalf("a token owned by another UID must be refused, got %v", err)
	}
	if _, err := os.Stat(rig.tokenPath()); err != nil {
		t.Fatal("a refused token file must not be unlinked by Go")
	}
}

func TestSymlinkedTokenDirIsRefused(t *testing.T) {
	rig := newRig(t)
	link := filepath.Join(rig.dir, "tokens-link")
	if err := os.Symlink(rig.tokenDir, link); err != nil {
		t.Fatal(err)
	}
	cfg := rig.config(uint32(os.Geteuid()))
	cfg.TokenDir = link
	if _, err := New(cfg); err == nil {
		t.Fatal("a symlinked token directory must be refused")
	}
}

func TestDigestSetForgetsOldest(t *testing.T) {
	set := newDigestSet(2)
	a, b, c := [32]byte{1}, [32]byte{2}, [32]byte{3}
	if !set.add(a) || !set.add(b) {
		t.Fatal("fresh digests must be accepted")
	}
	if set.add(b) {
		t.Fatal("a remembered digest must be refused")
	}
	set.add(c)
	if !set.add(a) {
		t.Fatal("the oldest digest must be forgotten at the limit")
	}
}

func TestReplayedTokenIsRefused(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)

	first := rig.dial(t)
	first.hello(token, nil)
	_ = first.conn.Close()

	second := rig.dial(t)
	second.send(protocol.Frame{ID: newID(), Body: protocol.Hello{Token: token, StoreKey: storeKeyB64}})
	expectClosed(t, second.conn)
}

func TestSymlinkedTokenIsRefusedAndTargetKept(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	target := filepath.Join(rig.dir, "real-token")
	if err := os.WriteFile(target, []byte(token), 0o440); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(target, rig.tokenPath()); err != nil {
		t.Fatal(err)
	}
	conn := rig.dial(t)
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Hello{Token: token, StoreKey: storeKeyB64}})
	expectClosed(t, conn.conn)
	if _, err := os.Stat(target); err != nil {
		t.Fatal("the symlink target must not be removed")
	}
}

func TestSymlinkedSocketDirIsRefused(t *testing.T) {
	rig := newRig(t)
	link := filepath.Join(rig.dir, "link")
	if err := os.Symlink(rig.dir, link); err != nil {
		t.Fatal(err)
	}
	cfg := rig.config(uint32(os.Geteuid()))
	cfg.SocketPath = filepath.Join(link, "bridge.sock")
	if _, err := New(cfg); err == nil {
		t.Fatal("a symlinked socket directory must be refused")
	}
}

func TestSocketDirMustBeMode0750(t *testing.T) {
	rig := newRig(t)
	if err := os.Chmod(rig.dir, 0o700); err != nil {
		t.Fatal(err)
	}
	if _, err := New(rig.config(uint32(os.Geteuid()))); err == nil {
		t.Fatal("a socket directory with mode other than 0750 must be refused")
	}
}

func TestHelloTimeoutClosesConnection(t *testing.T) {
	previous := helloTimeout
	helloTimeout = 200 * time.Millisecond
	t.Cleanup(func() { helloTimeout = previous })
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	conn := rig.dial(t)
	started := time.Now()
	expectClosed(t, conn.conn)
	if elapsed := time.Since(started); elapsed > 3*time.Second {
		t.Fatalf("hello deadline took %v", elapsed)
	}
}

func TestMalformedFrameClosesConnection(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	conn.sendRaw([]byte(`{bad json`))
	expectClosed(t, conn.conn)
}

func TestNonHelloFirstFrameClosesConnection(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	conn := rig.dial(t)
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Pause{}})
	expectClosed(t, conn.conn)
}

func TestUnknownTypeGetsUnsupported(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	id := uuid.New().String()
	conn.sendRaw([]byte(fmt.Sprintf(`{"v":1,"id":%q,"type":"bogus","body":{}}`, id)))
	frame := conn.next()
	reply, ok := frame.Body.(protocol.ErrorBody)
	if !ok || reply.Code != "unsupported" {
		t.Fatalf("expected error unsupported, got %#v", frame.Body)
	}
	if frame.ReplyTo == nil || string(*frame.ReplyTo) != id {
		t.Fatalf("error must reply to the unknown frame id")
	}
}

func TestLoginStepsSequence(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	sink := awaitSink(t, rig.module)

	rig.module.setHooks(func(ctx context.Context, loginID string, _ network.EventSink) error {
		steps := []network.LoginStep{
			network.DisplayQR{Data: "qr-data", ExpiresAt: "2026-12-04T12:00:00Z"},
			network.Wait{},
			network.Complete{AccountID: "acct-1", DisplayName: "Ann"},
		}
		for _, step := range steps {
			if err := sink.LoginStep(ctx, loginID, step); err != nil {
				return err
			}
		}
		return nil
	}, nil, nil)

	loginID := newID()
	conn.send(protocol.Frame{ID: newID(), Body: protocol.LoginStart{LoginID: loginID, Network: testNetwork, Flow: "qr_login"}})
	wantTypes := []string{"display_qr", "wait", "complete"}
	for index, want := range wantTypes {
		frame := conn.next()
		step, ok := frame.Body.(protocol.LoginStepFrame)
		if !ok {
			t.Fatalf("expected login_step, got %T", frame.Body)
		}
		if step.LoginID != loginID || step.StepSeq != uint32(index+1) {
			t.Fatalf("step %d: loginId or stepSeq wrong (stepSeq %d)", index+1, step.StepSeq)
		}
		if got := stepType(step.Step); got != want {
			t.Fatalf("step %d: got %s want %s", index+1, got, want)
		}
	}

	inputID := newID()
	conn.send(protocol.Frame{ID: inputID, Body: protocol.LoginInput{LoginID: loginID, Fields: map[string]string{"code": "1"}}})
	reply := conn.next()
	if errBody, ok := reply.Body.(protocol.ErrorBody); !ok || errBody.Code != "not_found" {
		t.Fatalf("a completed login must be closed, got %#v", reply.Body)
	}
}

func TestLoginCapRefusesThirdLogin(t *testing.T) {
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

	for range protocol.MaxActiveLogins {
		conn.send(protocol.Frame{ID: newID(), Body: protocol.LoginStart{LoginID: newID(), Network: testNetwork, Flow: "qr_login"}})
	}
	third := newID()
	conn.send(protocol.Frame{ID: third, Body: protocol.LoginStart{LoginID: newID(), Network: testNetwork, Flow: "qr_login"}})
	frame := conn.next()
	if errBody, ok := frame.Body.(protocol.ErrorBody); !ok || errBody.Code != "login_limit" {
		t.Fatalf("expected login_limit, got %#v", frame.Body)
	}
	if frame.ReplyTo == nil || *frame.ReplyTo != third {
		t.Fatal("login_limit must reply to the refused login_start")
	}
}

func TestEventRedeliveryAfterReconnect(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)

	first := rig.dial(t)
	first.hello(token, nil)
	sink := awaitSink(t, rig.module)
	for _, accountID := range []string{"acct-1", "acct-2"} {
		event := network.Event{Network: testNetwork, AccountID: accountID, Kind: network.EventMessage, Payload: json.RawMessage(`{"text":"hi"}`)}
		if err := sink.Event(context.Background(), event); err != nil {
			t.Fatal(err)
		}
	}
	firstEvent := first.next()
	if body, ok := firstEvent.Body.(protocol.Event); !ok || body.Seq != 1 {
		t.Fatalf("expected event seq 1, got %#v", firstEvent.Body)
	}
	secondEvent := first.next()
	if body, ok := secondEvent.Body.(protocol.Event); !ok || body.Seq != 2 {
		t.Fatalf("expected event seq 2, got %#v", secondEvent.Body)
	}
	first.send(protocol.Frame{ID: newID(), ReplyTo: &firstEvent.ID, Body: protocol.Ack{Seq: 1}})
	_ = first.conn.Close()

	// Each connection gets its own single-use token.
	reconnectToken := newToken(t)
	rig.writeToken(t, reconnectToken)
	acked := protocol.DecimalU64(1)
	second := rig.dial(t)
	second.hello(reconnectToken, &acked)
	redelivered := second.next()
	if body, ok := redelivered.Body.(protocol.Event); !ok || body.Seq != 2 {
		t.Fatalf("after ackedThrough 1 the first redelivered event must be seq 2, got %#v", redelivered.Body)
	}
}

func TestStoreFullPausesNetwork(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	sink := awaitSink(t, rig.module)

	rig.host.setFull(true)
	event := network.Event{Network: testNetwork, AccountID: "acct-1", Kind: network.EventRead, Payload: json.RawMessage(`{}`)}
	if err := sink.Event(context.Background(), event); !errors.Is(err, ErrStoreFull) {
		t.Fatalf("expected ErrStoreFull, got %v", err)
	}
	waitFor(t, "network pause", func() bool { return rig.module.pauseCount() == 1 })
}

func TestSendInFlightAtCrashIsUnknownAndNeverResent(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	requestID := newID()
	rig.module.setHooks(nil, func(ctx context.Context, _ network.SendRequest) network.SendResult {
		<-ctx.Done()
		return network.SendResult{}
	}, nil)

	first := rig.dial(t)
	first.hello(token, nil)
	awaitSink(t, rig.module)
	first.send(protocol.Frame{ID: newID(), Body: protocol.Send{
		RequestID: requestID, Network: testNetwork, AccountID: "acct-1", ConversationRef: "conv-1", Text: "hello",
	}})
	waitFor(t, "send attempt", func() bool { return rig.module.sendCallCount() == 1 })
	_ = first.conn.Close()

	// The attempt was in flight when the connection dropped. A new connection reports it unknown.
	token2 := newToken(t)
	rig.writeToken(t, token2)
	second := rig.dial(t)
	second.hello(token2, nil)
	report := second.next()
	result, ok := report.Body.(protocol.SendResult)
	if !ok || result.Outcome != "unknown" || result.RequestID != requestID {
		t.Fatalf("expected send_result unknown for the in-flight request, got %#v", report.Body)
	}
	second.send(protocol.Frame{ID: newID(), Body: protocol.Send{
		RequestID: requestID, Network: testNetwork, AccountID: "acct-1", ConversationRef: "conv-1", Text: "hello",
	}})
	again := second.next()
	if result, ok := again.Body.(protocol.SendResult); !ok || result.Outcome != "unknown" {
		t.Fatalf("a repeated request must be unknown, got %#v", again.Body)
	}
	if calls := rig.module.sendCallCount(); calls != 1 {
		t.Fatalf("network Send called %d times; want exactly 1", calls)
	}
}

func TestMediaChunkLimits(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)

	payload := bytes.Repeat([]byte("m"), 1_258_291)
	tail := bytes.Repeat([]byte("t"), 1024)
	rig.module.setHooks(nil, nil, func(ctx context.Context, req network.MediaRequest, sink network.MediaSink) error {
		switch req.MediaRef {
		case "big":
			if err := sink.WriteChunk(ctx, payload); err != nil {
				return err
			}
			return sink.WriteChunk(ctx, tail)
		default:
			return sink.WriteChunk(ctx, make([]byte, 3<<20))
		}
	})

	fetchID := newID()
	conn.send(protocol.Frame{ID: newID(), Body: protocol.MediaFetch{
		FetchID: fetchID, Network: testNetwork, AccountID: "acct-1", MediaRef: "big", MaxBytes: 4 << 20,
	}})
	var received []byte
	var offset uint64
	for {
		frame := conn.next()
		chunk, ok := frame.Body.(protocol.MediaChunk)
		if !ok {
			t.Fatalf("expected media_chunk, got %#v", frame.Body)
		}
		if chunk.Offset != offset {
			t.Fatalf("offset %d, want contiguous %d", chunk.Offset, offset)
		}
		if chunk.Last {
			break
		}
		data, err := base64.StdEncoding.DecodeString(chunk.DataBase64)
		if err != nil {
			t.Fatal(err)
		}
		if len(data) > protocol.MediaChunkMaxBytes {
			t.Fatalf("chunk of %d bytes exceeds 512 KiB", len(data))
		}
		received = append(received, data...)
		offset += uint64(len(data))
	}
	if !bytes.Equal(received, append(slices.Clone(payload), tail...)) {
		t.Fatal("media bytes were not delivered intact")
	}

	huge := newID()
	conn.send(protocol.Frame{ID: newID(), Body: protocol.MediaFetch{
		FetchID: huge, Network: testNetwork, AccountID: "acct-1", MediaRef: "huge", MaxBytes: 2 << 20,
	}})
	frame := conn.next()
	errBody, ok := frame.Body.(protocol.MediaError)
	if !ok || errBody.Code != "too_large" || errBody.FetchID != huge {
		t.Fatalf("expected media_error too_large, got %#v", frame.Body)
	}
}

func TestLogoutErasesAccount(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)

	conn.send(protocol.Frame{ID: newID(), Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	waitFor(t, "logout", func() bool { return rig.module.logoutCount() == 1 && rig.accounts.deletedCount() == 1 })
}

func TestPauseAndResumeReachNetwork(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)

	conn.send(protocol.Frame{ID: newID(), Body: protocol.Pause{}})
	waitFor(t, "pause", func() bool { return rig.module.pauseCount() == 1 })
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Resume{}})
	waitFor(t, "resume", func() bool { return rig.module.resumeCount() == 1 })
}

func stepType(step protocol.LoginStep) string {
	switch value := step.(type) {
	case protocol.DisplayQR:
		return value.Type
	case protocol.Wait:
		return value.Type
	case protocol.Complete:
		return value.Type
	default:
		return fmt.Sprintf("%T", step)
	}
}

func TestBoundedIDSetForgetsOldest(t *testing.T) {
	set := newIDSet(2)
	first, second, third := newID(), newID(), newID()
	if !set.add(first) || !set.add(second) {
		t.Fatal("fresh ids must be accepted")
	}
	if set.add(second) {
		t.Fatal("a remembered id must be reported as seen")
	}
	set.add(third)
	if set.add(third) {
		t.Fatal("the newest id must be remembered")
	}
	if !set.add(first) {
		t.Fatal("the oldest id must be forgotten at the limit")
	}
}
