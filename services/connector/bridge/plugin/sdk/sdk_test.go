package sdk

import (
	"bytes"
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/json"
	"errors"
	"io"
	"net"
	"os"
	"path/filepath"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/networks/fake"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/wire"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

const testTimeout = 10 * time.Second

// spy wraps a network to count sends and stops, to block Start, and to script FetchMedia.
type spy struct {
	*fake.Network

	block   bool                 // Start blocks until its context ends
	started chan context.Context // receives the context Start gets
	fetch   func(ctx context.Context, req network.MediaRequest, sink network.MediaSink) error

	mu    sync.Mutex
	sends int
	stops int
}

func (s *spy) Start(ctx context.Context, sink network.EventSink, store network.AccountStore) error {
	if s.started != nil {
		s.started <- ctx
	}
	if s.block {
		<-ctx.Done()
		return ctx.Err()
	}
	return s.Network.Start(ctx, sink, store)
}

func (s *spy) Send(ctx context.Context, req network.SendRequest) network.SendResult {
	s.mu.Lock()
	s.sends++
	s.mu.Unlock()
	return s.Network.Send(ctx, req)
}

func (s *spy) Stop(ctx context.Context) error {
	s.mu.Lock()
	s.stops++
	s.mu.Unlock()
	return s.Network.Stop(ctx)
}

func (s *spy) FetchMedia(ctx context.Context, req network.MediaRequest, sink network.MediaSink) error {
	if s.fetch != nil {
		return s.fetch(ctx, req, sink)
	}
	return s.Network.FetchMedia(ctx, req, sink)
}

func (s *spy) counts() (sends, stops int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.sends, s.stops
}

// rig is an SDK server on one end of a socketpair and a fake host on the other.
type rig struct {
	conn        *wire.Conn // host end
	srv         *server
	accounts    store.PluginAccounts
	accountsDir string
	runDone     chan struct{}
	runErr      error

	mu          sync.Mutex
	gateAccount string        // one-shot: the next lease for this account waits on gateRelease
	gateEntered chan struct{} // signalled when a gated lease arrives
	gateRelease chan struct{}
	deleteHook  func() // runs in the host's handler before a store_delete_account is served
	methods     []string
	chunks      []wire.MediaChunk
	leases      int
	leasePaths  []string
	promoteOpen int
	promoteSeen bool
}

func newRig(t *testing.T, n network.Network) *rig {
	t.Helper()
	root := t.TempDir()
	accountsDir := filepath.Join(root, "accounts")
	keyring := store.NewKeyring(randomKey(t))
	accounts, err := store.OpenPluginAccounts(accountsDir, t.TempDir(), keyring)
	if err != nil {
		t.Fatalf("open plugin accounts: %v", err)
	}

	hostEnd, sdkEnd := socketPair(t)
	ctx, cancel := context.WithCancel(context.Background())
	r := &rig{accounts: accounts, accountsDir: accountsDir, runDone: make(chan struct{}), srv: newServer(ctx, n)}
	r.conn = wire.NewConn(hostEnd, wire.Options{Handler: r.handle})
	go func() {
		r.runErr = r.srv.run(sdkEnd)
		close(r.runDone)
	}()
	t.Cleanup(func() {
		_ = r.conn.Close()
		<-r.runDone
		cancel()
		_ = accounts.Close()
		_ = keyring.Close()
	})
	return r
}

func randomKey(t *testing.T) []byte {
	t.Helper()
	key := make([]byte, 32)
	if _, err := rand.Read(key); err != nil {
		t.Fatal(err)
	}
	return key
}

// socketPair returns both ends of a connected unix stream socket.
func socketPair(t *testing.T) (net.Conn, net.Conn) {
	t.Helper()
	fds, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM, 0)
	if err != nil {
		t.Fatal(err)
	}
	a := os.NewFile(uintptr(fds[0]), "host")
	b := os.NewFile(uintptr(fds[1]), "plugin")
	ca, err := net.FileConn(a)
	_ = a.Close()
	if err != nil {
		t.Fatal(err)
	}
	cb, err := net.FileConn(b)
	_ = b.Close()
	if err != nil {
		t.Fatal(err)
	}
	return ca, cb
}

// handle is the fake host: it records sink and media calls and serves the store from real files.
func (r *rig) handle(ctx context.Context, method string, body json.RawMessage) (any, error) {
	switch method {
	case wire.MSinkLoginStep, wire.MSinkAccountState, wire.MSinkEvent:
		r.mu.Lock()
		r.methods = append(r.methods, method)
		r.mu.Unlock()
		return nil, nil
	case wire.MMediaChunk:
		var chunk wire.MediaChunk
		if err := json.Unmarshal(body, &chunk); err != nil {
			return nil, err
		}
		r.mu.Lock()
		r.chunks = append(r.chunks, chunk)
		r.mu.Unlock()
		return nil, nil
	case wire.MStoreLeaseAccount:
		var req wire.LeaseAccountRequest
		if err := json.Unmarshal(body, &req); err != nil {
			return nil, err
		}
		r.waitGate(req.AccountID)
		lease, err := r.accounts.LeaseAccount(ctx, req.Network, req.AccountID)
		return r.leaseReply(lease, err)
	case wire.MStoreLeasePending:
		var req wire.LeasePendingRequest
		if err := json.Unmarshal(body, &req); err != nil {
			return nil, err
		}
		lease, err := r.accounts.LeasePending(ctx, req.Network, req.LoginID)
		return r.leaseReply(lease, err)
	case wire.MStorePromotePending:
		var req wire.PromotePendingRequest
		if err := json.Unmarshal(body, &req); err != nil {
			return nil, err
		}
		r.mu.Lock()
		r.promoteOpen, r.promoteSeen = r.srv.openHandles(), true
		r.mu.Unlock()
		return nil, r.accounts.PromotePending(ctx, req.Network, req.LoginID, req.AccountID)
	case wire.MStoreDeleteAccount:
		var req wire.DeleteAccountRequest
		if err := json.Unmarshal(body, &req); err != nil {
			return nil, err
		}
		r.mu.Lock()
		hook := r.deleteHook
		r.mu.Unlock()
		if hook != nil {
			hook()
		}
		return nil, r.accounts.DeleteAccount(ctx, req.Network, req.AccountID)
	case wire.MStoreDeletePending:
		var req wire.DeletePendingRequest
		if err := json.Unmarshal(body, &req); err != nil {
			return nil, err
		}
		return nil, r.accounts.DeletePending(ctx, req.Network, req.LoginID)
	default:
		return nil, wire.ErrUnknownMethod
	}
}

// gateLease makes the next lease for account wait until the returned release channel is closed.
// The returned channel is signalled once that lease has arrived.
func (r *rig) gateLease(account string) (<-chan struct{}, chan struct{}) {
	entered := make(chan struct{}, 1)
	release := make(chan struct{})
	r.mu.Lock()
	r.gateAccount, r.gateEntered, r.gateRelease = account, entered, release
	r.mu.Unlock()
	return entered, release
}

func (r *rig) waitGate(account string) {
	r.mu.Lock()
	gated := r.gateAccount != "" && r.gateAccount == account
	if gated {
		r.gateAccount = ""
	}
	entered, release := r.gateEntered, r.gateRelease
	r.mu.Unlock()
	if gated {
		entered <- struct{}{}
		<-release
	}
}

func (r *rig) leaseReply(lease network.DatabaseLease, err error) (any, error) {
	if err != nil {
		return nil, err
	}
	r.mu.Lock()
	r.leases++
	r.leasePaths = append(r.leasePaths, lease.Path)
	r.mu.Unlock()
	return wire.LeaseReply{Path: lease.Path, Key: lease.Key}, nil
}

// do is one host request to the SDK.
func (r *rig) do(method string, in, out any) error {
	ctx, cancel := context.WithTimeout(context.Background(), testTimeout)
	defer cancel()
	return r.conn.Call(ctx, method, in, out)
}

func (r *rig) initHost(t *testing.T) {
	t.Helper()
	req := wire.InitRequest{API: wire.Version, PluginID: "pro.peppy.fake", Version: "0.1.0", Network: fake.NetworkID, AccountsDir: r.accountsDir}
	var reply wire.InitReply
	if err := r.do(wire.MInit, req, &reply); err != nil {
		t.Fatalf("init: %v", err)
	}
}

func (r *rig) startSession(t *testing.T) {
	t.Helper()
	if err := r.do(wire.MStart, nil, nil); err != nil {
		t.Fatalf("start: %v", err)
	}
}

// login completes a qr sign-in and returns its account id.
func (r *rig) login(t *testing.T) string {
	t.Helper()
	loginID := uuid.NewString()
	if err := r.do(wire.MLoginStart, wire.LoginStartRequest{LoginID: loginID, Flow: "qr"}, nil); err != nil {
		t.Fatalf("login start: %v", err)
	}
	if err := r.do(wire.MLoginInput, wire.LoginInputRequest{LoginID: loginID, Fields: map[string]string{"confirm": "yes"}}, nil); err != nil {
		t.Fatalf("login input: %v", err)
	}
	return "fake-" + loginID
}

func (r *rig) methodCount(method string) int {
	r.mu.Lock()
	defer r.mu.Unlock()
	n := 0
	for _, m := range r.methods {
		if m == method {
			n++
		}
	}
	return n
}

func (r *rig) leaseCount() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.leases
}

// waitRun waits for the SDK's serve loop to return and reports its error.
func (r *rig) waitRun(t *testing.T) error {
	t.Helper()
	select {
	case <-r.runDone:
		return r.runErr
	case <-time.After(testTimeout):
		t.Fatal("ServeConn did not return")
		return nil
	}
}

func recvContext(t *testing.T, ch <-chan context.Context) context.Context {
	t.Helper()
	select {
	case ctx := <-ch:
		return ctx
	case <-time.After(testTimeout):
		t.Fatal("network Start was not reached")
		return nil
	}
}

func expectCode(t *testing.T, err error, code string) {
	t.Helper()
	if err == nil {
		t.Fatalf("want error code %q, got nil", code)
	}
	if got := wire.CodeOf(err); got != code {
		t.Fatalf("error code = %q (%v), want %q", got, err, code)
	}
}

func TestInitReturnsDescriptor(t *testing.T) {
	r := newRig(t, fake.New())
	req := wire.InitRequest{API: wire.Version, PluginID: "pro.peppy.fake", Version: "0.1.0", Network: fake.NetworkID, AccountsDir: r.accountsDir}
	var reply wire.InitReply
	if err := r.do(wire.MInit, req, &reply); err != nil {
		t.Fatalf("init: %v", err)
	}
	if reply.API != wire.Version || reply.Descriptor.ID != fake.NetworkID || len(reply.Descriptor.LoginFlows) != 3 {
		t.Fatalf("reply = %+v", reply)
	}
}

func TestInitWrongNetwork(t *testing.T) {
	r := newRig(t, fake.New())
	req := wire.InitRequest{API: wire.Version, PluginID: "pro.peppy.other", Version: "0.1.0", Network: "other", AccountsDir: r.accountsDir}
	expectCode(t, r.do(wire.MInit, req, nil), wire.CodeWrongNetwork)
}

func TestSecondInitIsInvalid(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	req := wire.InitRequest{API: wire.Version, PluginID: "pro.peppy.fake", Version: "0.1.0", Network: fake.NetworkID, AccountsDir: r.accountsDir}
	expectCode(t, r.do(wire.MInit, req, nil), wire.CodeInvalid)
}

func TestStartBeforeInitIsInvalid(t *testing.T) {
	r := newRig(t, fake.New())
	expectCode(t, r.do(wire.MStart, nil, nil), wire.CodeInvalid)
}

func TestStartOpensIndexThroughLease(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)

	sess := r.srv.current()
	if sess == nil || sess.ctx.Err() != nil {
		t.Fatal("session context is not alive after the start reply")
	}
	if n := r.leaseCount(); n != 1 {
		t.Fatalf("leases after start = %d, want 1 (the index)", n)
	}
	r.mu.Lock()
	path := r.leasePaths[0]
	r.mu.Unlock()
	if !insideDir(r.accountsDir, path) {
		t.Fatalf("leased path %q is outside %q", path, r.accountsDir)
	}
	if _, err := os.Stat(path); err != nil {
		t.Fatalf("host-created database file missing: %v", err)
	}
	if n := sess.store.openCount(); n != 1 {
		t.Fatalf("open handles = %d, want 1", n)
	}
}

func TestLoginEventsReachHostAndSendRoundTrips(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	accountID := r.login(t)

	if n := r.methodCount(wire.MSinkLoginStep); n != 2 {
		t.Fatalf("sink_login_step = %d, want 2 (qr, then complete)", n)
	}
	if n := r.methodCount(wire.MSinkAccountState); n < 1 {
		t.Fatalf("sink_account_state = %d, want >= 1", n)
	}

	var res wire.SendResult
	req := wire.SendRequest{RequestID: protocol.WireUUID(uuid.NewString()), Network: fake.NetworkID, AccountID: accountID, ConversationRef: "conv-1", Text: "hello"}
	if err := r.do(wire.MSend, req, &res); err != nil {
		t.Fatalf("send: %v", err)
	}
	if res.Outcome != string(network.SendSent) || res.RemoteID == nil {
		t.Fatalf("send result = %+v", res)
	}
	if n := r.methodCount(wire.MSinkEvent); n < 1 {
		t.Fatalf("sink_event = %d, want >= 1", n)
	}
}

func TestInvalidSendNeverReachesNetwork(t *testing.T) {
	sp := &spy{Network: fake.New()}
	r := newRig(t, sp)
	r.initHost(t)
	r.startSession(t)

	req := wire.SendRequest{RequestID: protocol.WireUUID(uuid.NewString()), Network: fake.NetworkID, AccountID: "fake-x", ConversationRef: "conv-1", Text: ""}
	var res wire.SendResult
	expectCode(t, r.do(wire.MSend, req, &res), wire.CodeInvalid)
	if sends, _ := sp.counts(); sends != 0 {
		t.Fatalf("network Send called %d times for an invalid body", sends)
	}
}

func TestFetchMediaStreamsFakeObjectAsOneChunk(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	accountID := r.login(t)

	fetchID := uuid.NewString()
	req := protocol.MediaFetch{FetchID: protocol.WireUUID(fetchID), Network: fake.NetworkID, AccountID: accountID, MediaRef: "media-1", MaxBytes: 1 << 20}
	if err := r.do(wire.MFetchMedia, req, nil); err != nil {
		t.Fatalf("fetch_media: %v", err)
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if len(r.chunks) != 1 || r.chunks[0].Call != fetchID || !bytes.HasPrefix(r.chunks[0].Data, []byte("\x89PNG")) {
		t.Fatalf("chunks = %d, want one PNG chunk with call %s", len(r.chunks), fetchID)
	}
}

func TestFetchMediaSplitsInOrderWithFetchID(t *testing.T) {
	sp := &spy{Network: fake.New(), fetch: func(ctx context.Context, _ network.MediaRequest, sink network.MediaSink) error {
		big := make([]byte, 2*wire.MaxChunk+5)
		for i := range big {
			big[i] = byte(i)
		}
		if err := sink.WriteChunk(ctx, big); err != nil {
			return err
		}
		if err := sink.WriteChunk(ctx, nil); err != nil {
			return err
		}
		return sink.WriteChunk(ctx, []byte("tail"))
	}}
	r := newRig(t, sp)
	r.initHost(t)
	r.startSession(t)

	fetchID := uuid.NewString()
	req := protocol.MediaFetch{FetchID: protocol.WireUUID(fetchID), Network: fake.NetworkID, AccountID: "fake-x", MediaRef: "media-1", MaxBytes: 8 << 20}
	if err := r.do(wire.MFetchMedia, req, nil); err != nil {
		t.Fatalf("fetch_media: %v", err)
	}

	r.mu.Lock()
	defer r.mu.Unlock()
	wantLens := []int{wire.MaxChunk, wire.MaxChunk, 5, 4}
	if len(r.chunks) != len(wantLens) {
		t.Fatalf("chunks = %d, want %d", len(r.chunks), len(wantLens))
	}
	var got []byte
	for i, chunk := range r.chunks {
		if chunk.Call != fetchID {
			t.Fatalf("chunk %d call = %q, want %q", i, chunk.Call, fetchID)
		}
		if len(chunk.Data) != wantLens[i] {
			t.Fatalf("chunk %d length = %d, want %d", i, len(chunk.Data), wantLens[i])
		}
		got = append(got, chunk.Data...)
	}
	want := make([]byte, 2*wire.MaxChunk+5)
	for i := range want {
		want[i] = byte(i)
	}
	want = append(want, "tail"...)
	if !bytes.Equal(got, want) {
		t.Fatal("reassembled media differs from the written data")
	}
}

func TestStoreCloseReleasesHandleAndIsIdempotent(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	sess := r.srv.current()

	closeReq := wire.StoreCloseRequest{Kind: wire.StoreKindAccount, Network: fake.NetworkID, ID: "_index"}
	if err := r.do(wire.MStoreClose, closeReq, nil); err != nil {
		t.Fatalf("store_close: %v", err)
	}
	if n := sess.store.openCount(); n != 0 {
		t.Fatalf("open handles after store_close = %d, want 0", n)
	}
	if err := r.do(wire.MStoreClose, closeReq, nil); err != nil {
		t.Fatalf("second store_close: %v", err)
	}

	before := r.leaseCount()
	if _, err := sess.store.OpenAccount(context.Background(), fake.NetworkID, "_index"); err != nil {
		t.Fatalf("OpenAccount after store_close: %v", err)
	}
	if r.leaseCount() != before+1 {
		t.Fatalf("leases = %d, want %d: the next open must lease again", r.leaseCount(), before+1)
	}
	if n := sess.store.openCount(); n != 1 {
		t.Fatalf("open handles = %d, want 1", n)
	}
}

func TestPromoteClosesPendingHandleBeforeHostCall(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	r.login(t)

	r.mu.Lock()
	seen, open := r.promoteSeen, r.promoteOpen
	r.mu.Unlock()
	if !seen {
		t.Fatal("store_promote_pending never reached the host")
	}
	if open != 1 {
		t.Fatalf("open handles at promote = %d, want 1 (the index only)", open)
	}
}

func TestStopClosesHandlesAndRestartIsFresh(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	old := r.srv.current()
	if n := old.store.openCount(); n != 1 {
		t.Fatalf("open handles after start = %d, want 1", n)
	}

	if err := r.do(wire.MStop, nil, nil); err != nil {
		t.Fatalf("stop: %v", err)
	}
	if r.srv.current() != nil {
		t.Fatal("session still active after stop")
	}
	if old.ctx.Err() == nil {
		t.Fatal("session context still alive after stop")
	}
	if n := old.store.openCount(); n != 0 {
		t.Fatalf("open handles after stop = %d, want 0", n)
	}
	if _, err := old.store.OpenAccount(context.Background(), fake.NetworkID, "_index"); !errors.Is(err, network.ErrSessionClosed) {
		t.Fatalf("store call after stop = %v, want ErrSessionClosed", err)
	}
	if err := r.do(wire.MStop, nil, nil); err != nil {
		t.Fatalf("second stop: %v", err)
	}
	expectCode(t, r.do(wire.MLoginStart, wire.LoginStartRequest{LoginID: uuid.NewString(), Flow: "qr"}, nil), wire.CodeSessionClosed)

	r.startSession(t)
	fresh := r.srv.current()
	if fresh == nil || fresh == old {
		t.Fatal("restart did not create a new session")
	}
	if n := fresh.store.openCount(); n != 1 {
		t.Fatalf("open handles after restart = %d, want 1", n)
	}
}

func TestHostCloseEndsServeAndStopsSession(t *testing.T) {
	started := make(chan context.Context, 1)
	sp := &spy{Network: fake.New(), started: started}
	r := newRig(t, sp)
	r.initHost(t)
	r.startSession(t)
	netCtx := recvContext(t, started)
	if netCtx.Err() != nil {
		t.Fatal("session context done before the host closed")
	}

	_ = r.conn.Close()
	if err := r.waitRun(t); err != nil {
		t.Fatalf("ServeConn after host close = %v, want nil", err)
	}
	select {
	case <-netCtx.Done():
	case <-time.After(testTimeout):
		t.Fatal("session context survived the host closing the connection")
	}
	if _, stops := sp.counts(); stops != 1 {
		t.Fatalf("Stop calls = %d, want 1", stops)
	}
}

func TestHostCancelStartCancelsSessionContext(t *testing.T) {
	sp := &spy{Network: fake.New(), block: true, started: make(chan context.Context, 1)}
	r := newRig(t, sp)
	r.initHost(t)

	ctx, cancel := context.WithCancel(context.Background())
	startErr := make(chan error, 1)
	go func() { startErr <- r.conn.Call(ctx, wire.MStart, nil, nil) }()
	netCtx := recvContext(t, sp.started)

	cancel()
	select {
	case err := <-startErr:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("cancelled start returned %v, want context.Canceled", err)
		}
	case <-time.After(testTimeout):
		t.Fatal("cancelled start did not return")
	}
	select {
	case <-netCtx.Done():
	case <-time.After(testTimeout):
		t.Fatal("session context survived the host cancelling start")
	}
}

func TestServeConnReturnsWhenContextEnds(t *testing.T) {
	hostEnd, sdkEnd := socketPair(t)
	defer hostEnd.Close()
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() { done <- ServeConn(ctx, sdkEnd, fake.New()) }()
	cancel()
	select {
	case err := <-done:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("ServeConn after cancel = %v, want context.Canceled", err)
		}
	case <-time.After(testTimeout):
		t.Fatal("ServeConn did not return after its context ended")
	}
	_ = hostEnd.SetReadDeadline(time.Now().Add(testTimeout))
	if _, err := hostEnd.Read(make([]byte, 1)); !errors.Is(err, io.EOF) {
		t.Fatalf("host read after ServeConn returned = %v, want EOF", err)
	}
}

type openResult struct {
	db  *sql.DB
	err error
}

// goOpen runs OpenAccount on a goroutine and reports its result.
func goOpen(sess *session, account string) <-chan openResult {
	out := make(chan openResult, 1)
	go func() {
		db, err := sess.store.OpenAccount(context.Background(), fake.NetworkID, account)
		out <- openResult{db: db, err: err}
	}()
	return out
}

// goDo runs one host request on a goroutine and reports its error.
func goDo(r *rig, method string, in any) <-chan error {
	out := make(chan error, 1)
	go func() { out <- r.do(method, in, nil) }()
	return out
}

func waitSignal(t *testing.T, ch <-chan struct{}) {
	t.Helper()
	select {
	case <-ch:
	case <-time.After(testTimeout):
		t.Fatal("expected signal did not arrive")
	}
}

func recvOpen(t *testing.T, ch <-chan openResult) openResult {
	t.Helper()
	select {
	case res := <-ch:
		return res
	case <-time.After(testTimeout):
		t.Fatal("OpenAccount did not return")
		return openResult{}
	}
}

func recvAck(t *testing.T, ch <-chan error, what string) {
	t.Helper()
	select {
	case err := <-ch:
		if err != nil {
			t.Fatalf("%s: %v", what, err)
		}
	case <-time.After(testTimeout):
		t.Fatalf("%s did not ack", what)
	}
}

func expectNoAck(t *testing.T, ch <-chan error, what string) {
	t.Helper()
	select {
	case err := <-ch:
		t.Fatalf("%s acked too early (err %v)", what, err)
	case <-time.After(100 * time.Millisecond):
	}
}

func accountClose(account string) wire.StoreCloseRequest {
	return wire.StoreCloseRequest{Kind: wire.StoreKindAccount, Network: fake.NetworkID, ID: account}
}

// A store_close during a lease RPC acks at once; the opener is fenced when its lease returns,
// opens nothing, and nothing stays cached.
func TestStoreCloseDuringLeaseFencesOpener(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	sess := r.srv.current()

	entered, release := r.gateLease("late-account")
	opened := goOpen(sess, "late-account")
	waitSignal(t, entered)

	recvAck(t, goDo(r, wire.MStoreClose, accountClose("late-account")), "store_close during lease")
	select {
	case <-opened:
		t.Fatal("opener returned while its lease was still held")
	default:
	}
	close(release)

	res := recvOpen(t, opened)
	if !errors.Is(res.err, network.ErrAccountFenced) || res.db != nil {
		t.Fatalf("opener = (%v, %v), want ErrAccountFenced", res.db, res.err)
	}
	if n := sess.store.openCount(); n != 1 {
		t.Fatalf("cached handles = %d, want 1 (the index only)", n)
	}
	if n := sess.store.liveDatabases(); n != 1 {
		t.Fatalf("live databases = %d, want 1 (the index only)", n)
	}
}

// A store_close while the opener is in OpenDatabase waits for that open, which then closes its own
// database and returns ErrAccountFenced.
func TestStoreCloseDuringLocalOpenWaitsThenFences(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	sess := r.srv.current()

	entered := make(chan struct{}, 1)
	release := make(chan struct{})
	sess.store.beforeOpen = func() {
		entered <- struct{}{}
		<-release
	}
	opened := goOpen(sess, "local-account")
	waitSignal(t, entered)

	closed := goDo(r, wire.MStoreClose, accountClose("local-account"))
	expectNoAck(t, closed, "store_close during a local open")
	close(release)

	recvAck(t, closed, "store_close during a local open")
	res := recvOpen(t, opened)
	if !errors.Is(res.err, network.ErrAccountFenced) || res.db != nil {
		t.Fatalf("opener = (%v, %v), want ErrAccountFenced", res.db, res.err)
	}
	if n := sess.store.liveDatabases(); n != 1 {
		t.Fatalf("live databases after the ack = %d, want 1 (the index only)", n)
	}
}

// Two store_close calls for one open handle both ack only after the database is closed.
func TestConcurrentStoreClosesAckAfterDatabaseCloses(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	sess := r.srv.current()

	if _, err := sess.store.OpenAccount(context.Background(), fake.NetworkID, "held-account"); err != nil {
		t.Fatalf("open: %v", err)
	}
	entered := make(chan struct{}, 1)
	release := make(chan struct{})
	sess.store.beforeClose = func() {
		entered <- struct{}{}
		<-release
	}

	first := goDo(r, wire.MStoreClose, accountClose("held-account"))
	waitSignal(t, entered)
	second := goDo(r, wire.MStoreClose, accountClose("held-account"))
	expectNoAck(t, second, "second store_close")
	close(release)

	recvAck(t, first, "first store_close")
	recvAck(t, second, "second store_close")
	if n := sess.store.liveDatabases(); n != 1 {
		t.Fatalf("live databases at the second ack = %d, want 1 (the index only)", n)
	}
}

// A stop that arrives during a store_close waits for that close before it acks.
func TestStopWaitsForInFlightStoreClose(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	sess := r.srv.current()

	if _, err := sess.store.OpenAccount(context.Background(), fake.NetworkID, "held-account"); err != nil {
		t.Fatalf("open: %v", err)
	}
	entered := make(chan struct{}, 1)
	release := make(chan struct{})
	sess.store.beforeClose = func() {
		entered <- struct{}{}
		<-release
	}

	closed := goDo(r, wire.MStoreClose, accountClose("held-account"))
	waitSignal(t, entered)
	stopped := goDo(r, wire.MStop, nil)
	expectNoAck(t, stopped, "stop during store_close")
	close(release)

	recvAck(t, closed, "store_close")
	recvAck(t, stopped, "stop")
	if n := sess.store.liveDatabases(); n != 0 {
		t.Fatalf("live databases after stop = %d, want 0", n)
	}
}

// store_close and PromotePending race for one pending handle. Both succeed, the handle is closed
// exactly once, and nothing stays cached.
func TestStoreCloseRacesPromotePending(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	sess := r.srv.current()

	for i := 0; i < 20; i++ {
		loginID := uuid.NewString()
		db, err := sess.store.OpenPending(context.Background(), fake.NetworkID, loginID)
		if err != nil {
			t.Fatalf("open pending: %v", err)
		}
		if _, err := db.Exec(`CREATE TABLE account (id TEXT PRIMARY KEY)`); err != nil {
			t.Fatalf("create table: %v", err)
		}

		closeReq := wire.StoreCloseRequest{Kind: wire.StoreKindPending, Network: fake.NetworkID, ID: loginID}
		start := make(chan struct{})
		closed := make(chan error, 1)
		promoted := make(chan error, 1)
		go func() {
			<-start
			closed <- r.do(wire.MStoreClose, closeReq, nil)
		}()
		go func() {
			<-start
			promoted <- sess.store.PromotePending(context.Background(), fake.NetworkID, loginID, "fake-"+loginID)
		}()
		close(start)

		recvAck(t, closed, "store_close racing promote")
		if err := <-promoted; err != nil {
			t.Fatalf("iteration %d: PromotePending: %v", i, err)
		}
		if n := sess.store.openCount(); n != 1 {
			t.Fatalf("iteration %d: cached handles = %d, want 1 (the index only)", i, n)
		}
		if n := sess.store.liveDatabases(); n != 1 {
			t.Fatalf("iteration %d: live databases = %d, want 1", i, n)
		}
	}
}

// A stop during a lease RPC acks without waiting for it; the opener then gets ErrSessionClosed and
// keeps nothing.
func TestStopDuringInFlightOpenFencesOpener(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	sess := r.srv.current()

	entered, release := r.gateLease("stopped-account")
	opened := goOpen(sess, "stopped-account")
	waitSignal(t, entered)

	recvAck(t, goDo(r, wire.MStop, nil), "stop during lease")
	close(release)

	res := recvOpen(t, opened)
	if !errors.Is(res.err, network.ErrSessionClosed) || res.db != nil {
		t.Fatalf("opener = (%v, %v), want ErrSessionClosed", res.db, res.err)
	}
	if n := sess.store.liveDatabases(); n != 0 {
		t.Fatalf("live databases after stop = %d, want 0", n)
	}
}

func (r *rig) setDeleteHook(hook func()) {
	r.mu.Lock()
	r.deleteHook = hook
	r.mu.Unlock()
}

// A stop and a store_close race a gated local close: the store_close acks only once that close has
// finished, and so does the stop.
func TestStopAndStoreCloseWaitForGatedLocalClose(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	sess := r.srv.current()

	if _, err := sess.store.OpenAccount(context.Background(), fake.NetworkID, "held-account"); err != nil {
		t.Fatalf("open: %v", err)
	}
	entered := make(chan struct{}, 1)
	release := make(chan struct{})
	sess.store.beforeClose = func() {
		entered <- struct{}{}
		<-release
	}

	closer := goDo(r, wire.MStoreClose, accountClose("held-account"))
	waitSignal(t, entered)
	stopped := goDo(r, wire.MStop, nil)
	// Teardown is now draining behind the gated close; a second store_close must wait for it.
	secondClose := goDo(r, wire.MStoreClose, accountClose("held-account"))
	expectNoAck(t, secondClose, "store_close during teardown")
	expectNoAck(t, stopped, "stop during store_close")
	close(release)

	recvAck(t, closer, "first store_close")
	recvAck(t, secondClose, "store_close during teardown")
	recvAck(t, stopped, "stop")
	if n := sess.store.liveDatabases(); n != 0 {
		t.Fatalf("live databases after the ack = %d, want 0", n)
	}
}

// An open of a key waits for a destructive host call on that key; no lease reaches the host before
// the call returns.
func TestOpenDuringGatedDeleteAccountWaitsForRPC(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	sess := r.srv.current()

	entered := make(chan struct{}, 1)
	release := make(chan struct{})
	r.setDeleteHook(func() {
		entered <- struct{}{}
		<-release
	})
	deleted := make(chan error, 1)
	go func() { deleted <- sess.store.DeleteAccount(context.Background(), fake.NetworkID, "gone-account") }()
	waitSignal(t, entered)

	leasesBefore := r.leaseCount()
	opened := goOpen(sess, "gone-account")
	select {
	case res := <-opened:
		t.Fatalf("open returned during the delete RPC: (%v, %v)", res.db, res.err)
	case <-time.After(100 * time.Millisecond):
	}
	if n := r.leaseCount(); n != leasesBefore {
		t.Fatalf("lease reached the host during the delete RPC (%d -> %d)", leasesBefore, n)
	}
	close(release)

	if err := <-deleted; err != nil {
		t.Fatalf("DeleteAccount: %v", err)
	}
	res := recvOpen(t, opened)
	if res.err != nil || res.db == nil {
		t.Fatalf("open after the delete = (%v, %v), want a database", res.db, res.err)
	}
	if n := r.leaseCount(); n != leasesBefore+1 {
		t.Fatalf("leases after the delete = %d, want %d", n, leasesBefore+1)
	}
}

// The host's nested store_close for the key being deleted acks at once; it does not wait for the
// delete RPC that is fencing the key.
func TestNestedStoreCloseDuringDeleteAcks(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	sess := r.srv.current()

	if _, err := sess.store.OpenAccount(context.Background(), fake.NetworkID, "nested-account"); err != nil {
		t.Fatalf("open: %v", err)
	}
	nested := make(chan error, 1)
	r.setDeleteHook(func() {
		nested <- r.do(wire.MStoreClose, accountClose("nested-account"), nil)
	})
	deleted := make(chan error, 1)
	go func() { deleted <- sess.store.DeleteAccount(context.Background(), fake.NetworkID, "nested-account") }()

	select {
	case err := <-nested:
		if err != nil {
			t.Fatalf("nested store_close: %v", err)
		}
	case <-time.After(testTimeout):
		t.Fatal("nested store_close deadlocked on the delete RPC")
	}
	if err := <-deleted; err != nil {
		t.Fatalf("DeleteAccount: %v", err)
	}
	if n := sess.store.openCount(); n != 1 {
		t.Fatalf("cached handles = %d, want 1 (the index only)", n)
	}
}

func TestCancelledDeleteKeepsKeyFenced(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	sess := r.srv.current()
	entered := make(chan struct{}, 1)
	release := make(chan struct{})
	r.setDeleteHook(func() {
		entered <- struct{}{}
		<-release
	})
	ctx, cancel := context.WithCancel(context.Background())
	result := make(chan error, 1)
	go func() { result <- sess.store.DeleteAccount(ctx, fake.NetworkID, "ambiguous") }()
	waitSignal(t, entered)
	cancel()
	select {
	case err := <-result:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("delete: %v", err)
		}
	case <-time.After(testTimeout):
		t.Fatal("delete did not return")
	}
	before := r.leaseCount()
	_, err := sess.store.OpenAccount(context.Background(), fake.NetworkID, "ambiguous")
	if !errors.Is(err, network.ErrAccountFenced) {
		t.Errorf("reopen: %v, want account fenced", err)
	}
	if r.leaseCount() != before {
		t.Error("reopen issued a lease")
	}
	close(release)
}

func TestMutationDefinitiveOutcomesReleaseFence(t *testing.T) {
	r := newRig(t, fake.New())
	r.initHost(t)
	r.startSession(t)
	p := r.srv.current().store
	for _, outcome := range []error{nil, wire.ErrorOf(wire.CodeInvalid, "rejected"), errors.Join(wire.ErrNotSent, context.Canceled)} {
		key := handleKey{kind: wire.StoreKindAccount, network: fake.NetworkID, id: uuid.NewString()}
		err := p.mutate(context.Background(), key, func() error { return outcome })
		if err != outcome {
			t.Fatalf("mutation error = %v, want %v", err, outcome)
		}
		if _, err := p.OpenAccount(context.Background(), key.network, key.id); err != nil {
			t.Fatalf("open after definitive outcome %v: %v", outcome, err)
		}
	}
}
