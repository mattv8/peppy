//go:build linux

package integration

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/plugin/host"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/source"
	"github.com/mattv8/peppy/services/connector/bridge/server"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

const (
	// awaitTimeout bounds every wait for a frame or a process change.
	awaitTimeout = 15 * time.Second
	// settleTime lets a relaunched plugin finish init and start after its pid appears. The worker
	// never sees those steps, so the tests wait a fixed moment instead.
	settleTime    = time.Second
	bootTokenName = "boot-token"
)

// bridge is one bridge instance: its state, plugin folder and sockets. A test runs the host with
// open and run (start does both); stopHost ends it, and a later open on the same state directory
// restarts the bridge over the same files.
type bridge struct {
	t           *testing.T
	state       string // real path of the state directory (0700)
	pluginDir   string
	pluginsFile string
	socket      string
	tokenDir    string
	key         []byte // the worker store key; the same bytes go to every hello
	logs        *logSink

	// Host options set by useHub; nil keeps the defaults.
	client *source.Client
	now    func() time.Time

	// Running host, set by open.
	h          *host.Host
	srv        *server.Server
	ctx        context.Context
	cancel     context.CancelFunc
	serveDone  chan struct{}
	runDone    chan struct{}
	runStarted bool
	workers    []*worker
}

// newBridge prepares the directories, the plugin folder with the fake package, and plugins.json.
func newBridge(t *testing.T) *bridge {
	t.Helper()
	state, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	pluginDir := t.TempDir()
	if err := os.WriteFile(filepath.Join(pluginDir, pluginFile), fakePackage, 0o644); err != nil {
		t.Fatal(err)
	}
	sum := sha256.Sum256(fakePackage)
	config, err := json.Marshal(map[string]any{
		"schema":  1,
		"plugins": []map[string]string{{"file": pluginFile, "sha256": hex.EncodeToString(sum[:])}},
	})
	if err != nil {
		t.Fatal(err)
	}
	pluginsFile := filepath.Join(pluginDir, "plugins.json")
	if err := os.WriteFile(pluginsFile, config, 0o644); err != nil {
		t.Fatal(err)
	}
	key := make([]byte, 32)
	if _, err := rand.Read(key); err != nil {
		t.Fatal(err)
	}
	socketDir := makeSocketDir(t)
	return &bridge{
		t:           t,
		state:       state,
		pluginDir:   pluginDir,
		pluginsFile: pluginsFile,
		socket:      filepath.Join(socketDir, "bridge.sock"),
		tokenDir:    makeSocketDir(t),
		key:         key,
	}
}

// makeSocketDir makes a short directory under /tmp (socket paths are length-limited) with the
// server rig's mode, 0750.
func makeSocketDir(t *testing.T) string {
	t.Helper()
	dir, err := os.MkdirTemp("/tmp", "pint")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	if err := os.Chmod(dir, 0o750); err != nil {
		t.Fatal(err)
	}
	return dir
}

// start opens the host and server and runs the host's Run loop, as main.go wires them.
func (b *bridge) start(t *testing.T) {
	t.Helper()
	b.open(t)
	b.run()
}

// open runs host.New, checks that the plugin booted, and serves the socket. The Run loop does not
// start until run, so a test can connect a worker first.
func (b *bridge) open(t *testing.T) {
	t.Helper()
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	if b.logs == nil {
		b.logs = &logSink{t: t}
		// Registered first, so it runs last: log output stops only after every process has ended.
		t.Cleanup(b.logs.finish)
		t.Cleanup(b.stopHost)
	}

	ctx, cancel := context.WithCancel(context.Background())
	h, err := host.New(ctx, host.Options{
		PluginDir:   filepath.Dir(b.pluginsFile),
		PluginsFile: b.pluginsFile,
		StateDir:    b.state,
		Executable:  exe,
		Logf:        b.logs.logf,
		Client:      b.client,
		Now:         b.now,
	})
	if err != nil {
		cancel()
		t.Fatalf("host.New: %v", err)
	}
	if h == nil {
		cancel()
		t.Fatal("host.New returned no host for a plugins file that lists a plugin")
	}
	if n := len(h.Networks()); n != 1 {
		cancel()
		t.Fatalf("the plugin did not boot: %d networks; see the plugin log", n)
	}
	srv, err := server.New(server.Config{
		SocketPath:    b.socket,
		TokenDir:      b.tokenDir,
		PeerUID:       uint32(os.Geteuid()),
		BridgeVersion: "test",
		NetworkList:   h.Networks,
		OpenStores:    b.openStores(h),
	})
	if err != nil {
		cancel()
		t.Fatalf("server.New: %v", err)
	}
	b.h, b.srv, b.ctx, b.cancel = h, srv, ctx, cancel
	b.serveDone = make(chan struct{})
	go func() {
		defer close(b.serveDone)
		_ = srv.Serve(ctx)
	}()
}

// run starts the host's Run loop on the open host.
func (b *bridge) run() {
	b.runDone = make(chan struct{})
	b.runStarted = true
	h, srv, ctx, done := b.h, b.srv, b.ctx, b.runDone
	go func() {
		defer close(done)
		h.Run(ctx, srv)
	}()
}

// stopHost ends the connected workers, cancels the host, waits for its loops, and closes it. It is
// idempotent; cleanup calls it.
func (b *bridge) stopHost() {
	if b.h == nil {
		return
	}
	for _, w := range b.workers {
		w.close()
	}
	b.workers = nil
	b.cancel()
	<-b.serveDone
	if b.runStarted {
		<-b.runDone
	}
	_ = b.h.Close()
	_ = b.srv.Close()
	b.h, b.srv, b.runStarted = nil, nil, false
}

// openStores mirrors openStores in cmd/peppy-connector-bridge/main.go: the host database, the
// account stores under the state directory, and the host's routing store for plugin networks.
func (b *bridge) openStores(h *host.Host) func([]byte) (server.Stores, error) {
	return func(key []byte) (server.Stores, error) {
		keyring := store.NewKeyring(key)
		hostDB, err := store.OpenHostDB(b.state, keyring)
		if err != nil {
			_ = keyring.Close()
			return server.Stores{}, err
		}
		accounts, err := store.OpenAccounts(b.state, keyring)
		if err != nil {
			_ = hostDB.Close()
			_ = keyring.Close()
			return server.Stores{}, err
		}
		routing := h.RoutingStore(accounts, keyring)
		return server.Stores{
			Host:     hostDB,
			Accounts: routing,
			Close: func() error {
				var closeErr error
				if closer, ok := accounts.(io.Closer); ok {
					closeErr = closer.Close()
				}
				return errors.Join(routing.Close(), closeErr, hostDB.Close(), keyring.Close())
			},
		}, nil
	}
}

// seedLegacyIndex writes the account index the 0.1.0 image kept in the state directory root,
// under the same store key. accounts is the legacy account list: the fake network reads it at Start.
func (b *bridge) seedLegacyIndex(accounts map[string]string) {
	b.t.Helper()
	keyring := store.NewKeyring(append([]byte(nil), b.key...))
	legacy, err := store.OpenAccounts(b.state, keyring)
	if err != nil {
		b.t.Fatal(err)
	}
	index, err := legacy.OpenAccount(context.Background(), fakeNetwork, "_index")
	if err != nil {
		b.t.Fatal(err)
	}
	if _, err := index.Exec(`CREATE TABLE IF NOT EXISTS accounts (id TEXT PRIMARY KEY, display_name TEXT NOT NULL)`); err != nil {
		b.t.Fatal(err)
	}
	for id, name := range accounts {
		if _, err := index.Exec(`INSERT INTO accounts (id, display_name) VALUES (?, ?)`, id, name); err != nil {
			b.t.Fatal(err)
		}
	}
	if closer, ok := legacy.(io.Closer); ok {
		if err := closer.Close(); err != nil {
			b.t.Fatal(err)
		}
	}
	if err := keyring.Close(); err != nil {
		b.t.Fatal(err)
	}
}

// dbFile names an account database the way store does: kind, then a hash of kind, network and id.
// The tests check these names, so a naming change fails them loudly.
func dbFile(kind, network, id string) string {
	sum := sha256.Sum256([]byte(kind + "\x00" + network + "\x00" + id))
	return kind + "-" + hex.EncodeToString(sum[:]) + ".db"
}

func (b *bridge) pluginRoot() string {
	return filepath.Join(b.state, "plugins", pluginID)
}

func (b *bridge) accountsDir() string {
	return filepath.Join(b.pluginRoot(), "accounts")
}

// runPrefix is where the launcher extracts each launch's program.
func (b *bridge) runPrefix() string {
	return filepath.Join(b.pluginRoot(), "run") + string(filepath.Separator)
}

// pluginPIDs lists the test process's children whose argv[0] lies under the run directory, which
// is the plugin process. The launcher execs the program with the extracted path as argv[0]. The
// test reads /proc/<pid>/cmdline rather than /proc/<pid>/exe: the SDK makes the plugin
// non-dumpable (spec §7, §10), which blocks reading exe even for root.
func (b *bridge) pluginPIDs() []int {
	entries, err := os.ReadDir("/proc")
	if err != nil {
		b.t.Fatal(err)
	}
	self := os.Getpid()
	var pids []int
	for _, entry := range entries {
		pid, err := strconv.Atoi(entry.Name())
		if err != nil {
			continue
		}
		if ppid, ok := parentPID(pid); !ok || ppid != self {
			continue
		}
		argv0, ok := firstArgument(pid)
		if !ok || !strings.HasPrefix(argv0, b.runPrefix()) {
			continue
		}
		pids = append(pids, pid)
	}
	return pids
}

// firstArgument returns argv[0] of pid from /proc/<pid>/cmdline, or false when it cannot be read
// (a zombie has an empty cmdline).
func firstArgument(pid int) (string, bool) {
	data, err := os.ReadFile(filepath.Join("/proc", strconv.Itoa(pid), "cmdline"))
	if err != nil {
		return "", false
	}
	argv0, _, _ := bytes.Cut(data, []byte{0})
	return string(argv0), len(argv0) > 0
}

// parentPID reads the ppid field of /proc/<pid>/stat. The command name may hold spaces and
// parentheses, so the fields are read after the last ')'.
func parentPID(pid int) (int, bool) {
	data, err := os.ReadFile(filepath.Join("/proc", strconv.Itoa(pid), "stat"))
	if err != nil {
		return 0, false
	}
	end := bytes.LastIndexByte(data, ')')
	if end < 0 {
		return 0, false
	}
	fields := strings.Fields(string(data[end+1:]))
	if len(fields) < 2 {
		return 0, false
	}
	ppid, err := strconv.Atoi(fields[1])
	return ppid, err == nil
}

// currentPlugin returns the one live plugin process, waiting for it to appear.
func (b *bridge) currentPlugin() int {
	b.t.Helper()
	deadline := time.Now().Add(awaitTimeout)
	for time.Now().Before(deadline) {
		if pids := b.pluginPIDs(); len(pids) == 1 {
			return pids[0]
		}
		time.Sleep(20 * time.Millisecond)
	}
	b.t.Fatalf("no single plugin process; children: %v", b.pluginPIDs())
	return 0
}

// waitNewPlugin waits for a plugin process other than old and returns its pid.
func (b *bridge) waitNewPlugin(old int) int {
	b.t.Helper()
	deadline := time.Now().Add(awaitTimeout)
	for time.Now().Before(deadline) {
		for _, pid := range b.pluginPIDs() {
			if pid != old {
				return pid
			}
		}
		time.Sleep(20 * time.Millisecond)
	}
	b.t.Fatalf("no plugin process other than %d appeared", old)
	return 0
}

// waitGone waits until pid is no longer a plugin process.
func (b *bridge) waitGone(pid int) {
	b.t.Helper()
	deadline := time.Now().Add(awaitTimeout)
	for time.Now().Before(deadline) {
		if !slicesContains(b.pluginPIDs(), pid) {
			return
		}
		time.Sleep(20 * time.Millisecond)
	}
	b.t.Fatalf("plugin process %d is still running", pid)
}

// endSession closes the worker connection, then waits for the bridge to end the session's
// process and launch a fresh one (spec §7). It returns the fresh pid.
func (b *bridge) endSession(w *worker) int {
	b.t.Helper()
	old := b.currentPlugin()
	w.close()
	fresh := b.waitNewPlugin(old)
	b.waitGone(old)
	time.Sleep(settleTime)
	return fresh
}

func slicesContains(pids []int, pid int) bool {
	for _, p := range pids {
		if p == pid {
			return true
		}
	}
	return false
}

// kill sends SIGKILL to pid.
func kill(t *testing.T, pid int) {
	t.Helper()
	if err := syscall.Kill(pid, syscall.SIGKILL); err != nil {
		t.Fatalf("kill %d: %v", pid, err)
	}
}

// logSink forwards the host's log lines to the test. It goes silent once the test has finished
// its cleanups, and it reports a plugin that could not install the filesystem fence when the
// environment expects one.
type logSink struct {
	t            *testing.T
	mu           sync.Mutex
	done         bool
	fenceMissing string
}

func (l *logSink) logf(format string, args ...any) {
	msg := fmt.Sprintf(format, args...)
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.done {
		return
	}
	if strings.Contains(msg, "fence unavailable") && l.fenceMissing == "" {
		l.fenceMissing = msg
	}
	l.t.Logf("%s", msg)
}

func (l *logSink) finish() {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.done = true
	if l.fenceMissing != "" && os.Getenv(expectLandlock) == "1" {
		l.t.Errorf("%s=1 but the plugin ran without the filesystem fence: %s", expectLandlock, l.fenceMissing)
	}
}

// fileExists reports whether path exists; any error other than not-exist fails the test.
func fileExists(t *testing.T, path string) bool {
	t.Helper()
	_, err := os.Stat(path)
	if err == nil {
		return true
	}
	if errors.Is(err, os.ErrNotExist) {
		return false
	}
	t.Fatal(err)
	return false
}
