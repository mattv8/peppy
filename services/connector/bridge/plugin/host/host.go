package host

import (
	"context"
	"errors"
	"fmt"
	"io/fs"
	"log"
	"math/rand/v2"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/launch"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/source"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/wire"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

const (
	pluginsSubdir      = "plugins"
	hostAccountsSubdir = "accounts"

	bootAttempt    = 30 * time.Second // one initial boot attempt
	installAttempt = 5 * time.Minute  // one update check, retried first install or check budget
	updatePeriod   = 6 * time.Hour
	jitterSpan     = time.Hour // updates are spread by ±30 min
	firstRetry     = 5 * time.Minute
	maxRetry       = 6 * time.Hour
	defaultTick    = 30 * time.Second
	coolDown       = 2 * time.Minute
	forcedSwitch   = 6 * time.Hour
	maxWorkers     = 2 // concurrent update checks and first-install retries
	clientAgent    = "peppy-connector-bridge"
)

// acquireBudget bounds one Networks call in total. A supervisor that does not yield in time is left
// out of that session's list. Tests shorten it.
var acquireBudget = 10 * time.Second

// errNetworkTaken means the plugin's network was reserved by an earlier entry.
var errNetworkTaken = errors.New("network already served by another plugin")

// errNetworkMismatch means the release served a network other than the one reserved for the plugin.
var errNetworkMismatch = errors.New("network differs from the one reserved for this plugin")

// fenceMissing is the log text for a plugin left out because the Landlock fence is unavailable.
const fenceMissing = "plugins need the Linux Landlock filesystem fence (%s); see the connector README"

// Options configures New.
type Options struct {
	PluginDir, PluginsFile, StateDir, Executable string
	Logf                                         func(format string, args ...any) // nil → log.Printf

	// Test-only: Client and Now replace the defaults for the update source and the clock.
	Client *source.Client   // nil → source.NewClient with the bridge user agent
	Now    func() time.Time // nil → time.Now
}

// Boundary is the server surface the host uses to switch plugin versions at a session boundary.
// EndSessionIfQuiet ends the session only when it is quiet; EndSession ends it regardless and is
// used once a switch has waited six hours.
type Boundary interface {
	EndSessionIfQuiet() bool
	EndSession() bool
}

// testHooks are the unexported seams tests use. New passes the zero value.
type testHooks struct {
	startProcess func(ProcessSpec) (Proc, error) // nil → StartProcess
	tick         time.Duration                   // zero → 30 s
	jitter       func() time.Duration            // nil → a random offset in ±30 min
	probeFence   func() launch.FenceStatus       // nil → launch.ProbeFence
}

// Host runs the plugins listed in plugins.json. Its shared state is guarded by mu. The boundary
// fields are touched only by the Run goroutine.
type Host struct {
	logf         func(format string, args ...any)
	now          func() time.Time
	tick         time.Duration
	jitter       func() time.Duration
	pluginDir    string
	stateDir     string
	executable   string
	client       *source.Client
	startProcess func(ProcessSpec) (Proc, error)

	closed    atomic.Bool
	closeOnce sync.Once
	closeErr  error

	mu       sync.Mutex
	plugins  []*plugin
	networks map[string]*plugin // network id → the plugin that holds it
	served   []servedPlugin     // the snapshot the last Networks call served; RoutingStore reads it

	ids map[string]bool // New only: plugin ids already reserved

	// Run goroutine only.
	needSince time.Time
	coolUntil time.Time
}

// servedPlugin is one plugin in the last Networks snapshot: the network it served and the
// generation of the adapter it reserved.
type servedPlugin struct {
	p       *plugin
	network string
	gen     uint64
}

// plugin is one admitted plugins.json entry. Its supervisor owns the process. url is nil for a
// file source and is set before the first boot. A plugin is added when admitted and removed when
// it is left out. active is set once a release runs; the url hooks act only from then on, so the
// initial boot is handled by bootURL and activate alone.
type plugin struct {
	id  string
	dir string
	sup *Supervisor
	url *URLSource

	active atomic.Bool

	network string // guarded by Host.mu

	mu         sync.Mutex // guards the schedule and busy
	busy       bool       // an update check or first-install retry is running
	nextCheck  time.Time  // zero: due at once
	retryAt    time.Time
	retryDelay time.Duration
}

// New reads plugins.json and boots every plugin it lists. It returns (nil, nil) when the file does
// not exist or lists no plugins. A file it cannot read or parse is an error, so the bridge refuses
// to start. Plugins that cannot be admitted or booted are left out and logged.
func New(ctx context.Context, o Options) (*Host, error) {
	return newHost(ctx, o, testHooks{})
}

func newHost(ctx context.Context, o Options, th testHooks) (*Host, error) {
	if _, err := os.Stat(o.PluginsFile); errors.Is(err, fs.ErrNotExist) {
		return nil, nil
	} else if err != nil {
		return nil, err
	}
	cfg, err := source.LoadConfig(o.PluginsFile, o.PluginDir)
	if err != nil {
		return nil, err
	}
	h := newHostFrom(o, th)
	if len(cfg.Plugins) == 0 {
		h.logf("plugins file lists no plugins")
		return nil, nil
	}
	h.warnWritableAnchors(o, cfg)

	probe := th.probeFence
	if probe == nil {
		probe = launch.ProbeFence
	}
	fence := probe()
	if fence.Applied {
		h.logf("plugin fence: Landlock ABI %d", fence.ABI)
	} else {
		h.logf("plugin fence unavailable: %s", fence.Reason)
	}
	for _, e := range cfg.Plugins {
		switch {
		case !fence.Applied:
			h.logf("plugin %s: left out: %s", entryName(e), fmt.Sprintf(fenceMissing, fence.Reason))
		case e.IsURL():
			h.loadURL(ctx, e)
		default:
			h.loadFile(ctx, e)
		}
	}
	return h, nil
}

// entryName names a plugins.json entry in a log line: its id for a url source, else its file.
func entryName(e source.Entry) string {
	if e.IsURL() {
		return e.ID
	}
	return e.File
}

// warnWritableAnchors logs once per trust-anchor file the bridge can write: plugins.json and each
// url entry's publisher key. It only warns; the bridge still runs.
func (h *Host) warnWritableAnchors(o Options, cfg source.Config) {
	h.warnIfWritable(o.PluginsFile, "plugins.json")
	seen := map[string]bool{}
	for _, e := range cfg.Plugins {
		if !e.IsURL() || seen[e.PublisherKey] {
			continue
		}
		seen[e.PublisherKey] = true
		h.warnIfWritable(filepath.Join(o.PluginDir, e.PublisherKey), "publisher key "+e.PublisherKey)
	}
}

// warnIfWritable logs a warning when path is writable by the bridge's effective UID (owner write
// bit) or by its group or the world.
func (h *Host) warnIfWritable(path, label string) {
	info, err := os.Stat(path)
	if err != nil {
		return
	}
	mode := info.Mode().Perm()
	writable := mode&0o022 != 0
	if st, ok := info.Sys().(*syscall.Stat_t); ok && int(st.Uid) == os.Geteuid() && mode&0o200 != 0 {
		writable = true
	}
	if writable {
		h.logf("%s is writable by the bridge; mount the plugin folder read-only", label)
	}
}

func newHostFrom(o Options, th testHooks) *Host {
	h := &Host{
		logf:         o.Logf,
		now:          o.Now,
		tick:         th.tick,
		jitter:       th.jitter,
		pluginDir:    o.PluginDir,
		stateDir:     o.StateDir,
		executable:   o.Executable,
		client:       o.Client,
		startProcess: th.startProcess,
		networks:     map[string]*plugin{},
		ids:          map[string]bool{},
	}
	if h.logf == nil {
		h.logf = log.Printf
	}
	if h.now == nil {
		h.now = time.Now
	}
	if h.tick <= 0 {
		h.tick = defaultTick
	}
	if h.jitter == nil {
		h.jitter = defaultJitter
	}
	if h.client == nil {
		h.client = source.NewClient(source.ClientOptions{UserAgent: clientAgent})
	}
	return h
}

// defaultJitter returns a random offset in [-30 min, +30 min).
func defaultJitter() time.Duration {
	return rand.N(jitterSpan) - jitterSpan/2
}

// loadFile admits one file source and boots it. Its network is the one its manifest names; it is
// reserved before the boot. A file source has no updater.
func (h *Host) loadFile(ctx context.Context, e source.Entry) {
	r, err := ResolveFile(e, h.pluginDir)
	if err != nil {
		h.logf("plugin %s: left out: %s", e.File, reason(err))
		return
	}
	if err := h.reserveID(r.PluginID); err != nil {
		h.logf("plugin %s: left out: %s", r.PluginID, reason(err))
		return
	}
	if h.networkTaken(r.Network) {
		h.logf("plugin %s: left out: %s", r.PluginID, reason(errNetworkTaken))
		return
	}
	p := h.addPlugin(r.PluginID, nil)
	h.setNetwork(p, r.Network)
	bootCtx, cancel := context.WithTimeout(ctx, bootAttempt)
	err = p.sup.Boot(bootCtx, r)
	cancel()
	if err != nil {
		h.logf("plugin %s: left out: %s", r.PluginID, reason(err))
		h.drop(p)
		return
	}
	h.activate(p, r)
}

// loadURL admits one url source. Its network is reserved from the entry before anything is
// downloaded, so a clash leaves the later entry out with no network access. A source with no
// bootable release stays waiting for its first install; Run retries it.
func (h *Host) loadURL(ctx context.Context, e source.Entry) {
	if err := h.reserveID(e.ID); err != nil {
		h.logf("plugin %s: left out: %s", e.ID, reason(err))
		return
	}
	if h.networkTaken(e.Network) {
		h.logf("plugin %s: left out: %s", e.ID, reason(errNetworkTaken))
		return
	}
	u, err := h.newURLSource(e)
	if err != nil {
		h.logf("plugin %s: left out: %s", e.ID, reason(err))
		return
	}
	p := h.addPlugin(e.ID, u)
	h.setNetwork(p, e.Network)
	r, err := h.bootURL(ctx, p, bootAttempt)
	switch {
	case err == nil:
		h.activate(p, r)
	case errors.Is(err, errNetworkMismatch):
		h.logf("plugin %s: left out: %s", e.ID, reason(err))
		h.drop(p)
	default:
		h.logf("plugin %s: waiting for first install: %s", e.ID, reason(err))
		p.mu.Lock()
		p.scheduleRetryLocked(h.now())
		p.mu.Unlock()
	}
}

// reserveID checks a plugin id and reserves it. Only New calls it.
func (h *Host) reserveID(id string) error {
	if !validPluginID(id) {
		return fmt.Errorf("plugin id %q is not allowed", id)
	}
	if h.ids[id] {
		return errors.New("duplicate plugin id")
	}
	h.ids[id] = true
	return nil
}

// newURLSource builds the update source of a url entry. Its probe reaches the plugin's supervisor
// through the plugin, which is only probed after addPlugin has set it.
func (h *Host) newURLSource(e source.Entry) (*URLSource, error) {
	return NewURLSource(URLOptions{
		Entry:     e,
		PluginDir: h.pluginDir,
		StateDir:  filepath.Join(h.stateDir, pluginsSubdir, e.ID),
		Client:    h.client,
		Probe:     h.probeOf(e.ID),
		Now:       h.now,
		Logf:      h.logf,
	})
}

// probeOf returns the dry-run check for plugin id. It looks the plugin up when it runs, so the
// source can be built before the plugin exists.
func (h *Host) probeOf(id string) func(ctx context.Context, r Release) error {
	return func(ctx context.Context, r Release) error {
		p := h.find(id)
		if p == nil {
			return errSupervisorClosed
		}
		return p.sup.Probe(ctx, r)
	}
}

// find returns the admitted plugin with id, or nil.
func (h *Host) find(id string) *plugin {
	h.mu.Lock()
	defer h.mu.Unlock()
	for _, p := range h.plugins {
		if p.id == id {
			return p
		}
	}
	return nil
}

// addPlugin creates a plugin and its supervisor, and adds the plugin to the list. u is the source
// of a url plugin, or nil for a file source. The hooks of a url plugin act only once the plugin
// is active; Launched and Eligible always forward.
func (h *Host) addPlugin(id string, u *URLSource) *plugin {
	p := &plugin{id: id, dir: filepath.Join(h.stateDir, pluginsSubdir, id), url: u, retryDelay: firstRetry}
	o := SupervisorOptions{
		PluginID:     id,
		Executable:   h.executable,
		StateDir:     p.dir,
		Logf:         h.logf,
		StartProcess: h.startProcess,
	}
	if u != nil {
		h.attachHooks(p, u, &o)
	}
	p.sup = NewSupervisor(o)
	h.mu.Lock()
	h.plugins = append(h.plugins, p)
	h.mu.Unlock()
	return p
}

// attachHooks wires the supervisor hooks of a url plugin to its source.
func (h *Host) attachHooks(p *plugin, u *URLSource, o *SupervisorOptions) {
	o.OnLaunched = func(Release) {
		if p.active.Load() {
			u.Launched()
		}
	}
	o.Eligible = func(r Release) bool { return u.Eligible(r.Version) }
	// A stage the source no longer holds (a rollback superseded it) is dropped by the supervisor.
	o.StillStaged = func(r Release) bool { return u.IsStaged(r.Version) }
	o.OnRunning = func(r Release) {
		// The reservation stays authoritative: a switch to another network is left out by servedNetwork.
		if p.active.Load() {
			u.Activated(r)
		}
	}
	o.OnSessionStarted = func(Release) {
		if p.active.Load() {
			u.SessionStarted()
		}
	}
	o.OnExit = func(Release) {
		if !p.active.Load() {
			return
		}
		if lr, ok := u.Exited(); ok {
			p.sup.Stage(lr)
		}
	}
	o.OnFailed = func(r Release, err error) {
		if !p.active.Load() {
			return
		}
		if errors.Is(err, ErrPluginFailed) {
			if lr, ok := u.Failed(r.Version); ok {
				p.sup.Stage(lr)
			}
			return
		}
		// A local failure (fork, disk, launcher setup) is not the version's fault: settle the
		// candidate without banning it. A superseded rollback it returns is staged like any other.
		h.abandon(p, r.Version)
		h.logf("plugin %s: local: %s", p.id, reason(err))
	}
}

// bootURL resolves the url plugin's current release and boots it. A plugin-caused boot failure
// marks that version bad (through Failed) and boots the last good release once, when there is
// one. A local failure is returned as it is and does not mark anything. errNetworkTaken means
// another plugin holds the network. A failed boot caused by the parent context ending is not
// marked bad.
func (h *Host) bootURL(ctx context.Context, p *plugin, attempt time.Duration) (Release, error) {
	r, err := currentWithin(ctx, p.url, attempt)
	if err != nil {
		return Release{}, err
	}
	want := h.networkOf(p)
	if r.Network != want {
		h.abandon(p, r.Version)
		return Release{}, errNetworkMismatch
	}
	err = bootWithin(ctx, attempt, p.sup, r)
	if err == nil {
		return r, nil
	}
	if ctx.Err() != nil || !errors.Is(err, ErrPluginFailed) {
		// A local failure, or a boot cut short by shutdown: the candidate is not bad, so release it.
		h.abandon(p, r.Version)
		return Release{}, err
	}
	lr, ok := p.url.Failed(r.Version)
	if !ok {
		return Release{}, err
	}
	if lr.Network != want {
		h.abandon(p, lr.Version)
		return Release{}, errNetworkMismatch
	}
	if err := bootWithin(ctx, attempt, p.sup, lr); err != nil {
		if errors.Is(err, ErrPluginFailed) {
			if rb, ok := p.url.Failed(lr.Version); ok {
				p.sup.Stage(rb)
			}
		} else {
			h.abandon(p, lr.Version)
		}
		return Release{}, err
	}
	return lr, nil
}

// abandon settles a candidate that failed for a local reason and stages the superseded rollback
// that Abandoned returns, so the supervisor retries it under its normal backoff.
func (h *Host) abandon(p *plugin, version string) {
	if lr, ok := p.url.Abandoned(version); ok {
		p.sup.Stage(lr)
	}
}

func currentWithin(ctx context.Context, u *URLSource, d time.Duration) (Release, error) {
	c, cancel := context.WithTimeout(ctx, d)
	defer cancel()
	return u.Current(c)
}

func bootWithin(ctx context.Context, d time.Duration, sup *Supervisor, r Release) error {
	c, cancel := context.WithTimeout(ctx, d)
	defer cancel()
	return sup.Boot(c, r)
}

// activate records that p runs release r and makes its hooks act. For a url plugin, the source
// hears about the release here, because the hooks were inert during the boot.
func (h *Host) activate(p *plugin, r Release) {
	if p.url != nil && !p.active.Load() {
		p.url.Activated(r)
	}
	h.setNetwork(p, r.Network)
	p.active.Store(true)
}

// drop removes a plugin that was left out and closes its supervisor.
func (h *Host) drop(p *plugin) {
	h.mu.Lock()
	h.plugins = slices.DeleteFunc(h.plugins, func(q *plugin) bool { return q == p })
	h.mu.Unlock()
	h.setNetwork(p, "")
	_ = p.sup.Close()
}

// setNetwork records the network p serves. An empty network clears p's entry.
func (h *Host) setNetwork(p *plugin, network string) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if p.network != "" && h.networks[p.network] == p {
		delete(h.networks, p.network)
	}
	p.network = network
	if network != "" {
		h.networks[network] = p
	}
}

// networkTaken reports whether an admitted plugin has reserved network.
func (h *Host) networkTaken(network string) bool {
	h.mu.Lock()
	defer h.mu.Unlock()
	_, ok := h.networks[network]
	return ok
}

// networkOf returns the network reserved for p.
func (h *Host) networkOf(p *plugin) string {
	h.mu.Lock()
	defer h.mu.Unlock()
	return p.network
}

// servedNetwork returns p's current network when it is the one reserved for p, else nil. A
// release that serves another network is left out of the served list.
func (h *Host) servedNetwork(p *plugin) network.Network {
	n := p.sup.Network()
	if n == nil || n.Descriptor().ID != h.networkOf(p) {
		return nil
	}
	return n
}

// scheduleRetryLocked sets the next first-install attempt and doubles the delay, up to maxRetry.
// The caller holds p.mu.
func (p *plugin) scheduleRetryLocked(now time.Time) {
	p.retryAt = now.Add(p.retryDelay)
	p.retryDelay = min(2*p.retryDelay, maxRetry)
}

// Networks returns the networks of the running plugins, sorted by network id. It reserves each
// plugin's current adapter for the session the server is starting. Each Acquire runs in parallel
// under one acquireBudget; a plugin that does not yield in time is left out. The served set and
// generations are recorded for the boundary.
func (h *Host) Networks() []network.Network {
	ctx, cancel := context.WithTimeout(context.Background(), acquireBudget)
	defer cancel()
	plugins := h.snapshot()
	type acquired struct {
		p   *plugin
		n   network.Network
		gen uint64
	}
	results := make([]acquired, len(plugins))
	var wg sync.WaitGroup
	for i, p := range plugins {
		if !p.active.Load() {
			continue
		}
		wg.Add(1)
		go func() {
			defer wg.Done()
			if n := p.sup.Acquire(ctx); n != nil {
				results[i] = acquired{p: p, n: n, gen: p.sup.Generation()}
			}
		}()
	}
	wg.Wait()
	var snapshot []servedPlugin
	var nets []network.Network
	for _, a := range results {
		if a.n == nil {
			continue
		}
		id := a.n.Descriptor().ID
		if id != h.networkOf(a.p) {
			h.logf("plugin %s: left out: %s", a.p.id, reason(errNetworkMismatch))
			continue
		}
		snapshot = append(snapshot, servedPlugin{p: a.p, network: id, gen: a.gen})
		nets = append(nets, a.n)
	}
	h.mu.Lock()
	h.served = snapshot
	h.mu.Unlock()
	slices.SortFunc(nets, func(a, b network.Network) int {
		return strings.Compare(a.Descriptor().ID, b.Descriptor().ID)
	})
	return nets
}

// RoutingStore returns an account store that sends each plugin's network to the plugin's own
// accounts directory and every other network to hostAccounts.
func (h *Host) RoutingStore(hostAccounts network.AccountStore, keyring *store.Keyring) *RoutingStore {
	h.mu.Lock()
	snapshot := slices.Clone(h.served)
	h.mu.Unlock()
	plugins := make([]PluginStore, 0, len(snapshot))
	for _, s := range snapshot {
		plugins = append(plugins, PluginStore{
			Network:     s.network,
			AccountsDir: filepath.Join(s.p.dir, hostAccountsSubdir),
			Closer:      s.p.sup,
		})
	}
	return NewRoutingStore(hostAccounts, h.stateDir, keyring, plugins)
}

// Run makes the boundary decision and applies the periodic work until ctx ends. The boundary
// runs on the tick and never waits on network work. Update checks and first-install retries run
// on separate goroutines, at most maxWorkers at once, each with its own budget. Run returns only
// after those goroutines have finished.
func (h *Host) Run(ctx context.Context, b Boundary) {
	var wg sync.WaitGroup
	defer wg.Wait()
	sem := make(chan struct{}, maxWorkers)
	h.round(ctx, b, sem, &wg)
	t := time.NewTicker(h.tick)
	defer t.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-t.C:
			h.round(ctx, b, sem, &wg)
		}
	}
}

// round starts the due work, makes the boundary decision and ticks each url source. It never
// waits for the work it starts.
func (h *Host) round(ctx context.Context, b Boundary, sem chan struct{}, wg *sync.WaitGroup) {
	if h.closed.Load() || ctx.Err() != nil {
		return
	}
	h.dispatch(ctx, sem, wg)
	h.boundary(b)
	for _, p := range h.snapshot() {
		if p.url != nil {
			p.url.Tick()
		}
	}
}

// dispatch starts a worker for each plugin whose check or first-install retry is due and not
// already running.
func (h *Host) dispatch(ctx context.Context, sem chan struct{}, wg *sync.WaitGroup) {
	now := h.now()
	for _, p := range h.snapshot() {
		if p.url == nil {
			continue
		}
		check, ok := h.claim(p, now)
		if !ok {
			continue
		}
		wg.Add(1)
		go func() {
			defer wg.Done()
			h.work(ctx, sem, p, check)
		}()
	}
}

// claim marks p busy when its check or retry is due, and reports which work to run.
func (h *Host) claim(p *plugin, now time.Time) (check, ok bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.busy {
		return false, false
	}
	if p.active.Load() {
		if now.Before(p.nextCheck) {
			return false, false
		}
		p.nextCheck = now.Add(updatePeriod + h.jitter())
		p.busy = true
		return true, true
	}
	if now.Before(p.retryAt) {
		return false, false
	}
	p.busy = true
	return false, true
}

// work runs one claimed check or retry under the worker limit.
func (h *Host) work(ctx context.Context, sem chan struct{}, p *plugin, check bool) {
	defer func() {
		p.mu.Lock()
		p.busy = false
		p.mu.Unlock()
	}()
	select {
	case sem <- struct{}{}:
	case <-ctx.Done():
		return
	}
	defer func() { <-sem }()
	if check {
		h.checkUpdate(ctx, p)
	} else {
		h.retryInstall(ctx, p)
	}
}

// checkUpdate runs one update check. The source logs its own failures; a staged release switches
// at the next session boundary.
func (h *Host) checkUpdate(ctx context.Context, p *plugin) {
	cctx, cancel := context.WithTimeout(ctx, installAttempt)
	defer cancel()
	if r, staged, err := p.url.Check(cctx); err == nil && staged {
		h.logf("plugin %s: version %s will switch at the next session", p.id, r.Version)
		p.sup.Stage(r)
	}
}

// retryInstall retries a first install. A success joins the plugin at the next session; the
// boundary logic then switches the worker over.
func (h *Host) retryInstall(ctx context.Context, p *plugin) {
	cctx, cancel := context.WithTimeout(ctx, installAttempt)
	defer cancel()
	r, err := h.bootURL(cctx, p, installAttempt)
	switch {
	case err == nil:
		h.activate(p, r)
		p.mu.Lock()
		p.nextCheck = h.now().Add(updatePeriod + h.jitter())
		p.mu.Unlock()
		h.logf("plugin %s: installed version %s; it joins at the next session", p.id, r.Version)
	case errors.Is(err, errNetworkMismatch):
		h.logf("plugin %s: left out: %s", p.id, reason(err))
		h.drop(p)
	default:
		p.mu.Lock()
		p.scheduleRetryLocked(h.now())
		p.mu.Unlock()
	}
}

// boundary ends the session when a plugin switch is needed. The quiet path asks the server to end
// the session only if it is quiet; after six hours of waiting the switch is forced. After a true
// result it waits two minutes.
func (h *Host) boundary(b Boundary) {
	if b == nil {
		return
	}
	now := h.now()
	if !h.switchNeeded() {
		h.needSince = time.Time{}
		return
	}
	if h.needSince.IsZero() {
		h.needSince = now
	}
	if now.Before(h.coolUntil) {
		return
	}
	var ended bool
	if now.Sub(h.needSince) >= forcedSwitch {
		ended = b.EndSession()
	} else {
		ended = b.EndSessionIfQuiet()
	}
	if ended {
		h.coolUntil = now.Add(coolDown)
	}
}

// switchNeeded reports whether a staged release waits, or the running plugins and their
// generations differ from what the last Networks call served.
func (h *Host) switchNeeded() bool {
	h.mu.Lock()
	served := make(map[*plugin]uint64, len(h.served))
	for _, sp := range h.served {
		served[sp.p] = sp.gen
	}
	count := len(h.served)
	h.mu.Unlock()
	live := 0
	for _, p := range h.snapshot() {
		if p.sup.Pending() {
			return true
		}
		if h.servedNetwork(p) == nil {
			continue
		}
		live++
		gen, ok := served[p]
		if !ok || gen != p.sup.Generation() {
			return true
		}
	}
	return live != count
}

func (h *Host) snapshot() []*plugin {
	h.mu.Lock()
	defer h.mu.Unlock()
	return slices.Clone(h.plugins)
}

// reason renders an error for a log line in one bounded line. A plugin-caused failure, or a peer
// error, is reported as its stable category, never its message text.
func reason(err error) string {
	var re *wire.RemoteError
	if errors.Is(err, ErrPluginFailed) || errors.As(err, &re) {
		return failCode(err)
	}
	return sanitize(err)
}

// Close closes every plugin's supervisor. Call it after Run has returned. It is idempotent and
// returns the same result each time.
func (h *Host) Close() error {
	h.closeOnce.Do(func() {
		h.closed.Store(true)
		var errs []error
		for _, p := range h.snapshot() {
			if err := p.sup.Close(); err != nil {
				errs = append(errs, err)
			}
		}
		h.closeErr = errors.Join(errs...)
	})
	return h.closeErr
}
