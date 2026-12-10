package host

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io/fs"
	"log"
	"os"
	"path/filepath"
	"sync"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/launch"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/pkg"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/remote"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/wire"
)

// Proc is one launched plugin process: what the adapter needs, plus Terminate to end it.
type Proc interface {
	remote.Process
	Terminate(grace time.Duration)
}

// SupervisorOptions configures a Supervisor.
type SupervisorOptions struct {
	PluginID   string
	Executable string
	StateDir   string // <state>/plugins/<id>; accounts/, tmp/ and run/ live under it
	Logf       func(format string, args ...any)
	// Hooks; each may be nil and is called from the supervisor's loop without locks held. They must
	// not call Boot, Probe, Acquire or Close, which wait for the loop.
	OnRunning        func(r Release)            // r's process is up and initialised (boot or switch)
	OnLaunched       func(r Release)            // after every successful launch and init (+ start when a session is active): boot, switch, relaunch
	OnSessionStarted func(r Release)            // a session start succeeded on r
	OnExit           func(r Release)            // r's process exited unexpectedly
	OnFailed         func(r Release, err error) // launching r failed: verify, bind, extract, start, init or start
	// Eligible reports whether r may run again after a crash or failure. Nil → always true. When false
	// the supervisor stays down until a staged release replaces r.
	Eligible func(r Release) bool
	// StillStaged validates source ownership of a candidate; nil accepts all releases.
	StillStaged func(r Release) bool
	// Test hooks.
	StartProcess func(ProcessSpec) (Proc, error) // nil → StartProcess
	Backoff      func(attempt int) time.Duration // nil → 1 s doubling to 60 s
}

const (
	attachTimeout   = 30 * time.Second // one relaunch: init, and start and pause in a session
	stableAfter     = 60 * time.Second // a process up this long resets the backoff
	sessionGrace    = 5 * time.Second  // §7: SIGKILL after 5 s
	teardownBudget  = 10 * time.Second // independent wait for ending processes to exit
	maxBackoff      = 60 * time.Second
	defaultRetryMax = 7 // attempts after which the default backoff is capped
)

// reservationTimeout ends an Acquire reservation that no Start claimed. Tests shorten it.
var reservationTimeout = 2 * time.Minute

var (
	errSupervisorClosed = errors.New("plugin supervisor is closed")
	errAlreadyBooted    = errors.New("plugin supervisor is already booted")
)

// running is the process the loop runs, with the release and adapter it serves.
type running struct {
	proc          Proc
	ad            *remote.Network
	rel           Release
	ticket        uint64 // identifies this run; fixed at start
	upAt          time.Time
	intentional   bool // ended by the supervisor; its exit is not a crash
	startReported bool // the refused start was already reported
}

// reservation is an Acquire claim on the current adapter for one session ticket.
type reservation struct {
	gen     uint64
	started bool // guarded by Supervisor.mu: a Start claimed it
	timer   *time.Timer
}

// Supervisor runs one plugin: a fresh process per worker session, restarts after crashes, and
// release switches at session boundaries.
//
// Locking: one loop goroutine runs every process and adapter change and every hook. Public methods
// post closures to it (post never blocks) or wait for them (call). mu guards the state that other
// goroutines read or that Start and Stop change directly: the adapter, the release, the staged
// release, the session ticket, the reservation and the ending processes. The loop owns the rest.
type Supervisor struct {
	opts       SupervisorOptions
	life       context.Context
	cancelLife context.CancelFunc
	quitCh     chan struct{}
	loopDone   chan struct{}
	closeOnce  sync.Once
	wake       chan struct{} // 1-buffered: a queued closure is waiting

	mu          sync.Mutex
	queue       []func()
	closed      bool
	adapter     *remote.Network // the published adapter; nil before a boot
	rel         Release         // the published release
	generation  uint64          // increments whenever the published adapter is replaced
	staged      *Release
	stageGen    uint64
	seq         uint64            // session ticket counter
	live        uint64            // ticket of the session running now; 0 when none
	reservation *reservation      // at most one
	ending      map[Proc]struct{} // processes ended by the supervisor, until their Done
	mirror      *running          // the current run, for other goroutines; its ticket and proc are fixed

	// Loop-owned.
	run        *running
	attempt    int
	retry      *time.Timer
	retryGen   uint64
	retryStage uint64 // staged candidate whose retry must wait for its timer
}

// NewSupervisor creates the state directories, removes leftover run directories from crashed
// launches, and starts the loop.
func NewSupervisor(o SupervisorOptions) *Supervisor {
	if o.Logf == nil {
		o.Logf = log.Printf
	}
	if o.StartProcess == nil {
		o.StartProcess = startProcess
	}
	if o.Backoff == nil {
		o.Backoff = defaultBackoff
	}
	life, cancel := context.WithCancel(context.Background())
	s := &Supervisor{
		opts:       o,
		life:       life,
		cancelLife: cancel,
		quitCh:     make(chan struct{}),
		loopDone:   make(chan struct{}),
		wake:       make(chan struct{}, 1),
		ending:     map[Proc]struct{}{},
	}
	if err := s.prepareDirs(); err != nil {
		s.logf("plugin %s: state directory unavailable", o.PluginID)
	}
	go s.loop()
	return s
}

// Boot launches r, runs init and makes it the current release. It fails when a release is
// already running.
func (s *Supervisor) Boot(ctx context.Context, r Release) error {
	var err error
	if !s.call(func() { err = s.boot(ctx, r) }) {
		return errSupervisorClosed
	}
	return err
}

// Probe launches r in throwaway directories, runs init and ends the process. The current process
// is not touched and no hooks run.
func (s *Supervisor) Probe(ctx context.Context, r Release) error {
	var err error
	if !s.call(func() { err = s.probe(ctx, r) }) {
		return errSupervisorClosed
	}
	return err
}

// Network returns the network for the next session: nil before a successful boot. Use Acquire
// when the session must reach the adapter that is current when it starts.
func (s *Supervisor) Network() network.Network {
	ad, r := s.state()
	if ad == nil {
		return nil
	}
	return &sessionNetwork{s: s, ad: ad, r: r, gen: s.newTicket()}
}

// Acquire returns the network for the next worker session. It waits for any launch, switch or
// relaunch in progress, then reserves the current adapter for that session: an idle Stage does not
// switch while the reservation holds. The reservation ends at that session's Stop, at the next
// Acquire, or after reservationTimeout without a Start. It returns nil when no release is running,
// or when ctx ends first.
func (s *Supervisor) Acquire(ctx context.Context) network.Network {
	var out *sessionNetwork
	if !s.callUntil(ctx, func() { out = s.reserve(ctx) }) || out == nil {
		return nil
	}
	return out
}

// Generation increments whenever the published adapter is replaced (boot or switch).
func (s *Supervisor) Generation() uint64 {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.generation
}

// CloseDatabase bounds RPCs by ctx and all teardown waits by one independent absolute deadline.
func (s *Supervisor) CloseDatabase(ctx context.Context, kind, id string) error {
	end := time.Now().Add(network.DatabaseCloseBudget)
	if aggregate, ok := network.CloseDeadline(ctx); ok && aggregate.Before(end) {
		end = aggregate
	}
	deadline, cancel := context.WithDeadline(context.Background(), end)
	defer cancel()
	s.mu.Lock()
	ad, run := s.adapter, s.mirror
	if run != nil && run.ad != ad {
		run = nil
	}
	s.mu.Unlock()
	if ad != nil {
		err := ad.CloseDatabaseBy(ctx, end, kind, id)
		if err != nil {
			return err
		}
		if run != nil && !ad.Active() {
			if err := waitExitedContext(deadline, run.proc); err != nil {
				return err
			}
		}
	}
	return s.awaitEndingContext(deadline)
}

// Stage replaces the staged release. The loop applies it at the next session boundary, or at once
// when no session is active and no Acquire reservation holds the adapter.
func (s *Supervisor) Stage(r Release) {
	s.mu.Lock()
	if s.opts.StillStaged != nil && !s.opts.StillStaged(r) {
		if s.staged != nil && s.staged.Version == r.Version {
			s.stageGen++
		}
		s.mu.Unlock()
		return
	}
	if s.staged == nil || s.staged.Version != r.Version {
		s.stageGen++
	}
	s.staged = &r
	s.mu.Unlock()
	s.post(s.applyIdle)
}

// Pending reports whether a staged release is not running yet.
func (s *Supervisor) Pending() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.staged != nil
}

// Close ends the current process and stops the loop and any relaunch. It waits for every process
// the supervisor ended. It is idempotent. Do not call it from a hook.
func (s *Supervisor) Close() error {
	s.closeOnce.Do(func() {
		s.mu.Lock()
		s.closed = true
		s.mu.Unlock()
		s.cancelLife()
		close(s.quitCh)
		<-s.loopDone
	})
	return nil
}

// --- loop plumbing ---

// post queues f for the loop. It never blocks; it reports false once the supervisor is closed.
func (s *Supervisor) post(f func()) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.closed {
		return false
	}
	s.queue = append(s.queue, f)
	select {
	case s.wake <- struct{}{}:
	default:
	}
	return true
}

// call runs f on the loop and waits for it. It reports false when the loop stopped first.
func (s *Supervisor) call(f func()) bool {
	return s.callUntil(context.Background(), f)
}

// callUntil runs f on the loop and waits for it until ctx ends. f may still run after ctx ends,
// so callers must not read what f wrote in that case.
func (s *Supervisor) callUntil(ctx context.Context, f func()) bool {
	done := make(chan struct{})
	if !s.post(func() {
		defer close(done)
		f()
	}) {
		return false
	}
	select {
	case <-done:
		return true
	case <-ctx.Done():
		return false
	case <-s.loopDone:
		select {
		case <-done:
			return true
		default:
			return false
		}
	}
}

func (s *Supervisor) next() (func(), bool) {
	for {
		select {
		case <-s.quitCh:
			return nil, false
		default:
		}
		s.mu.Lock()
		if len(s.queue) > 0 {
			f := s.queue[0]
			s.queue[0] = nil
			s.queue = s.queue[1:]
			if len(s.queue) == 0 {
				s.queue = s.queue[:0]
			}
			s.mu.Unlock()
			return f, true
		}
		s.mu.Unlock()
		select {
		case <-s.wake:
		case <-s.quitCh:
			return nil, false
		}
	}
}

// loop runs closures until Close. On the way out it ends the current process and waits for every
// process the supervisor ended, so no launch or process outlives Close.
func (s *Supervisor) loop() {
	defer close(s.loopDone)
	for f, ok := s.next(); ok; f, ok = s.next() {
		f()
	}
	s.clearReservation(0)
	s.cancelRetry()
	s.endRun(sessionGrace)
	_ = s.awaitEnding(teardownBudget)
}

// state returns the published adapter and release.
func (s *Supervisor) state() (*remote.Network, Release) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.adapter, s.rel
}

// publish makes ad and r the adapter and release that wrappers see.
func (s *Supervisor) publish(ad *remote.Network, r Release) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.adapter, s.rel = ad, r
	s.generation++
}

func (s *Supervisor) newTicket() uint64 {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.seq++
	return s.seq
}

func (s *Supervisor) liveSession() uint64 {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.live
}

// begin makes gen the live session when ad is the published adapter, and claims its reservation.
// It reports whether another session was live before.
func (s *Supervisor) begin(ad *remote.Network, gen uint64) (prevLive bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	prevLive = s.live != 0
	if s.adapter == ad {
		s.live = gen
	}
	if s.reservation != nil && s.reservation.gen == gen {
		s.reservation.started = true
	}
	return prevLive
}

// end clears the live session when it is gen.
func (s *Supervisor) end(gen uint64) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.live == gen {
		s.live = 0
	}
}

func (s *Supervisor) takeStaged() (Release, uint64, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.staged == nil {
		return Release{}, 0, false
	}
	r := *s.staged
	s.staged = nil
	return r, s.stageGen, true
}

// waitingForStageRetry reports whether this exact staged candidate is already backing off.
func (s *Supervisor) waitingForStageRetry() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.retry != nil && s.retryStage != 0 && s.staged != nil && s.stageGen == s.retryStage
}

func (s *Supervisor) hasStaged() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.staged != nil
}

func (s *Supervisor) reserved() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.reservation != nil
}

// depart records a process the supervisor ended, until its Done. Close and CloseDatabase wait for
// these.
func (s *Supervisor) depart(p Proc) {
	s.mu.Lock()
	s.ending[p] = struct{}{}
	s.mu.Unlock()
	go func() {
		<-p.Done()
		s.mu.Lock()
		delete(s.ending, p)
		s.mu.Unlock()
	}()
}

// awaitEnding waits until every process the supervisor has ended exits, within budget. It
// reports an error when one does not.
func (s *Supervisor) awaitEnding(budget time.Duration) error {
	ctx, cancel := context.WithTimeout(context.Background(), budget)
	defer cancel()
	return s.awaitEndingContext(ctx)
}

func (s *Supervisor) awaitEndingContext(ctx context.Context) error {
	s.mu.Lock()
	procs := make([]Proc, 0, len(s.ending))
	for p := range s.ending {
		procs = append(procs, p)
	}
	s.mu.Unlock()
	return waitExitedContext(ctx, procs...)
}

// waitExitedContext waits until every process exits within the shared deadline.
func waitExitedContext(ctx context.Context, procs ...Proc) error {
	for _, p := range procs {
		select {
		case <-p.Done():
		case <-ctx.Done():
			return fmt.Errorf("%w: %v", network.ErrCloseUnconfirmed, ctx.Err())
		}
	}
	return nil
}

// runningNow returns the current run for other goroutines, or nil. Only its ticket and proc may be
// read: the loop owns the rest.
func (s *Supervisor) runningNow() *running {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.mirror
}

// setRun makes run the current process (nil for none) and mirrors it for other goroutines.
func (s *Supervisor) setRun(run *running) {
	s.run = run
	s.mu.Lock()
	s.mirror = run
	s.mu.Unlock()
}

// switchNow reports whether the staged release may replace the current process now: a release is
// staged, no session is live, no Acquire reservation holds the adapter, and an adapter is
// published. Every switch decision uses this one predicate.
func (s *Supervisor) switchNow() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.staged != nil && s.live == 0 && s.reservation == nil && s.adapter != nil
}

// endingCount reports how many ended processes have not exited yet.
func (s *Supervisor) endingCount() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return len(s.ending)
}

func (s *Supervisor) logf(format string, args ...any) {
	s.opts.Logf(format, args...)
}

// --- loop: state transitions ---

func (s *Supervisor) boot(ctx context.Context, r Release) error {
	if ad, _ := s.state(); ad != nil {
		return errAlreadyBooted
	}
	ad, p, err := s.newAdapter(ctx, r, s.accountsDir(), s.tmpDir())
	if err != nil {
		s.failed(r, err)
		return err
	}
	s.attempt = 0
	s.publish(ad, r)
	s.startRun(ad, r, p)
	s.logf("plugin %s %s: running", r.PluginID, r.Version)
	if f := s.opts.OnRunning; f != nil {
		f(r)
	}
	s.launched(r)
	return nil
}

// probe runs init on r in fresh directories and ends the process.
func (s *Supervisor) probe(ctx context.Context, r Release) error {
	id, err := newRunID()
	if err != nil {
		return err
	}
	dir := filepath.Join(s.opts.StateDir, "probe-"+id)
	accounts, tmp := filepath.Join(dir, "accounts"), filepath.Join(dir, "tmp")
	defer func() { _ = os.RemoveAll(dir) }()
	for _, d := range []string{accounts, tmp} {
		if err := os.MkdirAll(d, 0o700); err != nil {
			return err
		}
	}
	ad, p, err := s.newAdapter(ctx, r, accounts, tmp)
	if err != nil {
		return err
	}
	ad.Detach()
	p.Terminate(sessionGrace)
	return nil
}

// startRun makes p the current process for ad, and watches it for exit.
func (s *Supervisor) startRun(ad *remote.Network, r Release, p Proc) {
	run := &running{proc: p, ad: ad, rel: r, upAt: time.Now()}
	s.mu.Lock()
	s.seq++
	run.ticket = s.seq
	s.mu.Unlock()
	s.setRun(run)
	go func() {
		<-p.Done()
		s.post(func() { s.exited(run) })
	}()
}

// endRun ends the current process at a boundary. Detach hands the process over without killing it
// (a retired process is not killed by its adapter), then Terminate sends SIGTERM and SIGKILLs after
// grace.
func (s *Supervisor) endRun(grace time.Duration) {
	run := s.run
	if run == nil {
		return
	}
	s.setRun(nil)
	run.intentional = true
	s.depart(run.proc)
	run.ad.Detach()
	run.proc.Terminate(grace)
}

// sessionEnded runs when a session's Stop reaches the loop. A newer session already running on a
// live process keeps it. Otherwise the process ends and the supervisor moves to the next release.
func (s *Supervisor) sessionEnded(ad *remote.Network, gen uint64) {
	if cur, _ := s.state(); cur != ad {
		return
	}
	if live := s.liveSession(); live != 0 && live != gen && ad.Active() {
		return
	}
	s.clearReservation(gen)
	if s.waitingForStageRetry() {
		s.endRun(sessionGrace)
		return
	}
	s.cancelRetry()
	s.endRun(sessionGrace)
	s.relaunch()
}

// replaceRetired replaces the current process when the adapter retired it without a Stop: a
// second Start on a started process retires it. A process that is still usable is left alone.
func (s *Supervisor) replaceRetired(ad *remote.Network) {
	cur, _ := s.state()
	if cur != ad || s.run == nil || s.run.ad != ad || ad.Active() {
		return
	}
	s.cancelRetry()
	s.endRun(sessionGrace)
	s.relaunch()
}

// startFailed reports that the plugin refused a session start. It applies only to the run that
// was current when Start began (ticket and adapter): a run that has since exited or been replaced
// is handled by its own exit, not by this refusal.
func (s *Supervisor) startFailed(ad *remote.Network, ticket uint64) {
	run := s.run
	if run == nil || run.ticket != ticket || run.ad != ad {
		return
	}
	if run.startReported {
		return
	}
	run.startReported = true
	s.failed(run.rel, fmt.Errorf("start: %w", ErrPluginFailed))
}

// sessionStarted reports a start that succeeded on r, when gen is still the live session.
func (s *Supervisor) sessionStarted(r Release, gen uint64) {
	if s.liveSession() != gen {
		return
	}
	if f := s.opts.OnSessionStarted; f != nil {
		f(r)
	}
}

// exited handles a process that ended. An intentional end is ignored.
func (s *Supervisor) exited(run *running) {
	if s.run != run || run.intentional {
		return
	}
	refused := run.ad.StartRefused(run.proc)
	if refused && !run.startReported {
		run.startReported = true
		s.failed(run.rel, fmt.Errorf("start: %w", ErrPluginFailed))
	}
	s.setRun(nil)
	if time.Since(run.upAt) >= stableAfter {
		s.attempt = 0
	}
	s.logf("plugin %s %s: process exited", run.rel.PluginID, run.rel.Version)
	if f := s.opts.OnExit; f != nil && !refused {
		f(run.rel)
	}
	if s.switchNow() {
		s.relaunch()
		return
	}
	s.scheduleRetry()
}

// applyIdle switches to the staged release when no session is active and no reservation holds the
// adapter. The process is idle, so there is no session end to wait for.
func (s *Supervisor) applyIdle() {
	if !s.switchNow() || s.waitingForStageRetry() {
		return
	}
	s.cancelRetry()
	s.endRun(sessionGrace)
	s.relaunch()
}

// relaunch brings a process back while none runs. Without a session and a reservation, a staged
// release replaces the current one. The current release is relaunched only when it is eligible;
// otherwise the supervisor stays down until a staged release replaces it. On failure it tries a
// release staged by the failure hook, then backs off.
func (s *Supervisor) relaunch() {
	for s.life.Err() == nil {
		if s.switchNow() && s.switchStaged() {
			return
		}
		_, r := s.state()
		if !s.eligible(r) {
			s.logf("plugin %s: down until a new release", r.PluginID)
			return
		}
		if s.attach() == nil {
			return
		}
		// A blocked switch (a session, or a reservation) is retried by the backoff, not in this
		// loop, so the mailbox keeps running reservation expiry and other events.
		if !s.switchNow() {
			break
		}
	}
	s.scheduleRetry()
}

// switchStaged attempts the staged release. True means it handled the transition, either by
// installing the release or scheduling its retry, and the caller must return.
func (s *Supervisor) switchStaged() bool {
	r, stageGen, ok := s.takeStaged()
	if !ok {
		return false
	}
	if s.opts.StillStaged != nil && !s.opts.StillStaged(r) {
		return false
	}
	ad, p, err := s.newAdapter(s.life, r, s.accountsDir(), s.tmpDir())
	if err != nil {
		s.failed(r, err)
		if s.opts.StillStaged != nil {
			s.mu.Lock()
			if s.staged == nil && s.opts.StillStaged(r) {
				s.staged = &r
				s.mu.Unlock()
				s.scheduleRetry()
				s.retryStage = stageGen
				return true
			}
			s.mu.Unlock()
		}
		return false
	}
	s.publish(ad, r)
	s.startRun(ad, r, p)
	s.logf("plugin %s %s: running", r.PluginID, r.Version)
	if f := s.opts.OnRunning; f != nil {
		f(r)
	}
	s.launched(r)
	return true
}

// attach relaunches the published release and attaches its adapter to the new process.
func (s *Supervisor) attach() error {
	ad, r := s.state()
	p, err := s.launch(r, s.accountsDir(), s.tmpDir())
	if err == nil {
		ctx, cancel := context.WithTimeout(s.life, attachTimeout)
		err = ad.Attach(ctx, p)
		cancel()
		if err != nil {
			s.depart(p)
			err = s.pluginError(s.life, err)
		}
	}
	if err != nil {
		s.failed(r, err)
		return err
	}
	s.startRun(ad, r, p)
	s.launched(r)
	if gen := s.liveSession(); gen != 0 && ad.Active() {
		if f := s.opts.OnSessionStarted; f != nil {
			f(r)
		}
	}
	return nil
}

// scheduleRetry waits Backoff(n) before the next relaunch, n counting consecutive failures.
func (s *Supervisor) scheduleRetry() {
	s.cancelRetry()
	s.attempt++
	d := s.opts.Backoff(s.attempt)
	s.retryGen++
	gen := s.retryGen
	s.retry = time.AfterFunc(d, func() {
		s.post(func() { s.retryDue(gen) })
	})
}

func (s *Supervisor) retryDue(gen uint64) {
	if gen != s.retryGen || s.retry == nil {
		return
	}
	s.retry = nil
	s.retryStage = 0
	s.relaunch()
}

func (s *Supervisor) cancelRetry() {
	if s.retry != nil {
		s.retry.Stop()
		s.retry = nil
	}
	s.retryStage = 0
	s.retryGen++
}

// eligible applies the host's Eligible hook. Nil means always eligible.
func (s *Supervisor) eligible(r Release) bool {
	return s.opts.Eligible == nil || s.opts.Eligible(r)
}

// launched reports a successful launch and init.
func (s *Supervisor) launched(r Release) {
	if f := s.opts.OnLaunched; f != nil {
		f(r)
	}
}

// failed reports a failure. Hooks are skipped once the supervisor is closing.
func (s *Supervisor) failed(r Release, err error) {
	if s.life.Err() != nil {
		return
	}
	s.logf("plugin %s %s: %s", r.PluginID, r.Version, failCode(err))
	if f := s.opts.OnFailed; f != nil {
		f(r, err)
	}
}

// --- reservations ---

// reserve runs on the loop: it claims the published adapter for a new session ticket.
func (s *Supervisor) reserve(ctx context.Context) *sessionNetwork {
	if ctx.Err() != nil {
		return nil
	}
	ad, r := s.state()
	if ad == nil {
		return nil
	}
	s.mu.Lock()
	s.seq++
	gen := s.seq
	if s.reservation != nil {
		s.reservation.timer.Stop()
	}
	res := &reservation{gen: gen}
	s.reservation = res
	s.mu.Unlock()
	res.timer = time.AfterFunc(reservationTimeout, func() {
		s.post(func() { s.expire(res) })
	})
	return &sessionNetwork{s: s, ad: ad, r: r, gen: gen}
}

// expire ends a reservation that no Start claimed, then applies a pending idle switch.
func (s *Supervisor) expire(res *reservation) {
	s.mu.Lock()
	if s.reservation != res || res.started {
		s.mu.Unlock()
		return
	}
	s.reservation = nil
	s.mu.Unlock()
	s.applyIdle()
}

// clearReservation ends the reservation for gen, or any reservation when gen is 0.
func (s *Supervisor) clearReservation(gen uint64) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.reservation != nil && (gen == 0 || s.reservation.gen == gen) {
		s.reservation.timer.Stop()
		s.reservation = nil
	}
}

// --- launching ---

// launch verifies r's package, binds it to r's identity, extracts the program into a fresh run
// directory and starts the process. Every failure leaves no run directory behind.
func (s *Supervisor) launch(r Release, accounts, tmp string) (Proc, error) {
	id, err := newRunID()
	if err != nil {
		return nil, err
	}
	runDir := filepath.Join(s.opts.StateDir, "run", id)
	var prog pkg.Extracted
	err = withPackage(context.Background(), r.Archive, r.Pin, func(pk *pkg.Package) error {
		if err := pk.Bind(pkg.Expect{ID: r.PluginID, Version: r.Version, Network: r.Network}); err != nil {
			return err
		}
		var err error
		prog, err = pk.Extract(runDir, pkg.Platform())
		return err
	})
	if err != nil {
		_ = removeTree(runDir)
		if errors.Is(err, pkg.ErrBad) {
			return nil, fmt.Errorf("%w: %w", ErrPluginFailed, err)
		}
		return nil, err
	}
	p, err := s.opts.StartProcess(ProcessSpec{
		PluginID:    r.PluginID,
		Executable:  s.opts.Executable,
		Program:     prog,
		AccountsDir: accounts,
		TmpDir:      tmp,
		Logf:        s.opts.Logf,
	})
	if err != nil {
		_ = removeTree(runDir)
		if errors.Is(err, launch.ErrProgramFormat) {
			return nil, fmt.Errorf("%w: %w", ErrPluginFailed, err)
		}
		return nil, err
	}
	return p, nil
}

// newAdapter launches r and runs init through a new adapter. remote.New ends the process on
// failure, so the process is recorded as departing.
func (s *Supervisor) newAdapter(ctx context.Context, r Release, accounts, tmp string) (*remote.Network, Proc, error) {
	p, err := s.launch(r, accounts, tmp)
	if err != nil {
		return nil, nil, err
	}
	ad, err := remote.New(ctx, p, remote.Options{
		PluginID:    r.PluginID,
		Version:     r.Version,
		NetworkID:   r.Network,
		AccountsDir: accounts,
		Logf:        s.opts.Logf,
	})
	if err != nil {
		s.depart(p)
		return nil, nil, s.pluginError(ctx, err)
	}
	return ad, p, nil
}

// pluginError marks a handshake error as the plugin's, unless ctx or the supervisor is shutting
// down.
func (s *Supervisor) pluginError(ctx context.Context, err error) error {
	if ctx.Err() != nil || s.life.Err() != nil || errors.Is(err, launch.ErrLaunchSetup) {
		return err
	}
	return fmt.Errorf("%w: %w", ErrPluginFailed, err)
}

func (s *Supervisor) accountsDir() string { return filepath.Join(s.opts.StateDir, "accounts") }
func (s *Supervisor) tmpDir() string      { return filepath.Join(s.opts.StateDir, "tmp") }

// prepareDirs creates the state directories and removes run directories left by crashed launches.
func (s *Supervisor) prepareDirs() error {
	for _, d := range []string{"accounts", "tmp", "run"} {
		if err := os.MkdirAll(filepath.Join(s.opts.StateDir, d), 0o700); err != nil {
			return err
		}
	}
	runRoot := filepath.Join(s.opts.StateDir, "run")
	entries, err := os.ReadDir(runRoot)
	if err != nil {
		return err
	}
	for _, e := range entries {
		_ = removeTree(filepath.Join(runRoot, e.Name()))
	}
	return nil
}

// --- session network ---

// sessionNetwork is the network one worker session uses. Start and Stop mark and end the session
// ticket gen; every other call goes to the adapter it was built for.
type sessionNetwork struct {
	s                      *Supervisor
	ad                     *remote.Network
	r                      Release
	gen                    uint64
	beforeStartFailurePost func() // test seam
}

var _ network.Network = (*sessionNetwork)(nil)

// Start marks the session live, then starts the plugin. It reports OnSessionStarted when the
// process accepted it. A refused start of an unstarted process is a plugin failure. It always
// returns nil.
func (w *sessionNetwork) Start(ctx context.Context, sink network.EventSink, store network.AccountStore) error {
	s := w.s
	pre := w.ad.Active()
	var ticket uint64
	if run := s.runningNow(); run != nil {
		ticket = run.ticket
	}
	prevLive := s.begin(w.ad, w.gen)
	err := w.ad.Start(ctx, sink, store)
	switch {
	case err == nil && w.ad.Active():
		gen := w.gen
		s.post(func() {
			if s.liveSession() == gen {
				s.sessionStarted(w.r, gen)
			}
		})
	case errors.Is(err, remote.ErrStartRefused) && pre && !prevLive && ctx.Err() == nil:
		if w.beforeStartFailurePost != nil {
			w.beforeStartFailurePost()
		}
		s.post(func() { s.startFailed(w.ad, ticket) })
	default:
		s.post(func() { s.replaceRetired(w.ad) })
	}
	return nil
}

// Stop stops the plugin, ends the session ticket, then posts the session end. It does not wait for
// the relaunch.
func (w *sessionNetwork) Stop(ctx context.Context) error {
	_ = w.ad.Stop(ctx)
	w.s.end(w.gen)
	gen := w.gen
	w.s.post(func() { w.s.sessionEnded(w.ad, gen) })
	return nil
}

func (w *sessionNetwork) Descriptor() network.NetworkDescriptor { return w.ad.Descriptor() }

func (w *sessionNetwork) LoginStart(ctx context.Context, loginID, flow string) error {
	return w.ad.LoginStart(ctx, loginID, flow)
}

func (w *sessionNetwork) LoginInput(ctx context.Context, loginID string, fields map[string]string) error {
	return w.ad.LoginInput(ctx, loginID, fields)
}

func (w *sessionNetwork) LoginCancel(ctx context.Context, loginID string) error {
	return w.ad.LoginCancel(ctx, loginID)
}

func (w *sessionNetwork) Send(ctx context.Context, req network.SendRequest) network.SendResult {
	return w.ad.Send(ctx, req)
}

func (w *sessionNetwork) FetchMedia(ctx context.Context, req network.MediaRequest, sink network.MediaSink) error {
	return w.ad.FetchMedia(ctx, req, sink)
}

func (w *sessionNetwork) Logout(ctx context.Context, accountID string) error {
	return w.ad.Logout(ctx, accountID)
}

func (w *sessionNetwork) Pause(ctx context.Context) error  { return w.ad.Pause(ctx) }
func (w *sessionNetwork) Resume(ctx context.Context) error { return w.ad.Resume(ctx) }

// --- helpers ---

// startProcess is the default StartProcess hook. It keeps a nil *Process out of the Proc interface.
func startProcess(spec ProcessSpec) (Proc, error) {
	p, err := StartProcess(spec)
	if err != nil {
		return nil, err
	}
	return p, nil
}

// defaultBackoff is 1 s doubling per attempt, capped at 60 s.
func defaultBackoff(attempt int) time.Duration {
	if attempt < 1 {
		attempt = 1
	}
	if attempt > defaultRetryMax {
		return maxBackoff
	}
	return min(time.Second<<(attempt-1), maxBackoff)
}

// failCode classifies a launch error for logs. It never includes message text.
func failCode(err error) string {
	var re *wire.RemoteError
	switch {
	case errors.Is(err, ErrPluginFailed):
		return "plugin_failed"
	case errors.Is(err, launch.ErrLaunchSetup):
		return "launch_setup"
	case errors.Is(err, pkg.ErrBad):
		return "package_bad"
	case errors.Is(err, pkg.ErrSkip):
		return "package_skipped"
	case errors.Is(err, context.DeadlineExceeded):
		return "timeout"
	case errors.As(err, &re):
		return "plugin_error"
	default:
		return "failed"
	}
}

// newRunID returns 16 random hex characters for a run or probe directory.
func newRunID() (string, error) {
	var b [8]byte
	if _, err := rand.Read(b[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(b[:]), nil
}

// removeTree deletes dir, whose directories may be read-only (extracted programs are). It makes
// every directory the walk finds writable, deepest first, then RemoveAll deletes the tree. A walk
// error ends the walk early: the directories found so far are still made writable, and RemoveAll
// reports what is left. process.go uses it too.
func removeTree(dir string) error {
	var dirs []string
	_ = filepath.WalkDir(dir, func(path string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if d.IsDir() {
			dirs = append(dirs, path)
		}
		return nil
	})
	for i := len(dirs) - 1; i >= 0; i-- {
		_ = os.Chmod(dirs[i], 0o700)
	}
	return os.RemoveAll(dir)
}
