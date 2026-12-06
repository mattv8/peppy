package host

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"net"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/launch"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/wire"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

// hostClock is a fake clock shared by the host, the sources and the test.
type hostClock struct {
	mu sync.Mutex
	t  time.Time
}

func (c *hostClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.t
}

func (c *hostClock) Advance(d time.Duration) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.t = c.t.Add(d)
}

// hostProc is a fake plugin process. Its plug end is served by a scripted plugin. Kill and
// Terminate end it, as an exited process would, and remove its run directory as the real process
// does on exit.
type hostProc struct {
	host, plug net.Conn
	dir        string
	done       chan struct{}
	once       sync.Once
}

func (p *hostProc) Conn() net.Conn { return p.host }

func (p *hostProc) Kill() error {
	p.once.Do(func() {
		_ = p.plug.Close()
		if p.dir != "" {
			_ = removeTree(p.dir)
		}
		close(p.done)
	})
	return nil
}

func (p *hostProc) Terminate(time.Duration) { _ = p.Kill() }

func (p *hostProc) Done() <-chan struct{} { return p.done }

// fakeLauncher stands in for StartProcess. Each process answers init with a descriptor for the
// network the host asks for, and start, stop, pause, resume and store_close with an empty reply.
// Tests can hold init, refuse the next inits, or fail the next launches.
type fakeLauncher struct {
	t *testing.T

	mu           sync.Mutex
	procs        []*hostProc
	starts       map[int]int // "start" calls by process index
	gate         chan struct{}
	refuseInits  int
	failLaunches int
}

// holdInit blocks init on every process launched from now on, until the returned release runs.
func (f *fakeLauncher) holdInit() (release func()) {
	gate := make(chan struct{})
	f.mu.Lock()
	f.gate = gate
	f.mu.Unlock()
	var once sync.Once
	return func() {
		once.Do(func() {
			f.mu.Lock()
			f.gate = nil
			f.mu.Unlock()
			close(gate)
		})
	}
}

func (f *fakeLauncher) refuseNextInits(n int) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.refuseInits = n
}

func (f *fakeLauncher) failNextLaunches(n int) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.failLaunches = n
}

func (f *fakeLauncher) pendingLaunchFailures() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.failLaunches
}

func (f *fakeLauncher) start(spec ProcessSpec) (Proc, error) {
	f.mu.Lock()
	if f.failLaunches > 0 {
		f.failLaunches--
		f.mu.Unlock()
		return nil, errors.New("fork refused")
	}
	idx := len(f.procs)
	gate := f.gate
	f.mu.Unlock()

	a, b := hostSocketPair(f.t)
	p := &hostProc{host: a, plug: b, dir: spec.Program.Dir, done: make(chan struct{})}
	conn := wire.NewConn(b, wire.Options{Handler: func(ctx context.Context, method string, body json.RawMessage) (any, error) {
		if method == wire.MInit {
			if gate != nil {
				select {
				case <-gate:
				case <-ctx.Done():
					return nil, ctx.Err()
				}
			}
			if f.takeRefusal() {
				return nil, errors.New("refused")
			}
		}
		if method == wire.MStart {
			f.countStart(idx)
		}
		return scriptedPlugin(ctx, method, body)
	}})
	f.t.Cleanup(func() { _ = conn.Close() })
	f.mu.Lock()
	f.procs = append(f.procs, p)
	f.mu.Unlock()
	return p, nil
}

func (f *fakeLauncher) takeRefusal() bool {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.refuseInits == 0 {
		return false
	}
	f.refuseInits--
	return true
}

func (f *fakeLauncher) countStart(idx int) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.starts == nil {
		f.starts = map[int]int{}
	}
	f.starts[idx]++
}

// startsOf reports how many session starts process idx received.
func (f *fakeLauncher) startsOf(idx int) int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.starts[idx]
}

func (f *fakeLauncher) launched() []*hostProc {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]*hostProc(nil), f.procs...)
}

func scriptedPlugin(_ context.Context, method string, body json.RawMessage) (any, error) {
	switch method {
	case wire.MInit:
		var req wire.InitRequest
		if err := json.Unmarshal(body, &req); err != nil {
			return nil, err
		}
		flow, err := network.NewLoginFlow("qr", "QR code", network.LoginFlowQR)
		if err != nil {
			return nil, err
		}
		d, err := network.NewNetworkDescriptor(req.Network, "Fake", []network.LoginFlow{flow}, true)
		if err != nil {
			return nil, err
		}
		return wire.InitReply{API: wire.Version, Descriptor: wire.DescriptorToWire(d)}, nil
	case wire.MStart, wire.MStop, wire.MPause, wire.MResume, wire.MStoreClose:
		return nil, nil
	}
	return nil, wire.ErrUnknownMethod
}

// hostSocketPair returns two connected Unix stream sockets.
func hostSocketPair(t *testing.T) (net.Conn, net.Conn) {
	t.Helper()
	fds, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM, 0)
	if err != nil {
		t.Fatal(err)
	}
	fa := os.NewFile(uintptr(fds[0]), "host-a")
	fb := os.NewFile(uintptr(fds[1]), "host-b")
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

// nopSink is an event sink that drops everything; the tests only need the session to be active.
type nopSink struct{}

func (nopSink) LoginStep(context.Context, string, network.LoginStep) error { return nil }
func (nopSink) AccountState(context.Context, network.AccountState) error   { return nil }
func (nopSink) Event(context.Context, network.Event) error                 { return nil }

// fakeBoundary records the server's session-end requests and answers them with fixed results.
type fakeBoundary struct {
	mu          sync.Mutex
	quietResult bool
	forceResult bool
	quietCalls  int
	forceCalls  int
}

func (b *fakeBoundary) EndSessionIfQuiet() bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.quietCalls++
	return b.quietResult
}

func (b *fakeBoundary) EndSession() bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.forceCalls++
	return b.forceResult
}

func (b *fakeBoundary) counts() (quiet, force int) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.quietCalls, b.forceCalls
}

// hostRig is one bridge installation: the fake hub and keys from srcRig, a fake clock, a
// scripted launcher and a log sink.
type hostRig struct {
	t        *testing.T
	src      *srcRig
	clock    *hostClock
	launch   *fakeLauncher
	stateDir string
	fence    launch.FenceStatus // what the boot-time fence probe reports
	logMu    sync.Mutex
	logs     []string
}

func newHostRig(t *testing.T) *hostRig {
	t.Helper()
	src := newSrcRig(t)
	stateDir := filepath.Join(t.TempDir(), "state")
	// Run directories are read-only; open the tree so t.TempDir can remove it, whatever ran.
	t.Cleanup(func() {
		_ = filepath.WalkDir(stateDir, func(path string, d fs.DirEntry, err error) error {
			if err == nil && d.IsDir() {
				_ = os.Chmod(path, 0o700)
			}
			return nil
		})
	})
	return &hostRig{
		t:        t,
		src:      src,
		clock:    &hostClock{t: time.Date(2026, 12, 5, 12, 0, 0, 0, time.UTC)},
		launch:   &fakeLauncher{t: t},
		stateDir: stateDir,
		fence:    launch.FenceStatus{Applied: true, ABI: 6},
	}
}

// logf records the formatted line, so tests can match the text the operator sees.
func (r *hostRig) logf(format string, args ...any) {
	r.logMu.Lock()
	defer r.logMu.Unlock()
	r.logs = append(r.logs, fmt.Sprintf(format, args...))
}

func (r *hostRig) logged(sub string) bool {
	r.logMu.Lock()
	defer r.logMu.Unlock()
	for _, l := range r.logs {
		if strings.Contains(l, sub) {
			return true
		}
	}
	return false
}

// writePlugins writes plugins.json in the plugin folder.
func (r *hostRig) writePlugins(entries ...map[string]any) {
	r.t.Helper()
	if entries == nil {
		entries = []map[string]any{}
	}
	data, err := json.Marshal(map[string]any{"schema": 1, "plugins": entries})
	srcMust(r.t, err)
	srcMust(r.t, os.WriteFile(r.pluginsFile(), data, 0o600))
}

func (r *hostRig) pluginsFile() string {
	return filepath.Join(r.src.pluginDir, "plugins.json")
}

// urlEntry is the plugins.json entry for the test plugin's GitHub source.
func urlEntry() map[string]any {
	return map[string]any{
		"id":           srcTestID,
		"url":          srcTestLink,
		"publisherKey": "keys/pub.pem",
		"network":      "whatsapp",
	}
}

// fileEntry writes a package named name to the plugin folder and returns its file entry.
func (r *hostRig) fileEntry(name string, o srcPkgOpts) map[string]any {
	r.t.Helper()
	z := srcBuildPackage(r.t, o)
	srcMust(r.t, os.WriteFile(filepath.Join(r.src.pluginDir, name), z, 0o600))
	sum := sha256.Sum256(z)
	return map[string]any{"file": name, "sha256": hex.EncodeToString(sum[:])}
}

func (r *hostRig) options() Options {
	return Options{
		PluginDir:   r.src.pluginDir,
		PluginsFile: r.pluginsFile(),
		StateDir:    r.stateDir,
		Executable:  "/unused/peppy-connector-bridge",
		Logf:        r.logf,
		Client:      r.src.client,
		Now:         r.clock.Now,
	}
}

func (r *hostRig) hooks() testHooks {
	return testHooks{
		startProcess: r.launch.start,
		tick:         2 * time.Millisecond,
		jitter:       func() time.Duration { return 0 },
		probeFence:   func() launch.FenceStatus { return r.fence },
	}
}

// open runs the loader and closes the host when the test ends.
func (r *hostRig) open() *Host {
	r.t.Helper()
	h, err := newHost(context.Background(), r.options(), r.hooks())
	srcMust(r.t, err)
	if h == nil {
		r.t.Fatal("New returned no host for a configured plugin")
	}
	r.t.Cleanup(func() { _ = h.Close() })
	return h
}

// run starts Run and returns a function that stops it and waits for it. The cleanup stops Run
// before the host closes, which the cleanup order guarantees because open registers first.
func (r *hostRig) run(h *Host, b Boundary) func() {
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		defer close(done)
		h.Run(ctx, b)
	}()
	stop := func() {
		cancel()
		select {
		case <-done:
		case <-time.After(5 * time.Second):
			r.t.Fatal("Run did not return after cancel")
		}
	}
	r.t.Cleanup(stop)
	return stop
}

// stageNext checks the hub for a newer release of p and returns it, staged by Check. It does not
// switch the plugin; the caller stages it.
func (r *hostRig) stageNext(p *plugin, version string) Release {
	r.t.Helper()
	r.src.publishGood(version)
	rel, staged, err := p.url.Check(context.Background())
	srcMust(r.t, err)
	if !staged {
		r.t.Fatalf("version %s was not staged", version)
	}
	return rel
}

// joined counts the plugins whose supervisor has a network. It does not record a served list.
func joined(h *Host) int {
	n := 0
	for _, p := range h.snapshot() {
		if p.sup.Network() != nil {
			n++
		}
	}
	return n
}

// startSession starts the first network's session, as the server does at a worker session.
func startSession(t *testing.T, h *Host) network.Network {
	t.Helper()
	nets := h.Networks()
	if len(nets) == 0 {
		t.Fatal("no networks to start")
	}
	srcMust(t, nets[0].Start(context.Background(), nopSink{}, nil))
	return nets[0]
}

func hostEventually(t *testing.T, what string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for !cond() {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(2 * time.Millisecond)
	}
}

func pendingStaged(h *Host) bool {
	for _, p := range h.snapshot() {
		if p.sup.Pending() {
			return true
		}
	}
	return false
}

// syncSupervisor waits until the plugin's loop has handled everything queued before this call.
func syncSupervisor(t *testing.T, p *plugin) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	if !p.sup.callUntil(ctx, func() {}) {
		t.Fatal("supervisor did not sync")
	}
}

func TestHostMissingPluginsFileIsNil(t *testing.T) {
	r := newHostRig(t)
	h, err := New(context.Background(), r.options())
	if err != nil || h != nil {
		t.Fatalf("New = (%v, %v), want (nil, nil)", h, err)
	}
}

func TestHostEmptyListIsNil(t *testing.T) {
	r := newHostRig(t)
	r.writePlugins()
	h, err := newHost(context.Background(), r.options(), r.hooks())
	if err != nil || h != nil {
		t.Fatalf("New = (%v, %v), want (nil, nil)", h, err)
	}
	if !r.logged("plugins file lists no plugins") {
		t.Fatal("empty list was not logged")
	}
}

func TestHostBadPluginsFileErrors(t *testing.T) {
	cases := map[string]string{
		"bad json":       `{"schema":1,`,
		"unknown field":  `{"schema":1,"plugins":[],"extra":true}`,
		"wrong schema":   `{"schema":2,"plugins":[]}`,
		"file no sha256": `{"schema":1,"plugins":[{"file":"x.zip"}]}`,
	}
	for name, body := range cases {
		t.Run(name, func(t *testing.T) {
			r := newHostRig(t)
			srcMust(t, os.WriteFile(r.pluginsFile(), []byte(body), 0o600))
			if h, err := New(context.Background(), r.options()); err == nil || h != nil {
				t.Fatalf("New = (%v, %v), want an error and no host", h, err)
			}
		})
	}
}

func TestHostFilePluginBootsAndRoutes(t *testing.T) {
	r := newHostRig(t)
	const id = "pro.peppy.file"
	r.writePlugins(r.fileEntry("file.zip", srcPkgOpts{id: id, version: "1.0.0", network: "filenet", api: 1}))
	h := r.open()

	nets := h.Networks()
	if len(nets) != 1 || nets[0].Descriptor().ID != "filenet" {
		t.Fatalf("Networks = %d entries, want one filenet", len(nets))
	}

	keyring := store.NewKeyring(randomKey(t))
	t.Cleanup(func() { _ = keyring.Close() })
	hostAccounts, err := store.OpenAccounts(t.TempDir(), keyring)
	srcMust(t, err)
	routing := h.RoutingStore(hostAccounts, keyring)
	t.Cleanup(func() { _ = routing.Close() })

	lease, err := routing.LeaseAccount(context.Background(), "filenet", "acct1")
	srcMust(t, err)
	t.Cleanup(func() { clear(lease.Key) })
	want := filepath.Join(r.stateDir, "plugins", id, hostAccountsSubdir)
	if got := filepath.Dir(lease.Path); got != want {
		t.Fatalf("lease under %q, want %q", got, want)
	}
	if len(lease.Key) != 32 {
		t.Fatalf("lease key length = %d, want 32", len(lease.Key))
	}
	if _, err := os.Stat(lease.Path); err != nil {
		t.Fatalf("lease file missing: %v", err)
	}
}

func randomKey(t *testing.T) []byte {
	t.Helper()
	key := make([]byte, 32)
	_, err := rand.Read(key)
	srcMust(t, err)
	return key
}

func TestHostDuplicatesAreLeftOut(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(
		// Admitted: the first claim on id pro.peppy.file and network whatsapp.
		r.fileEntry("a.zip", srcPkgOpts{id: "pro.peppy.file", version: "1.0.0", network: "whatsapp", api: 1}),
		// Left out: the id is taken.
		r.fileEntry("b.zip", srcPkgOpts{id: "pro.peppy.file", version: "1.0.0", network: "other", api: 1}),
		// Left out: the network is taken.
		r.fileEntry("c.zip", srcPkgOpts{id: "pro.peppy.third", version: "1.0.0", network: "whatsapp", api: 1}),
		// Left out: the url plugin's network is taken.
		urlEntry(),
	)
	h := r.open()
	nets := h.Networks()
	if len(nets) != 1 || nets[0].Descriptor().ID != "whatsapp" {
		t.Fatalf("Networks = %d entries, want one whatsapp", len(nets))
	}
	if got := len(r.launch.launched()); got != 1 {
		t.Fatalf("launched %d processes, want 1 (left-out plugins must not boot)", got)
	}
}

func TestHostURLFirstInstallBoots(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	nets := h.Networks()
	if len(nets) != 1 || nets[0].Descriptor().ID != "whatsapp" {
		t.Fatalf("Networks = %d entries, want one whatsapp", len(nets))
	}
	if !srcFileExists(filepath.Join(r.stateDir, "plugins", srcTestID, "packages", "1.0.0", "package.zip")) {
		t.Fatal("first install did not cache its package under the plugin state dir")
	}
}

func TestHostURLOfflineStartRetriesInRun(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.src.hubDown(true)
	r.writePlugins(urlEntry())
	h := r.open()
	if joined(h) != 0 {
		t.Fatal("plugin booted while offline")
	}
	if got := h.Networks(); len(got) != 0 {
		t.Fatalf("Networks = %d while offline, want 0", len(got))
	}

	b := &fakeBoundary{quietResult: true}
	r.run(h, b)
	r.src.hubDown(false)
	r.clock.Advance(5 * time.Minute)
	hostEventually(t, "first install retried", func() bool { return joined(h) == 1 })
	hostEventually(t, "session end for the new plugin", func() bool {
		quiet, _ := b.counts()
		return quiet >= 1
	})

	// After a true result, the next quiet end waits two minutes on the fake clock.
	first, _ := b.counts()
	time.Sleep(30 * time.Millisecond)
	if now, _ := b.counts(); now != first {
		t.Fatalf("EndSessionIfQuiet called again during the cool-down: %d → %d", first, now)
	}
	r.clock.Advance(2 * time.Minute)
	hostEventually(t, "second session end after the cool-down", func() bool {
		quiet, _ := b.counts()
		return quiet > first
	})
}

func TestHostStagedUpdateWaitsForQuietSession(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	startSession(t, h)

	r.src.publishGood("1.1.0")
	b := &fakeBoundary{quietResult: true}
	r.run(h, b)
	hostEventually(t, "update staged", func() bool { return pendingStaged(h) })
	hostEventually(t, "quiet session end for the staged update", func() bool {
		quiet, _ := b.counts()
		return quiet >= 1
	})
}

func TestHostStagedUpdateForcedAfterSixHours(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	p := h.find(srcTestID)
	startSession(t, h)

	next := r.stageNext(p, "1.1.0")
	p.sup.Stage(next)
	hostEventually(t, "update pending behind the session", func() bool { return pendingStaged(h) })

	b := &fakeBoundary{}
	h.boundary(b)
	if quiet, force := b.counts(); quiet != 1 || force != 0 {
		t.Fatalf("first boundary: quiet=%d force=%d, want quiet=1 force=0", quiet, force)
	}
	r.clock.Advance(6 * time.Hour)
	h.boundary(b)
	if quiet, force := b.counts(); force != 1 || quiet != 1 {
		t.Fatalf("after six hours: quiet=%d force=%d, want quiet=1 force=1", quiet, force)
	}
}

func TestHostNetworksWaitsForBlockedSwitchAndServesNewAdapter(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	p := h.find(srcTestID)

	next := r.stageNext(p, "1.1.0") // probe launches process 1
	release := r.launch.holdInit()
	t.Cleanup(release)
	p.sup.Stage(next) // no session: the switch starts now, and its init is held (process 2)
	hostEventually(t, "switch launched", func() bool { return len(r.launch.launched()) == 3 })

	got := make(chan []network.Network, 1)
	go func() { got <- h.Networks() }()
	select {
	case <-got:
		t.Fatal("Networks returned while the switch was blocked")
	case <-time.After(100 * time.Millisecond):
	}

	release()
	var nets []network.Network
	select {
	case nets = <-got:
	case <-time.After(5 * time.Second):
		t.Fatal("Networks did not return after the switch")
	}
	if len(nets) != 1 {
		t.Fatalf("Networks = %d entries, want 1", len(nets))
	}
	srcMust(t, nets[0].Start(context.Background(), nopSink{}, nil))
	hostEventually(t, "session start on the new adapter", func() bool { return r.launch.startsOf(2) == 1 })
	if got := r.launch.startsOf(0); got != 0 {
		t.Fatalf("the retired process received %d session starts", got)
	}
	gen, ok := servedGeneration(h, p)
	if !ok || gen != p.sup.Generation() {
		t.Fatalf("served generation %d (ok=%v), current %d", gen, ok, p.sup.Generation())
	}
}

// servedGeneration returns the generation p had in the last Networks snapshot.
func servedGeneration(h *Host, p *plugin) (uint64, bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	for _, sp := range h.served {
		if sp.p == p {
			return sp.gen, true
		}
	}
	return 0, false
}

func TestHostGenerationChangeNeedsQuietBoundary(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	p := h.find(srcTestID)

	nets := h.Networks()
	srcMust(t, nets[0].Start(context.Background(), nopSink{}, nil))
	srcMust(t, nets[0].Stop(context.Background())) // ends the session and its reservation

	b := &fakeBoundary{quietResult: true}
	h.boundary(b)
	if quiet, _ := b.counts(); quiet != 0 {
		t.Fatalf("boundary needed before any switch: %d quiet checks", quiet)
	}

	p.sup.Stage(r.stageNext(p, "1.1.0")) // idle switch: generation moves on
	hostEventually(t, "switch to 1.1.0", func() bool { return p.sup.Generation() == 2 })
	h.boundary(b)
	if quiet, force := b.counts(); quiet != 1 || force != 0 {
		t.Fatalf("after a generation change: quiet=%d force=%d, want quiet=1 force=0", quiet, force)
	}
}

func TestHostLocalLaunchFailureDoesNotMarkVersionBad(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	p := h.find(srcTestID)

	next := r.stageNext(p, "1.1.0")
	r.launch.failNextLaunches(1)
	p.sup.Stage(next)
	hostEventually(t, "launch failure consumed", func() bool { return r.launch.pendingLaunchFailures() == 0 })
	syncSupervisor(t, p) // the failure has reached OnFailed
	if !p.url.Eligible("1.1.0") {
		t.Fatal("a local launch failure marked 1.1.0 bad")
	}
}

func TestHostPluginRefusalMarksVersionBad(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	p := h.find(srcTestID)

	next := r.stageNext(p, "1.1.0")
	r.launch.refuseNextInits(1)
	p.sup.Stage(next)
	hostEventually(t, "1.1.0 marked bad after the refusal", func() bool { return !p.url.Eligible("1.1.0") })
}

func TestHostSlowCheckDoesNotDelayBoundary(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open() // nothing asked Networks, so a live plugin is unserved: a switch is needed
	r.src.publishGood("1.1.0")

	release := r.launch.holdInit() // the check's probe blocks in init
	b := &fakeBoundary{quietResult: false}
	r.run(h, b)
	t.Cleanup(release)

	hostEventually(t, "boundary decisions while the check is blocked", func() bool {
		quiet, _ := b.counts()
		return quiet >= 3
	})
	if p := h.find(srcTestID); p.sup.Generation() != 1 {
		t.Fatal("the check finished while its probe was blocked")
	}
	release()
	// No session is open, so the staged release switches at once: the generation moves on.
	hostEventually(t, "check staged and switched after the probe", func() bool {
		p := h.find(srcTestID)
		return p.sup.Generation() == 2
	})
}

func TestHostCloseEndsEverything(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(
		r.fileEntry("file.zip", srcPkgOpts{id: "pro.peppy.file", version: "1.0.0", network: "filenet", api: 1}),
		urlEntry(),
	)
	h := r.open()
	if got := len(h.Networks()); got != 2 {
		t.Fatalf("Networks = %d, want 2", got)
	}
	if err := h.Close(); err != nil {
		t.Fatalf("Close = %v", err)
	}
	if err := h.Close(); err != nil {
		t.Fatalf("second Close = %v", err)
	}
	procs := r.launch.launched()
	if len(procs) == 0 {
		t.Fatal("no processes were launched")
	}
	for i, p := range procs {
		select {
		case <-p.Done():
		case <-time.After(5 * time.Second):
			t.Fatalf("process %d still running after Close", i)
		}
	}
}

// urlEntryOn is urlEntry with another network, for clash and mismatch cases.
func urlEntryOn(network string) map[string]any {
	e := urlEntry()
	e["network"] = network
	return e
}

func TestHostFenceUnavailableLeavesEveryPluginOut(t *testing.T) {
	r := newHostRig(t)
	r.fence = launch.FenceStatus{Reason: "landlock refused"}
	r.src.publishGood("1.0.0")
	r.writePlugins(
		r.fileEntry("file.zip", srcPkgOpts{id: "pro.peppy.file", version: "1.0.0", network: "filenet", api: 1}),
		urlEntry(),
	)
	h, err := newHost(context.Background(), r.options(), r.hooks())
	if err != nil || h == nil {
		t.Fatalf("newHost = (%v, %v), want a host with no networks", h, err)
	}
	t.Cleanup(func() { _ = h.Close() })

	if got := h.Networks(); len(got) != 0 {
		t.Fatalf("Networks = %d without the fence, want 0", len(got))
	}
	if got := len(r.launch.launched()); got != 0 {
		t.Fatalf("launched %d processes without the fence, want 0", got)
	}
	if _, err := os.Stat(filepath.Join(r.stateDir, "plugins", srcTestID)); !os.IsNotExist(err) {
		t.Fatal("a url plugin was set up without the fence")
	}
	// Stable facts only: the fence state, each plugin's id with "left out", and the fence category.
	if !r.logged("plugin fence unavailable") {
		t.Fatal("the unavailable fence was not logged")
	}
	if !r.logged("plugin " + srcTestID + ": left out:") {
		t.Fatal("the url plugin was not logged as left out")
	}
	if !r.logged("plugin file.zip: left out:") {
		t.Fatal("the file plugin was not logged as left out")
	}
	if !r.logged("Landlock filesystem fence") {
		t.Fatal("left-out plugins were not explained by the fence")
	}

	// Run with nothing to serve: it must not panic, and it must not spin on the boundary.
	b := &fakeBoundary{}
	stop := r.run(h, b)
	time.Sleep(30 * time.Millisecond)
	stop()
	if quiet, force := b.counts(); quiet != 0 || force != 0 {
		t.Fatalf("boundary acted with no plugins: quiet=%d force=%d", quiet, force)
	}
}

func TestHostNetworkClashLeavesLaterURLOutBeforeDownload(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(
		r.fileEntry("a.zip", srcPkgOpts{id: "pro.peppy.file", version: "1.0.0", network: "whatsapp", api: 1}),
		urlEntry(),
	)
	h := r.open()
	nets := h.Networks()
	if len(nets) != 1 || nets[0].Descriptor().ID != "whatsapp" {
		t.Fatalf("Networks = %d entries, want the file plugin's whatsapp", len(nets))
	}
	if _, err := os.Stat(filepath.Join(r.stateDir, "plugins", srcTestID)); !os.IsNotExist(err) {
		t.Fatal("the clashing url plugin reached its state dir, so it began a download")
	}
	if !r.logged("plugin " + srcTestID + ": left out:") {
		t.Fatal("the clash was not logged against the url plugin")
	}
}

func TestHostURLNetworkMismatchNeverBoots(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0") // the signed package names whatsapp
	r.writePlugins(urlEntryOn("filenet"))
	h := r.open()
	if got := h.Networks(); len(got) != 0 {
		t.Fatalf("Networks = %d for a package naming another network, want 0", len(got))
	}
	if got := len(r.launch.launched()); got != 0 {
		t.Fatalf("launched %d processes for a mismatched package, want 0", got)
	}
}

func TestHostUnreadableSourceStateLeavesPluginOut(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	// A directory where source.json belongs is unreadable state, not a missing file.
	srcMust(t, os.MkdirAll(filepath.Join(r.stateDir, "plugins", srcTestID, "source.json"), 0o700))
	h := r.open()
	if got := h.Networks(); len(got) != 0 {
		t.Fatalf("Networks = %d with unreadable state, want 0", len(got))
	}
	if !r.logged("plugin " + srcTestID + ": left out:") {
		t.Fatal("unreadable state was not logged as left out")
	}
}

func TestHostWritablePluginsFileWarnsOnce(t *testing.T) {
	r := newHostRig(t)
	r.writePlugins(urlEntry()) // written 0600 by the bridge's own UID: writable by the bridge
	r.open()
	if !r.logged("plugins.json is writable by the bridge") {
		t.Fatal("a writable plugins.json was not warned about")
	}
}

func TestHostReadOnlyTrustAnchorsDoNotWarn(t *testing.T) {
	r := newHostRig(t)
	r.writePlugins(urlEntry())
	srcMust(t, os.Chmod(r.pluginsFile(), 0o444))
	srcMust(t, os.Chmod(filepath.Join(r.src.pluginDir, "keys", "pub.pem"), 0o444))
	r.open()
	if r.logged("is writable by the bridge") {
		t.Fatal("a read-only trust anchor was reported as writable")
	}
}

func TestHostLocalSwitchFailureAbandonsStagedUpdate(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	p := h.find(srcTestID)

	next := r.stageNext(p, "1.1.0")
	r.launch.failNextLaunches(1) // the switch's fork fails locally
	p.sup.Stage(next)
	hostEventually(t, "local launch failure consumed", func() bool { return r.launch.pendingLaunchFailures() == 0 })
	syncSupervisor(t, p) // the failure has reached OnFailed and Abandoned

	if !p.url.Eligible("1.1.0") {
		t.Fatal("a local switch failure banned 1.1.0")
	}
	rel, staged, err := p.url.Check(context.Background())
	srcMust(t, err)
	if !staged || rel.Version != "1.1.0" {
		t.Fatalf("Check after the abandoned switch: staged=%v version=%q, want 1.1.0 staged again", staged, rel.Version)
	}
}

func TestHostLocalBootFailureRetriesWithoutBan(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	r.launch.failNextLaunches(1) // the first boot's fork fails locally
	h := r.open()
	if joined(h) != 0 {
		t.Fatal("plugin booted despite the local launch failure")
	}
	p := h.find(srcTestID)
	if !p.url.Eligible("1.0.0") {
		t.Fatal("a local boot failure banned 1.0.0")
	}

	b := &fakeBoundary{quietResult: true}
	r.run(h, b)
	r.clock.Advance(5 * time.Minute)
	hostEventually(t, "boot retried and joined", func() bool { return joined(h) == 1 })
}

func TestHostRoutingUsesServedSnapshot(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(
		r.fileEntry("file.zip", srcPkgOpts{id: "pro.peppy.file", version: "1.0.0", network: "filenet", api: 1}),
		urlEntry(),
	)
	r.src.hubDown(true)
	h := r.open() // the file plugin boots; the url plugin waits for its first install
	nets := h.Networks()
	if len(nets) != 1 || nets[0].Descriptor().ID != "filenet" {
		t.Fatalf("Networks = %d entries, want only filenet", len(nets))
	}

	// The url plugin joins after the session's Networks call.
	r.src.hubDown(false)
	r.clock.Advance(5 * time.Minute)
	p := h.find(srcTestID)
	h.retryInstall(context.Background(), p)
	if joined(h) != 2 {
		t.Fatal("the url plugin did not join")
	}

	keyring := store.NewKeyring(randomKey(t))
	t.Cleanup(func() { _ = keyring.Close() })
	hostAccounts, err := store.OpenAccounts(t.TempDir(), keyring)
	srcMust(t, err)
	routing := h.RoutingStore(hostAccounts, keyring)
	t.Cleanup(func() { _ = routing.Close() })

	if _, err := routing.LeaseAccount(context.Background(), "filenet", "acct1"); err != nil {
		t.Fatalf("the served plugin is not routed: %v", err)
	}
	if _, err := routing.LeaseAccount(context.Background(), srcTestPluginNetwork, "acct1"); !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("a plugin booted after Networks was routed in this session: err=%v", err)
	}
}

// srcTestPluginNetwork is the network of the test url plugin.
const srcTestPluginNetwork = "whatsapp"

// TestHostStaleStageAfterRollbackIsDropped is the host-level race from GO2 blocker 1: Check records
// update B, the host has not yet posted Stage(B), a crash rolls back to L, and only then does the
// stale Stage(B) arrive. The supervisor must keep L, switch to L, and never run B.
func TestHostStaleStageAfterRollbackIsDropped(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	p := h.find(srcTestID)

	// 1.0.0 runs a full healthy session, so it becomes LastGood.
	nets := startSession(t, h)
	syncSupervisor(t, p) // OnSessionStarted runs on the loop, after Start returns
	r.clock.Advance(10 * time.Minute)
	p.url.Tick()
	if lastGood := p.url.snapshot().LastGood; lastGood != "1.0.0" {
		t.Fatalf("LastGood = %q after ten healthy minutes, want 1.0.0", lastGood)
	}
	srcMust(t, nets.Stop(context.Background()))

	// 1.0.1 is the running release A.
	a := r.stageNext(p, "1.0.1")
	p.sup.Stage(a)
	hostEventually(t, "1.0.1 running", func() bool { return p.sup.Generation() == 2 })

	// A session is live, so a staged switch waits for its end.
	nets = startSession(t, h)

	// Check records B, then the test pauses before the host posts Stage(B).
	b := r.stageNext(p, "1.1.0")

	// A crashes three times: the hook marks A bad and posts the rollback L (1.0.0).
	for i := 0; i < 3; i++ {
		p.sup.opts.OnExit(a)
	}
	if p.url.Eligible("1.0.1") {
		t.Fatal("the crashing release was not marked bad")
	}
	syncSupervisor(t, p)

	// The delayed Stage(B) arrives after the rollback. The source no longer holds B.
	p.sup.Stage(b)
	syncSupervisor(t, p)
	p.sup.mu.Lock()
	staged := p.sup.staged
	p.sup.mu.Unlock()
	if staged == nil || staged.Version != "1.0.0" {
		t.Fatalf("supervisor stages %v after the stale Stage, want the rollback 1.0.0", staged)
	}

	// The session ends: the switch launches the rollback, not B.
	srcMust(t, nets.Stop(context.Background()))
	hostEventually(t, "rollback running", func() bool { return p.sup.Generation() == 3 })
	if _, running := p.sup.state(); running.Version != "1.0.0" {
		t.Fatalf("running %s after the switch, want the rollback 1.0.0", running.Version)
	}
	if p.sup.Pending() {
		t.Fatal("the supervisor still holds a stage after the switch")
	}
	if cur := p.url.snapshot().Current; cur != "1.0.0" {
		t.Fatalf("source Current = %s, want 1.0.0 (agreeing with the supervisor)", cur)
	}
	if p.url.IsStaged("1.1.0") {
		t.Fatal("the source still holds B after the rollback switch")
	}
}

// runningVersion returns the release the supervisor currently runs, or "" when none runs.
func runningVersion(p *plugin) string {
	ad, rel := p.sup.state()
	if ad == nil {
		return ""
	}
	return rel.Version
}

// rollbackHeld makes 1.0.0 a healthy LastGood, then runs 1.0.1 and crashes it three times with a
// session live. 1.0.1 is marked bad, and the rollback to 1.0.0 is staged and held until the session
// ends. It returns the plugin and the live session's network.
func rollbackHeld(t *testing.T, r *hostRig, h *Host) (*plugin, network.Network) {
	t.Helper()
	p := h.find(srcTestID)
	nets := startSession(t, h)
	syncSupervisor(t, p)
	r.clock.Advance(10 * time.Minute)
	p.url.Tick()
	srcMust(t, nets.Stop(context.Background()))

	a := r.stageNext(p, "1.0.1")
	p.sup.Stage(a)
	hostEventually(t, "1.0.1 running", func() bool { return runningVersion(p) == "1.0.1" })

	live := startSession(t, h)
	syncSupervisor(t, p)
	for i := 0; i < 3; i++ {
		p.sup.opts.OnExit(a)
	}
	syncSupervisor(t, p)
	if p.url.Eligible("1.0.1") {
		t.Fatal("the crashing release was not marked bad")
	}
	if !p.sup.Pending() {
		t.Fatal("the rollback to 1.0.0 was not held for the session end")
	}
	return p, live
}

// TestHostLocalRollbackFailureClearsOnRetry: the rollback's first launch fails locally. The held
// rollback is retried after backoff and runs, and the source agrees.
func TestHostLocalRollbackFailureClearsOnRetry(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	p, live := rollbackHeld(t, r, h)

	r.launch.failNextLaunches(1) // the rollback's fork fails once, locally
	srcMust(t, live.Stop(context.Background()))
	hostEventually(t, "local failure consumed", func() bool { return r.launch.pendingLaunchFailures() == 0 })

	hostEventually(t, "rollback running after backoff", func() bool { return runningVersion(p) == "1.0.0" })
	hostEventually(t, "source agrees on the rollback", func() bool { return p.url.snapshot().Current == "1.0.0" })
	if !p.url.Eligible("1.0.0") {
		t.Fatal("the rollback was banned by a local failure")
	}
}

// restartOverBadA rebuilds the bridge over the state rollbackHeld leaves behind: 1.0.0 is the
// current and last-good release and 1.0.1 is bad. If newer is set, 1.1.0 is published first. The
// restarted host's first boot of 1.0.0 is refused once, by a plugin that fails init.
func restartOverBadA(t *testing.T, r *hostRig, h *Host, newer bool) (*Host, *plugin) {
	t.Helper()
	p, live := rollbackHeld(t, r, h)
	srcMust(t, live.Stop(context.Background()))
	hostEventually(t, "rollback running", func() bool { return runningVersion(p) == "1.0.0" })
	h.Close()
	if newer {
		r.src.publishGood("1.1.0")
	}

	r.launch.refuseNextInits(1)
	h2 := r.open()
	p2 := h2.find(srcTestID)
	if p2 == nil {
		t.Fatal("the restarted host did not admit the plugin")
	}
	if joined(h2) != 0 {
		t.Fatal("the restarted host booted despite the refused init")
	}
	if !p2.url.Eligible("1.0.0") {
		t.Fatal("the refused boot of LastGood banned it")
	}
	return h2, p2
}

// TestHostRestartOverBadAWithBrokenLastGoodRunsNewerRelease: the restarted host's cached LastGood
// fails init once, and a newer healthy release exists. The next retry boots the newer release and
// does not ban LastGood.
func TestHostRestartOverBadAWithBrokenLastGoodRunsNewerRelease(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	h2, p2 := restartOverBadA(t, r, h, true)

	r.clock.Advance(5 * time.Minute)
	h2.retryInstall(context.Background(), p2) // the next retry round
	if joined(h2) != 1 {
		t.Fatal("the retry did not boot a release")
	}
	if got := runningVersion(p2); got != "1.1.0" {
		t.Fatalf("running %s after the retry, want the newer 1.1.0", got)
	}
	if !p2.url.Eligible("1.0.0") {
		t.Fatal("LastGood was banned by its refused boot")
	}
}

// TestHostRestartOverBadAWithBrokenLastGoodRetriesLastGood: with no newer release, the restarted
// host retries LastGood, and it runs once its fault clears.
func TestHostRestartOverBadAWithBrokenLastGoodRetriesLastGood(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	h2, p2 := restartOverBadA(t, r, h, false)

	r.clock.Advance(5 * time.Minute)
	h2.retryInstall(context.Background(), p2)
	if joined(h2) != 1 {
		t.Fatal("the retry did not boot LastGood")
	}
	if got := runningVersion(p2); got != "1.0.0" {
		t.Fatalf("running %s after the retry, want LastGood 1.0.0", got)
	}
	if !p2.url.Eligible("1.0.0") {
		t.Fatal("LastGood was banned by its refused boot")
	}
}

// TestHostSupersededRollbackRecoversAfterLocalFailure: L (the rollback to 1.0.0) fails once
// locally. B (1.1.0) passes its probe and supersedes L. B's real launch then fails once locally.
// L must recover through the stage the source restored, with no further release check, and the
// source's Current must be L.
func TestHostSupersededRollbackRecoversAfterLocalFailure(t *testing.T) {
	r := newHostRig(t)
	r.src.publishGood("1.0.0")
	r.writePlugins(urlEntry())
	h := r.open()
	p, live := rollbackHeld(t, r, h)

	r.launch.failNextLaunches(1) // L's first launch fails locally
	srcMust(t, live.Stop(context.Background()))
	hostEventually(t, "L's local failure consumed", func() bool { return r.launch.pendingLaunchFailures() == 0 })
	syncSupervisor(t, p)

	// B is probed and supersedes L in the source; the host stages it with the real hooks.
	b := r.stageNext(p, "1.1.0")
	if p.url.IsStaged("1.0.0") {
		t.Fatal("B did not supersede the held rollback")
	}
	r.launch.failNextLaunches(1) // B's real launch fails locally
	p.sup.Stage(b)
	hostEventually(t, "B's local failure consumed", func() bool { return r.launch.pendingLaunchFailures() == 0 })
	syncSupervisor(t, p)

	hostEventually(t, "L recovered and running", func() bool { return runningVersion(p) == "1.0.0" })
	hostEventually(t, "source agrees on L", func() bool { return p.url.snapshot().Current == "1.0.0" })
	if got := runningVersion(p); got == "1.1.0" {
		t.Fatal("B runs after its launch failed locally")
	}
	if !p.url.Eligible("1.1.0") {
		t.Fatal("B was banned by a local launch failure")
	}
}
