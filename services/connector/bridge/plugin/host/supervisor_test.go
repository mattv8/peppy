package host

import (
	"archive/zip"
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/launch"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/pkg"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/wire"
)

const (
	supPluginID = "pro.peppy.whatsapp"
	supNetwork  = "whatsapp"
	supOtherNet = "signal"
)

// supZip builds a valid server-only package whose manifest carries version.
func supZip(t *testing.T, version string) []byte {
	t.Helper()
	programs := map[string]any{}
	binaries := map[string][]byte{}
	for _, arch := range []string{"amd64", "arm64"} {
		prog := make([]byte, 121)
		copy(prog, "\x7fELF")
		prog[4], prog[5], prog[6] = 2, 1, 1
		binary.LittleEndian.PutUint16(prog[16:18], 2)
		machine := uint16(62)
		if arch == "arm64" {
			machine = 183
		}
		binary.LittleEndian.PutUint16(prog[18:20], machine)
		binary.LittleEndian.PutUint32(prog[20:24], 1)
		binary.LittleEndian.PutUint64(prog[24:32], 0x400078)
		binary.LittleEndian.PutUint64(prog[32:40], 64)
		binary.LittleEndian.PutUint16(prog[52:54], 64)
		binary.LittleEndian.PutUint16(prog[54:56], 56)
		binary.LittleEndian.PutUint16(prog[56:58], 1)
		binary.LittleEndian.PutUint32(prog[64:68], 1)
		binary.LittleEndian.PutUint32(prog[68:72], 5)
		binary.LittleEndian.PutUint64(prog[80:88], 0x400000)
		binary.LittleEndian.PutUint64(prog[88:96], 0x400000)
		binary.LittleEndian.PutUint64(prog[96:104], uint64(len(prog)))
		binary.LittleEndian.PutUint64(prog[104:112], uint64(len(prog)))
		binary.LittleEndian.PutUint64(prog[112:120], 4096)
		prog[120] = 0xc3
		binaries[arch] = prog
		sum := sha256.Sum256(prog)
		programs["linux/"+arch] = map[string]any{
			"path":   "bin/linux-" + arch + "/prog",
			"sha256": hex.EncodeToString(sum[:]),
		}
	}
	manifest, err := json.Marshal(map[string]any{
		"schema":    1,
		"id":        supPluginID,
		"version":   version,
		"pluginApi": 1,
		"network":   supNetwork,
		"programs":  programs,
	})
	if err != nil {
		t.Fatal(err)
	}
	files := []struct {
		name string
		data []byte
	}{
		{"server/", nil},
		{"server/peppy-network.json", manifest},
		{"server/bin/linux-amd64/prog", binaries["amd64"]},
		{"server/bin/linux-arm64/prog", binaries["arm64"]},
	}
	var buf bytes.Buffer
	w := zip.NewWriter(&buf)
	for _, f := range files {
		fw, err := w.Create(f.name)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := fw.Write(f.data); err != nil {
			t.Fatal(err)
		}
	}
	if err := w.Close(); err != nil {
		t.Fatal(err)
	}
	return buf.Bytes()
}

// supSocketPair returns two connected Unix stream sockets.
func supSocketPair(t *testing.T) (net.Conn, net.Conn) {
	t.Helper()
	fds, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM, 0)
	if err != nil {
		t.Fatal(err)
	}
	fa := os.NewFile(uintptr(fds[0]), "sup-a")
	fb := os.NewFile(uintptr(fds[1]), "sup-b")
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

// supRestore makes every directory under dir writable on cleanup. Extracted program trees are
// read-only, and t.TempDir cannot remove them as a non-root user otherwise. It must be registered
// before the cleanup that stops the supervisor, so it runs after it.
func supRestore(t *testing.T, dir string) {
	t.Helper()
	t.Cleanup(func() {
		_ = filepath.WalkDir(dir, func(path string, d fs.DirEntry, err error) error {
			if err == nil && d.IsDir() {
				_ = os.Chmod(path, 0o700)
			}
			return nil
		})
	})
}

// supHarness is a supervisor wired to fake processes and recording hooks.
type supHarness struct {
	t        *testing.T
	stateDir string
	sup      *Supervisor

	launchEntered chan struct{} // signalled when a launch reaches its hold

	mu         sync.Mutex
	procs      []*supProc
	events     []string
	attempts   []int
	lastErr    error
	bad        map[string]bool // versions Eligible refuses
	markBad    bool            // OnFailed marks plugin failures bad, as the host does
	wrongNet   bool
	failInits  int
	failStarts int
	initHold   chan struct{} // init blocks until closed
	exitHold   chan struct{} // a killed process's Done stays open until closed
	launchHold chan struct{} // StartProcess blocks until closed
	failLaunch int           // the next StartProcess calls fail with launchErr
	launchErr  error
	closeHold  chan struct{}
}

// newSupHarness starts a supervisor whose backoff is delay × attempt.
func newSupHarness(t *testing.T, delay time.Duration) *supHarness {
	t.Helper()
	h := &supHarness{t: t, stateDir: t.TempDir(), bad: map[string]bool{}, launchEntered: make(chan struct{}, 1)}
	supRestore(t, h.stateDir)
	h.sup = NewSupervisor(SupervisorOptions{
		PluginID:   supPluginID,
		Executable: "/unused/bridge",
		StateDir:   h.stateDir,
		Logf:       func(string, ...any) {},
		OnRunning:  func(r Release) { h.record("running " + r.Version) },
		OnLaunched: func(r Release) { h.record("launched " + r.Version) },
		OnSessionStarted: func(r Release) {
			h.record("session " + r.Version)
		},
		OnExit: func(r Release) { h.record("exit " + r.Version) },
		OnFailed: func(r Release, err error) {
			h.mu.Lock()
			h.lastErr = err
			if h.markBad && errors.Is(err, ErrPluginFailed) {
				h.bad[r.Version] = true
			}
			h.mu.Unlock()
			h.record("failed " + r.Version)
		},
		Eligible: func(r Release) bool {
			h.mu.Lock()
			defer h.mu.Unlock()
			return !h.bad[r.Version]
		},
		StartProcess: h.startProcess,
		Backoff: func(attempt int) time.Duration {
			h.mu.Lock()
			h.attempts = append(h.attempts, attempt)
			h.mu.Unlock()
			return delay * time.Duration(attempt)
		},
	})
	t.Cleanup(func() { _ = h.sup.Close() })
	return h
}

// release builds a package for version under the test's temp dir and returns its release.
func (h *supHarness) release(version string) Release {
	h.t.Helper()
	z := supZip(h.t, version)
	path := filepath.Join(h.t.TempDir(), "pkg-"+version+".zip")
	if err := os.WriteFile(path, z, 0o600); err != nil {
		h.t.Fatal(err)
	}
	sum := sha256.Sum256(z)
	return Release{
		PluginID: supPluginID,
		Version:  version,
		Network:  supNetwork,
		Archive:  path,
		Pin:      pkg.Pin{SHA256: hex.EncodeToString(sum[:])},
	}
}

func (h *supHarness) startProcess(spec ProcessSpec) (Proc, error) {
	h.mu.Lock()
	failing := h.failLaunch > 0
	if failing {
		h.failLaunch--
	}
	launchErr := h.launchErr
	hold := h.launchHold
	h.mu.Unlock()
	if failing {
		return nil, launchErr
	}
	if hold != nil {
		select {
		case h.launchEntered <- struct{}{}:
		default:
		}
		<-hold
	}
	host, plug := supSocketPair(h.t)
	p := &supProc{h: h, spec: spec, host: host, plug: plug, done: make(chan struct{})}
	p.conn = wire.NewConn(plug, wire.Options{Handler: p.handle})
	h.mu.Lock()
	h.procs = append(h.procs, p)
	h.mu.Unlock()
	return p, nil
}

func (h *supHarness) record(ev string) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.events = append(h.events, ev)
}

func (h *supHarness) eventCount(ev string) int {
	h.mu.Lock()
	defer h.mu.Unlock()
	n := 0
	for _, e := range h.events {
		if e == ev {
			n++
		}
	}
	return n
}

func (h *supHarness) procCount() int {
	h.mu.Lock()
	defer h.mu.Unlock()
	return len(h.procs)
}

func (h *supHarness) proc(i int) *supProc {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.procs[i]
}

func (h *supHarness) allProcs() []*supProc {
	h.mu.Lock()
	defer h.mu.Unlock()
	return append([]*supProc(nil), h.procs...)
}

func (h *supHarness) lastError() error {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.lastErr
}

func (h *supHarness) setFailInits(n int) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.failInits = n
}

func (h *supHarness) setFailStarts(n int) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.failStarts = n
}

func (h *supHarness) setWrongNetwork(v bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.wrongNet = v
}

func (h *supHarness) setMarkBad(v bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.markBad = v
}

func (h *supHarness) setBad(version string) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.bad[version] = true
}

// holdInit makes the next init calls block until the returned channel is closed.
func (h *supHarness) holdInit() chan struct{} {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.initHold = make(chan struct{})
	return h.initHold
}

// setFailLaunch makes the next n launches fail with err, as a local failure would.
func (h *supHarness) setFailLaunch(n int, err error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.failLaunch = n
	h.launchErr = err
}

// holdExit keeps every killed process's Done open until the returned channel is closed.
func (h *supHarness) holdExit() chan struct{} {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.exitHold = make(chan struct{})
	return h.exitHold
}

// holdLaunch makes every launch block after extraction until the returned channel is closed.
func (h *supHarness) holdLaunch() chan struct{} {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.launchHold = make(chan struct{})
	return h.launchHold
}

// take reports whether a failure counter is armed, and consumes one count.
func (h *supHarness) take(n *int) bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	if *n > 0 {
		*n--
		return true
	}
	return false
}

func (h *supHarness) waitFor(what string, cond func() bool) {
	h.t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for !cond() {
		if time.Now().After(deadline) {
			h.t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(2 * time.Millisecond)
	}
}

// supProc is a fake plugin process. Its plugin end is served by wire.NewConn with a scripted handler.
type supProc struct {
	h          *supHarness
	spec       ProcessSpec
	host, plug net.Conn
	conn       *wire.Conn
	done       chan struct{}
	once       sync.Once
	mu         sync.Mutex
	methods    []string
}

func (p *supProc) Conn() net.Conn { return p.host }

// Kill ends the plugin side. Done closes once the process is gone: like the real process, it removes
// its run dir first. When the test holds exits, Done stays open until the hold is released.
func (p *supProc) Kill() error {
	p.once.Do(func() {
		_ = p.plug.Close()
		p.h.mu.Lock()
		hold := p.h.exitHold
		p.h.mu.Unlock()
		go func() {
			if hold != nil {
				<-hold
			}
			_ = removeTree(p.spec.Program.Dir)
			close(p.done)
		}()
	})
	return nil
}

// Terminate ends the process and returns once it has exited, as the real one does.
func (p *supProc) Terminate(time.Duration) {
	_ = p.Kill()
	<-p.done
}

func (p *supProc) Done() <-chan struct{} { return p.done }

func (p *supProc) ended() bool {
	select {
	case <-p.done:
		return true
	default:
		return false
	}
}

func (p *supProc) calls() []string {
	p.mu.Lock()
	defer p.mu.Unlock()
	return append([]string(nil), p.methods...)
}

func (p *supProc) hasCall(method string) bool {
	for _, m := range p.calls() {
		if m == method {
			return true
		}
	}
	return false
}

func (p *supProc) countCalls(method string) int {
	n := 0
	for _, m := range p.calls() {
		if m == method {
			n++
		}
	}
	return n
}

func (p *supProc) handle(ctx context.Context, method string, body json.RawMessage) (any, error) {
	p.mu.Lock()
	p.methods = append(p.methods, method)
	p.mu.Unlock()
	switch method {
	case wire.MInit:
		return p.init(body)
	case wire.MStart:
		if p.h.take(&p.h.failStarts) {
			return nil, errors.New("start refused")
		}
		return nil, nil
	case wire.MStoreClose:
		p.h.mu.Lock()
		hold := p.h.closeHold
		p.h.mu.Unlock()
		if hold != nil {
			select {
			case <-hold:
			case <-ctx.Done():
			}
		}
		return nil, nil
	case wire.MStop, wire.MPause, wire.MResume:
		return nil, nil
	default:
		return nil, wire.ErrUnknownMethod
	}
}

func (p *supProc) init(body json.RawMessage) (any, error) {
	p.h.mu.Lock()
	hold := p.h.initHold
	p.h.mu.Unlock()
	if hold != nil {
		<-hold
	}
	if p.h.take(&p.h.failInits) {
		return nil, errors.New("init refused")
	}
	var req wire.InitRequest
	if err := json.Unmarshal(body, &req); err != nil {
		return nil, err
	}
	id := req.Network
	p.h.mu.Lock()
	if p.h.wrongNet {
		id = supOtherNet
	}
	p.h.mu.Unlock()
	flow, err := network.NewLoginFlow("qr", "QR code", network.LoginFlowQR)
	if err != nil {
		return nil, err
	}
	desc, err := network.NewNetworkDescriptor(id, "Fake "+req.Version, []network.LoginFlow{flow}, true)
	if err != nil {
		return nil, err
	}
	return wire.InitReply{API: wire.Version, Descriptor: wire.DescriptorToWire(desc)}, nil
}

// --- tests: boot, failure classes ---

func TestSupervisorBootExposesDescriptor(t *testing.T) {
	h := newSupHarness(t, 10*time.Millisecond)
	if h.sup.Network() != nil {
		t.Fatal("Network must be nil before a boot")
	}
	if err := h.sup.Boot(context.Background(), h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	if h.eventCount("running 1.0.0") != 1 || h.eventCount("launched 1.0.0") != 1 {
		t.Fatal("OnRunning and OnLaunched must each be called once")
	}
	n := h.sup.Network()
	if n == nil {
		t.Fatal("Network is nil after boot")
	}
	if d := n.Descriptor(); d.ID != supNetwork || d.Name != "Fake 1.0.0" {
		t.Fatalf("descriptor = %q %q", d.ID, d.Name)
	}
	if err := h.sup.Boot(context.Background(), h.release("1.0.0")); err == nil {
		t.Fatal("second Boot must fail")
	}
}

func TestSupervisorBootBadPinFails(t *testing.T) {
	h := newSupHarness(t, 10*time.Millisecond)
	r := h.release("1.0.0")
	r.Pin = pkg.Pin{SHA256: "0000000000000000000000000000000000000000000000000000000000000000"}
	err := h.sup.Boot(context.Background(), r)
	if err == nil {
		t.Fatal("bad pin must fail the boot")
	}
	if errors.Is(err, ErrPluginFailed) {
		t.Fatal("a package error is local, not a plugin failure")
	}
	if h.eventCount("failed 1.0.0") != 1 {
		t.Fatal("OnFailed not called")
	}
	if h.sup.Network() != nil {
		t.Fatal("Network must stay nil")
	}
	if h.procCount() != 0 {
		t.Fatal("no process may start for a bad pin")
	}
}

func TestSupervisorBootOtherNetworkFails(t *testing.T) {
	h := newSupHarness(t, 10*time.Millisecond)
	h.setWrongNetwork(true)
	err := h.sup.Boot(context.Background(), h.release("1.0.0"))
	if !errors.Is(err, ErrPluginFailed) {
		t.Fatalf("descriptor for another network must be a plugin failure, got %v", err)
	}
	if h.eventCount("failed 1.0.0") != 1 {
		t.Fatal("OnFailed not called")
	}
	if h.sup.Network() != nil {
		t.Fatal("Network must stay nil")
	}
	h.waitFor("the rejected process to end", func() bool { return h.proc(0).ended() })
}

// --- tests: sessions, switches, crashes ---

func TestSupervisorSessionCycle(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	n := h.sup.Network()
	if err := n.Start(ctx, nil, nil); err != nil {
		t.Fatal(err)
	}
	h.waitFor("OnSessionStarted", func() bool { return h.eventCount("session 1.0.0") == 1 })
	if err := n.Stop(ctx); err != nil {
		t.Fatal(err)
	}
	h.waitFor("a relaunch after the session", func() bool {
		return h.procCount() == 2 && h.proc(1).hasCall(wire.MInit)
	})
	if !h.proc(0).ended() {
		t.Fatal("the session's process must be ended")
	}
	if h.proc(1).hasCall(wire.MStart) {
		t.Fatal("no start before the next session")
	}
	if err := h.sup.Network().Start(ctx, nil, nil); err != nil {
		t.Fatal(err)
	}
	h.waitFor("start on the next session", func() bool { return h.proc(1).hasCall(wire.MStart) })
	if err := h.sup.Network().Pause(ctx); err != nil {
		t.Fatalf("next session's Network: %v", err)
	}
}

// A new session that starts before the previous Stop reaches the loop gets a new process.
func TestSupervisorRapidReconnectNeverReusesRetiredProcess(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	n1 := h.sup.Network()
	_ = n1.Start(ctx, nil, nil)
	h.waitFor("session 1", func() bool { return h.eventCount("session 1.0.0") == 1 })
	_ = n1.Stop(ctx)
	n2 := h.sup.Network()
	_ = n2.Start(ctx, nil, nil)
	h.waitFor("session 2 started", func() bool { return h.eventCount("session 1.0.0") == 2 })
	h.waitFor("the replacement process", func() bool { return h.procCount() == 2 })
	if !h.proc(0).ended() {
		t.Fatal("the retired process must end")
	}
	if h.proc(0).countCalls(wire.MStart) != 1 {
		t.Fatal("the retired process must not be started again")
	}
	if !h.proc(1).hasCall(wire.MStart) {
		t.Fatal("the new session must start the new process")
	}
	if err := n2.Pause(ctx); err != nil {
		t.Fatalf("new session network: %v", err)
	}
}

func TestSupervisorStagedSwitchAtStop(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	n := h.sup.Network()
	_ = n.Start(ctx, nil, nil)
	h.waitFor("session", func() bool { return h.eventCount("session 1.0.0") == 1 })
	h.sup.Stage(h.release("1.1.0"))
	if !h.sup.Pending() {
		t.Fatal("Pending must be true after Stage")
	}
	_ = n.Stop(ctx)
	h.waitFor("OnRunning(1.1.0)", func() bool { return h.eventCount("running 1.1.0") == 1 })
	if d := h.sup.Network().Descriptor(); d.Name != "Fake 1.1.0" {
		t.Fatalf("Network reports %q, want the staged release", d.Name)
	}
	if h.sup.Pending() {
		t.Fatal("Pending must be false after the switch")
	}
}

func TestSupervisorStagedFailureRelaunchesCurrent(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	n := h.sup.Network()
	_ = n.Start(ctx, nil, nil)
	h.waitFor("session", func() bool { return h.eventCount("session 1.0.0") == 1 })
	h.setFailInits(1)
	h.sup.Stage(h.release("1.1.0"))
	_ = n.Stop(ctx)
	h.waitFor("OnFailed(1.1.0)", func() bool { return h.eventCount("failed 1.1.0") == 1 })
	if !errors.Is(h.lastError(), ErrPluginFailed) {
		t.Fatalf("a refused init is a plugin failure, got %v", h.lastError())
	}
	h.waitFor("the current release relaunched", func() bool {
		return h.procCount() == 3 && h.proc(2).hasCall(wire.MInit)
	})
	if h.eventCount("running 1.1.0") != 0 {
		t.Fatal("the failed release must not run")
	}
	if d := h.sup.Network().Descriptor(); d.Name != "Fake 1.0.0" {
		t.Fatalf("Network reports %q, want the current release", d.Name)
	}
	if h.sup.Pending() {
		t.Fatal("the failed release must not stay staged")
	}
}

func TestSupervisorCrashMidSessionRestartsAndReapplies(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	n := h.sup.Network()
	_ = n.Start(ctx, nil, nil)
	h.waitFor("session", func() bool { return h.eventCount("session 1.0.0") == 1 })
	if err := n.Pause(ctx); err != nil {
		t.Fatal(err)
	}
	h.proc(0).Kill()
	h.waitFor("OnExit", func() bool { return h.eventCount("exit 1.0.0") == 1 })
	h.waitFor("relaunch", func() bool { return h.procCount() == 2 && h.proc(1).hasCall(wire.MPause) })
	want := []string{wire.MInit, wire.MStart, wire.MPause}
	got := h.proc(1).calls()
	if len(got) < 3 || got[0] != want[0] || got[1] != want[1] || got[2] != want[2] {
		t.Fatalf("relaunch calls = %v, want %v", got, want)
	}
	h.waitFor("the relaunch hooks", func() bool {
		return h.eventCount("launched 1.0.0") == 2 && h.eventCount("session 1.0.0") == 2
	})
	if h.eventCount("failed 1.0.0") != 0 {
		t.Fatal("a crash after a successful start is not a refused start")
	}
	if h.eventCount("running 1.0.0") != 1 {
		t.Fatal("a relaunch must not call OnRunning")
	}
}

func TestSupervisorCrashWithoutSessionSwitchesStaged(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	h.sup.Stage(h.release("1.1.0"))
	h.proc(0).Kill()
	h.waitFor("OnRunning(1.1.0)", func() bool { return h.eventCount("running 1.1.0") == 1 })
	if d := h.sup.Network().Descriptor(); d.Name != "Fake 1.1.0" {
		t.Fatalf("Network reports %q, want the staged release", d.Name)
	}
	if h.sup.Pending() {
		t.Fatal("Pending must be false after the switch")
	}
}

// Stage with no session switches at once, without Start or Stop.
func TestSupervisorStageWithoutSessionSwitchesNow(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	h.sup.Stage(h.release("1.1.0"))
	h.waitFor("OnRunning(1.1.0)", func() bool { return h.eventCount("running 1.1.0") == 1 })
	h.waitFor("Network to report 1.1.0", func() bool {
		n := h.sup.Network()
		return n != nil && n.Descriptor().Name == "Fake 1.1.0"
	})
	if !h.proc(0).ended() {
		t.Fatal("the idle process must be ended")
	}
	if h.sup.Pending() {
		t.Fatal("Pending must be false after the switch")
	}
}

// Stage with no session and a failing release relaunches the current one.
func TestSupervisorStageWithoutSessionFailureRelaunches(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	h.setFailInits(1)
	h.sup.Stage(h.release("1.1.0"))
	h.waitFor("OnFailed(1.1.0)", func() bool { return h.eventCount("failed 1.1.0") == 1 })
	h.waitFor("the current release relaunched", func() bool {
		return h.procCount() == 3 && h.proc(2).hasCall(wire.MInit)
	})
	if d := h.sup.Network().Descriptor(); d.Name != "Fake 1.0.0" {
		t.Fatalf("Network reports %q, want the current release", d.Name)
	}
}

func TestSupervisorRepeatedFailuresBackOff(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	n := h.sup.Network()
	_ = n.Start(ctx, nil, nil)
	h.waitFor("session", func() bool { return h.eventCount("session 1.0.0") == 1 })
	h.setFailStarts(1000)
	h.proc(0).Kill()
	h.waitFor("three failed attaches", func() bool { return h.eventCount("failed 1.0.0") >= 3 })
	h.mu.Lock()
	attempts := append([]int(nil), h.attempts...)
	h.mu.Unlock()
	if len(attempts) < 3 || attempts[0] != 1 || attempts[1] != 2 || attempts[2] != 3 {
		t.Fatalf("backoff attempts = %v, want 1, 2, 3 …", attempts)
	}
}

// A start the plugin refuses is a plugin failure: the release is reported, not retried while
// ineligible, and a staged release replaces it at the session boundary.
func TestSupervisorStartFailureIsPluginFailure(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	h.setMarkBad(true)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	h.setFailStarts(1)
	n := h.sup.Network()
	if err := n.Start(ctx, nil, nil); err != nil {
		t.Fatal(err)
	}
	h.waitFor("OnFailed(1.0.0)", func() bool { return h.eventCount("failed 1.0.0") == 1 })
	if !errors.Is(h.lastError(), ErrPluginFailed) {
		t.Fatalf("start failure = %v, want a plugin failure", h.lastError())
	}
	h.waitFor("the process exit", func() bool { return h.proc(0).ended() })
	if h.eventCount("exit 1.0.0") != 0 {
		t.Fatal("a refused start must not also report an exit")
	}
	time.Sleep(100 * time.Millisecond)
	if h.procCount() != 1 {
		t.Fatalf("procs = %d: an ineligible release must not relaunch", h.procCount())
	}
	h.sup.Stage(h.release("1.1.0"))
	_ = n.Stop(ctx)
	h.waitFor("the staged release at the boundary", func() bool { return h.eventCount("running 1.1.0") == 1 })
}

func TestSupervisorStartRefusalExitBeforeFailurePost(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	h.setMarkBad(true)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	h.setFailStarts(1)
	w := h.sup.Network().(*sessionNetwork)
	entered, release := make(chan struct{}), make(chan struct{})
	w.beforeStartFailurePost = func() {
		close(entered)
		<-release
	}
	done := make(chan struct{})
	go func() {
		_ = w.Start(ctx, nil, nil)
		close(done)
	}()
	select {
	case <-entered:
	case <-time.After(5 * time.Second):
		close(release)
		t.Fatal("start refusal did not reach the post gate")
	}
	h.waitFor("exit path reporting refusal", func() bool { return h.eventCount("failed 1.0.0") == 1 })
	if h.eventCount("exit 1.0.0") != 0 {
		close(release)
		t.Fatal("refusal was also counted as an exit")
	}
	close(release)
	<-done
	h.sup.call(func() {})
	if h.eventCount("failed 1.0.0") != 1 {
		t.Fatal("refusal was reported more than once")
	}
}

// An ineligible release stays down after a crash; a staged release applies at once with no session.
func TestSupervisorIneligibleStaysDownUntilStage(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	h.setBad("1.0.0")
	h.proc(0).Kill()
	h.waitFor("OnExit", func() bool { return h.eventCount("exit 1.0.0") == 1 })
	time.Sleep(100 * time.Millisecond)
	if h.procCount() != 1 || h.eventCount("launched 1.0.0") != 1 {
		t.Fatal("an ineligible release must not be relaunched")
	}
	h.sup.Stage(h.release("1.1.0"))
	h.waitFor("OnRunning(1.1.0)", func() bool { return h.eventCount("running 1.1.0") == 1 })
}

// --- tests: Acquire and Generation ---

func TestSupervisorAcquireWaitsForReconnectAndServes(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if h.sup.Acquire(ctx) != nil {
		t.Fatal("Acquire must return nil before a boot")
	}
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	gen := h.sup.Generation()
	n := h.sup.Network()
	_ = n.Start(ctx, nil, nil)
	h.waitFor("session", func() bool { return h.eventCount("session 1.0.0") == 1 })
	h.sup.Stage(h.release("1.1.0"))
	gate := h.holdInit()
	_ = n.Stop(ctx)

	got := make(chan network.Network, 1)
	go func() { got <- h.sup.Acquire(ctx) }()
	time.Sleep(50 * time.Millisecond)
	select {
	case <-got:
		t.Fatal("Acquire returned while the switch's init was blocked")
	default:
	}
	close(gate)

	var next network.Network
	select {
	case next = <-got:
	case <-time.After(5 * time.Second):
		t.Fatal("Acquire did not return after the switch")
	}
	if next == nil || next.Descriptor().Name != "Fake 1.1.0" {
		t.Fatalf("Acquire must return the new adapter, got %v", next)
	}
	if h.sup.Generation() != gen+1 {
		t.Fatalf("generation = %d, want %d", h.sup.Generation(), gen+1)
	}
	if err := next.Start(ctx, nil, nil); err != nil {
		t.Fatal(err)
	}
	h.waitFor("session on the new adapter", func() bool { return h.eventCount("session 1.1.0") == 1 })
	if err := next.Pause(ctx); err != nil {
		t.Fatalf("the advertised network must handle work: %v", err)
	}
	if !h.proc(1).hasCall(wire.MPause) {
		t.Fatal("the new process must receive the call")
	}
}

// An idle Stage between Acquire and Start does not switch while the reservation holds.
func TestSupervisorIdleStageDoesNotSwitchReservedSession(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	n := h.sup.Acquire(ctx)
	if n == nil {
		t.Fatal("Acquire returned nil with a release running")
	}
	h.sup.Stage(h.release("1.1.0"))
	time.Sleep(50 * time.Millisecond)
	if h.procCount() != 1 || h.eventCount("running 1.1.0") != 0 {
		t.Fatal("an idle Stage must not switch a reserved adapter")
	}
	if !h.sup.Pending() {
		t.Fatal("the release must stay staged")
	}
	_ = n.Start(ctx, nil, nil)
	h.waitFor("session", func() bool { return h.eventCount("session 1.0.0") == 1 })
	_ = n.Stop(ctx)
	h.waitFor("OnRunning(1.1.0) at the boundary", func() bool { return h.eventCount("running 1.1.0") == 1 })
	if h.sup.Generation() != 2 {
		t.Fatalf("generation = %d, want 2", h.sup.Generation())
	}
}

// A reservation that no Start claims expires, and then an idle switch applies.
func TestSupervisorReservationExpires(t *testing.T) {
	ctx := context.Background()
	old := reservationTimeout
	reservationTimeout = 50 * time.Millisecond
	t.Cleanup(func() { reservationTimeout = old })
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	if h.sup.Acquire(ctx) == nil {
		t.Fatal("Acquire returned nil")
	}
	h.sup.Stage(h.release("1.1.0"))
	h.waitFor("OnRunning(1.1.0) after the reservation expired", func() bool {
		return h.eventCount("running 1.1.0") == 1
	})
}

// --- tests: probe, databases, close ---

func TestSupervisorProbeLeavesCurrentAlone(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	if err := h.sup.Probe(ctx, h.release("1.1.0")); err != nil {
		t.Fatal(err)
	}
	if h.procCount() != 2 {
		t.Fatalf("procs = %d, want 2", h.procCount())
	}
	probe := h.proc(1)
	if !probe.ended() {
		t.Fatal("the probe process must end")
	}
	if probe.spec.AccountsDir == filepath.Join(h.stateDir, "accounts") {
		t.Fatal("the probe must use its own accounts dir")
	}
	if _, err := os.Stat(probe.spec.AccountsDir); !os.IsNotExist(err) {
		t.Fatal("probe accounts dir must be removed")
	}
	if matches, _ := filepath.Glob(filepath.Join(h.stateDir, "probe-*")); len(matches) != 0 {
		t.Fatalf("probe dirs left behind: %v", matches)
	}
	if h.proc(0).ended() {
		t.Fatal("the current process must be untouched")
	}
	if h.eventCount("running 1.1.0") != 0 || h.eventCount("failed 1.1.0") != 0 {
		t.Fatal("a probe must run no hooks")
	}
	if err := h.sup.Network().Pause(ctx); err != nil {
		t.Fatalf("current network after probe: %v", err)
	}
}

func TestSupervisorCloseDatabaseReachesPlugin(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.CloseDatabase(ctx, wire.StoreKindAccount, "acct-1"); err != nil {
		t.Fatalf("CloseDatabase before boot: %v", err)
	}
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	_ = h.sup.Network().Start(ctx, nil, nil)
	if err := h.sup.CloseDatabase(ctx, wire.StoreKindAccount, "acct-1"); err != nil {
		t.Fatal(err)
	}
	if !h.proc(0).hasCall(wire.MStoreClose) {
		t.Fatal("store_close did not reach the plugin")
	}
	if h.proc(0).ended() {
		t.Fatal("an acknowledged close keeps the process")
	}
}

// CloseDatabase does not return while a process the supervisor ended still holds the database.
func TestSupervisorCloseDatabaseWaitsForDepartingProcess(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	n := h.sup.Network()
	_ = n.Start(ctx, nil, nil)
	h.waitFor("session", func() bool { return h.eventCount("session 1.0.0") == 1 })
	hold := h.holdExit()
	_ = n.Stop(ctx)
	h.waitFor("the ended process to be tracked", func() bool { return h.sup.endingCount() == 1 })

	done := make(chan error, 1)
	go func() { done <- h.sup.CloseDatabase(ctx, wire.StoreKindAccount, "acct-1") }()
	select {
	case err := <-done:
		t.Fatalf("CloseDatabase returned before the process exited: %v", err)
	case <-time.After(100 * time.Millisecond):
	}
	close(hold)
	select {
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(10 * time.Second):
		t.Fatal("CloseDatabase did not return after the process exited")
	}
	h.waitFor("the relaunch", func() bool { return h.procCount() == 2 })
}

func TestSupervisorCloseEndsProcessAndStopsRelaunches(t *testing.T) {
	ctx := context.Background()
	base := runtime.NumGoroutine()
	h := newSupHarness(t, time.Hour)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	n := h.sup.Network()
	_ = n.Start(ctx, nil, nil)
	h.waitFor("session", func() bool { return h.eventCount("session 1.0.0") == 1 })
	h.proc(0).Kill()
	h.waitFor("OnExit with a pending retry", func() bool { return h.eventCount("exit 1.0.0") == 1 })
	if err := h.sup.Close(); err != nil {
		t.Fatal(err)
	}
	if err := h.sup.Close(); err != nil {
		t.Fatal("second Close must be harmless")
	}
	if h.procCount() != 1 {
		t.Fatal("Close must stop the pending relaunch")
	}
	if err := n.Start(ctx, nil, nil); err != nil {
		t.Fatal("a call after Close must be harmless")
	}
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err == nil {
		t.Fatal("Boot after Close must fail")
	}

	deadline := time.Now().Add(3 * time.Second)
	for runtime.NumGoroutine() > base+2 {
		if time.Now().After(deadline) {
			t.Fatalf("goroutines: %d before, %d after Close", base, runtime.NumGoroutine())
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func TestSupervisorCloseEndsRunningProcess(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	if err := h.sup.Close(); err != nil {
		t.Fatal(err)
	}
	if !h.proc(0).ended() {
		t.Fatal("Close must end the current process")
	}
}

// A relaunch that is still starting its process when Close begins leaves no process and no run
// directory behind when Close returns.
func TestSupervisorCloseRacingRelaunchLeavesNothing(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	n := h.sup.Network()
	_ = n.Start(ctx, nil, nil)
	h.waitFor("session", func() bool { return h.eventCount("session 1.0.0") == 1 })
	hold := h.holdLaunch()
	_ = n.Stop(ctx)
	select {
	case <-h.launchEntered:
	case <-time.After(5 * time.Second):
		t.Fatal("the relaunch did not start")
	}

	closed := make(chan struct{})
	go func() {
		_ = h.sup.Close()
		close(closed)
	}()
	time.Sleep(20 * time.Millisecond)
	close(hold)
	select {
	case <-closed:
	case <-time.After(10 * time.Second):
		t.Fatal("Close did not return")
	}
	for i, p := range h.allProcs() {
		if !p.ended() {
			t.Fatalf("process %d is still alive after Close", i)
		}
	}
	entries, err := os.ReadDir(filepath.Join(h.stateDir, "run"))
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) != 0 {
		t.Fatalf("run/ still holds %d entries after Close", len(entries))
	}
}

func TestSupervisorStartupCleansRunDirs(t *testing.T) {
	stateDir := t.TempDir()
	supRestore(t, stateDir)
	leftover := filepath.Join(stateDir, "run", "0123456789abcdef")
	if err := os.MkdirAll(filepath.Join(leftover, "bin"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(leftover, "bin", "prog"), []byte("x"), 0o400); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(filepath.Join(leftover, "bin"), 0o500); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(leftover, 0o500); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(stateDir, "run", "stray"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	s := NewSupervisor(SupervisorOptions{PluginID: supPluginID, StateDir: stateDir})
	defer s.Close()
	entries, err := os.ReadDir(filepath.Join(stateDir, "run"))
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) != 0 {
		t.Fatalf("run/ still holds %d entries", len(entries))
	}
	for _, d := range []string{"accounts", "tmp"} {
		if _, err := os.Stat(filepath.Join(stateDir, d)); err != nil {
			t.Fatalf("%s not created: %v", d, err)
		}
	}
}

// A leader exit with a reservation holding the adapter and a release staged: local attach failures
// repeat. The mailbox must keep running, the reservation must expire, and the switch must happen.
func TestSupervisorReservationWedgeExpiresAndSwitches(t *testing.T) {
	ctx := context.Background()
	old := reservationTimeout
	reservationTimeout = 300 * time.Millisecond
	t.Cleanup(func() { reservationTimeout = old })
	h := newSupHarness(t, 5*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	if h.sup.Acquire(ctx) == nil {
		t.Fatal("Acquire returned nil")
	}
	h.sup.Stage(h.release("1.1.0"))
	h.setFailLaunch(1000, errors.New("fork failed"))
	h.proc(0).Kill()
	h.waitFor("repeated local attach failures", func() bool { return h.eventCount("failed 1.0.0") >= 2 })
	h.setFailLaunch(0, nil)
	h.waitFor("the staged switch after the reservation expired", func() bool {
		return h.eventCount("running 1.1.0") == 1
	})
	if h.sup.Pending() {
		t.Fatal("Pending must be false after the switch")
	}
}

// A staged switch that fails for a local reason reaches OnFailed without ErrPluginFailed, and the
// current release is relaunched.
func TestSupervisorLocalSwitchFailureIsNotPluginFailure(t *testing.T) {
	cases := map[string]error{
		"local":        errors.New("fork failed: no space left on device"),
		"launch setup": fmt.Errorf("%w: fence unavailable", launch.ErrLaunchSetup),
	}
	for name, launchErr := range cases {
		t.Run(name, func(t *testing.T) {
			ctx := context.Background()
			h := newSupHarness(t, 10*time.Millisecond)
			if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
				t.Fatal(err)
			}
			h.setFailLaunch(1, launchErr)
			h.sup.Stage(h.release("1.1.0"))
			h.waitFor("OnFailed(1.1.0)", func() bool { return h.eventCount("failed 1.1.0") == 1 })
			if errors.Is(h.lastError(), ErrPluginFailed) {
				t.Fatalf("a local switch failure must not be a plugin failure: %v", h.lastError())
			}
			if !errors.Is(h.lastError(), launchErr) {
				t.Fatalf("OnFailed lost the cause: %v", h.lastError())
			}
			h.waitFor("the current release relaunched", func() bool {
				return h.procCount() == 2 && h.proc(1).hasCall(wire.MInit)
			})
			if h.eventCount("running 1.1.0") != 0 || h.sup.Pending() {
				t.Fatal("the failed release must not run, and must not stay staged")
			}
			if d := h.sup.Network().Descriptor(); d.Name != "Fake 1.0.0" {
				t.Fatalf("Network reports %q, want the current release", d.Name)
			}
		})
	}
}

// An expired RPC deadline does not end the teardown: CloseDatabase waits, on its own budget, for the
// process the failed close retired, and returns once that process has exited.
func TestSupervisorCloseDatabaseExpiredDeadlineWaitsForExit(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	_ = h.sup.Network().Start(ctx, nil, nil)
	hold := h.holdExit()
	expired, cancel := context.WithCancel(ctx)
	cancel()
	done := make(chan error, 2)
	for _, id := range []string{"acct-1", "acct-2"} {
		go func(id string) { done <- h.sup.CloseDatabase(expired, wire.StoreKindAccount, id) }(id)
	}
	select {
	case err := <-done:
		t.Fatalf("CloseDatabase returned before the process exited: %v", err)
	case <-time.After(100 * time.Millisecond):
	}
	close(hold)
	for i := 0; i < 2; i++ {
		select {
		case err := <-done:
			if err != nil {
				t.Fatalf("CloseDatabase after exit: %v", err)
			}
		case <-time.After(10 * time.Second):
			t.Fatal("CloseDatabase did not return after the process exited")
		}
	}
	if !h.proc(0).ended() {
		t.Fatal("the retired process must have exited")
	}
}

// A dead wire connection leaves the process exiting, with Done held. Racing account and pending
// deletes must wait for that exit, not report success while the process still holds the database.
func TestSupervisorCloseDatabaseDisconnectWaitsForExit(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	_ = h.sup.Network().Start(ctx, nil, nil)
	hold := h.holdExit()
	_ = h.proc(0).host.Close()
	time.Sleep(20 * time.Millisecond)

	done := make(chan error, 2)
	go func() { done <- h.sup.CloseDatabase(ctx, wire.StoreKindAccount, "acct-1") }()
	go func() { done <- h.sup.CloseDatabase(ctx, wire.StoreKindAccount, "acct-2") }()
	select {
	case err := <-done:
		t.Fatalf("CloseDatabase returned while the process was still exiting: %v", err)
	case <-time.After(100 * time.Millisecond):
	}
	close(hold)
	for i := 0; i < 2; i++ {
		select {
		case err := <-done:
			if err != nil {
				t.Fatalf("CloseDatabase after exit: %v", err)
			}
		case <-time.After(10 * time.Second):
			t.Fatal("CloseDatabase did not return after the process exited")
		}
	}
	if !h.proc(0).ended() {
		t.Fatal("the disconnected process must have exited")
	}
}

func TestSupervisorDefaultBackoff(t *testing.T) {
	want := map[int]time.Duration{0: time.Second, 1: time.Second, 2: 2 * time.Second, 6: 32 * time.Second, 7: time.Minute, 20: time.Minute}
	for n, d := range want {
		if got := defaultBackoff(n); got != d {
			t.Fatalf("defaultBackoff(%d) = %v, want %v", n, got, d)
		}
	}
}

func TestSupervisorStillStagedRejectsStaleCandidates(t *testing.T) {
	h := newSupHarness(t, 10*time.Millisecond)
	ctx := context.Background()
	r1, rollback, stale := h.release("1.0.0"), h.release("1.1.0"), h.release("1.2.0")
	if err := h.sup.Boot(ctx, r1); err != nil {
		t.Fatal(err)
	}
	n := h.sup.Acquire(ctx)
	var mu sync.Mutex
	valid := rollback.Version
	h.sup.opts.StillStaged = func(r Release) bool {
		mu.Lock()
		defer mu.Unlock()
		return r.Version == valid
	}
	h.sup.Stage(rollback)
	h.sup.Stage(stale)
	h.sup.mu.Lock()
	if h.sup.staged == nil || h.sup.staged.Version != rollback.Version {
		h.sup.mu.Unlock()
		t.Fatal("stale Stage replaced rollback")
	}
	h.sup.mu.Unlock()
	mu.Lock()
	valid = ""
	mu.Unlock()
	_ = n.Stop(ctx)
	h.waitFor("stale staged release discarded", func() bool { return !h.sup.Pending() })
	if h.eventCount("running 1.1.0") != 0 || h.eventCount("running 1.2.0") != 0 {
		t.Fatal("stale candidate switched")
	}
}

func TestSupervisorPackageFailureClassification(t *testing.T) {
	h := newSupHarness(t, 10*time.Millisecond)
	r := h.release("1.0.0")
	r.Network = "signal"
	err := h.sup.Boot(context.Background(), r)
	if !errors.Is(err, pkg.ErrBad) || !errors.Is(err, ErrPluginFailed) {
		t.Fatalf("bind failure classification: %v", err)
	}
}

func TestSupervisorStagedRollbackRetriesWithBackoff(t *testing.T) {
	for _, failures := range []int{1, 3} {
		t.Run(fmt.Sprint(failures), func(t *testing.T) {
			ctx := context.Background()
			h := newSupHarness(t, 40*time.Millisecond)
			h.sup.opts.StillStaged = func(r Release) bool { return r.Version == "1.1.0" }
			current, rollback := h.release("1.0.0"), h.release("1.1.0")
			if err := h.sup.Boot(ctx, current); err != nil {
				t.Fatal(err)
			}
			n := h.sup.Network()
			_ = n.Start(ctx, nil, nil)
			h.setBad(current.Version)
			h.setFailInits(failures)
			h.sup.Stage(rollback)
			start := time.Now()
			_ = n.Stop(ctx)
			h.waitFor("rollback launched", func() bool { return h.eventCount("running 1.1.0") == 1 })
			if h.eventCount("failed 1.1.0") != failures {
				t.Fatalf("unexpected failure count: %d", h.eventCount("failed 1.1.0"))
			}
			if time.Since(start) < 40*time.Millisecond*time.Duration(failures) {
				t.Fatal("rollback retried without backoff")
			}
		})
	}
}

func TestSupervisorLocalRollbackFailureWaitsForBackoff(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 300*time.Millisecond)
	h.sup.opts.StillStaged = func(r Release) bool { return r.Version == "1.1.0" }
	current, rollback := h.release("1.0.0"), h.release("1.1.0")
	if err := h.sup.Boot(ctx, current); err != nil {
		t.Fatal(err)
	}
	n := h.sup.Network()
	_ = n.Start(ctx, nil, nil)
	h.setBad(current.Version)
	h.setFailLaunch(1, errors.New("fork failed"))
	h.sup.Stage(rollback)
	_ = n.Stop(ctx)
	h.waitFor("local failure", func() bool { return h.eventCount("failed 1.1.0") == 1 })
	if errors.Is(h.lastError(), ErrPluginFailed) {
		t.Fatal("fork failure is local")
	}
	// An unrelated wake and a duplicate session end must not accelerate the retry.
	h.sup.call(func() {
		h.sup.applyIdle()
		w := n.(*sessionNetwork)
		h.sup.sessionEnded(w.ad, w.gen)
	})
	if h.procCount() != 1 || !h.sup.Pending() {
		t.Fatal("retry ran before its backoff")
	}
	h.waitFor("rollback retried", func() bool { return h.eventCount("running 1.1.0") == 1 })
}

func TestSupervisorProgramFormatFailureIsPluginFailure(t *testing.T) {
	h := newSupHarness(t, 10*time.Millisecond)
	h.setFailLaunch(1, fmt.Errorf("exec: %w", launch.ErrProgramFormat))
	err := h.sup.Boot(context.Background(), h.release("1.0.0"))
	if !errors.Is(err, ErrPluginFailed) || !errors.Is(err, launch.ErrProgramFormat) {
		t.Fatalf("program format classification: %v", err)
	}
}

func TestSupervisorCloseCapturedRunIgnoresReplacement(t *testing.T) {
	ctx := context.Background()
	h := newSupHarness(t, 10*time.Millisecond)
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	n := h.sup.Network()
	_ = n.Start(ctx, nil, nil)
	gate := make(chan struct{})
	h.mu.Lock()
	h.closeHold = gate
	h.mu.Unlock()
	result := make(chan error, 1)
	go func() { result <- h.sup.CloseDatabase(ctx, wire.StoreKindAccount, "acct-1") }()
	h.waitFor("old close request", func() bool { return h.proc(0).hasCall(wire.MStoreClose) })
	// The old holder exits while the close is in flight; a staged replacement becomes current.
	h.sup.Stage(h.release("1.1.0"))
	_ = n.Stop(ctx)
	h.waitFor("replacement", func() bool { return h.eventCount("running 1.1.0") == 1 })
	close(gate)
	select {
	case err := <-result:
		if err != nil {
			t.Fatalf("close waited for replacement: %v", err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("close waited for replacement")
	}
	if h.proc(1).ended() {
		t.Fatal("replacement did not remain alive")
	}
}

func TestSupervisorCloseUsesAggregateDeadline(t *testing.T) {
	h := newSupHarness(t, time.Hour)
	ctx := context.Background()
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	_ = h.sup.Network().Start(ctx, nil, nil)
	hold := h.holdExit()
	defer close(hold)
	expired, cancel := context.WithCancel(ctx)
	cancel()
	end := time.Now().Add(200 * time.Millisecond)
	expired = network.WithCloseDeadline(expired, end)
	err := h.sup.CloseDatabase(expired, wire.StoreKindAccount, "acct-1")
	if !errors.Is(err, network.ErrCloseUnconfirmed) {
		t.Fatalf("close error = %v", err)
	}
	if time.Now().After(end.Add(time.Second)) {
		t.Fatal("close exceeded the aggregate deadline")
	}
}

func TestSupervisorSequentialClosesShareAggregateDeadline(t *testing.T) {
	h := newSupHarness(t, time.Hour)
	ctx := context.Background()
	if err := h.sup.Boot(ctx, h.release("1.0.0")); err != nil {
		t.Fatal(err)
	}
	_ = h.sup.Network().Start(ctx, nil, nil)
	gate := make(chan struct{})
	h.mu.Lock()
	h.closeHold = gate
	h.mu.Unlock()
	end := time.Now().Add(300 * time.Millisecond)
	ctx = network.WithCloseDeadline(ctx, end)
	go func() {
		time.Sleep(100 * time.Millisecond)
		close(gate)
	}()
	if err := h.sup.CloseDatabase(ctx, wire.StoreKindAccount, "acct-1"); err != nil {
		t.Fatal(err)
	}
	hold := h.holdExit()
	defer close(hold)
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	err := h.sup.CloseDatabase(cancelled, wire.StoreKindPending, "0b7a9c4e-6f3d-4a51-8e2b-1c9d7f6e5a41")
	if !errors.Is(err, network.ErrCloseUnconfirmed) {
		t.Fatalf("second close error = %v", err)
	}
	if time.Now().After(end.Add(time.Second)) {
		t.Fatal("sequential closes exceeded the aggregate deadline")
	}
}
