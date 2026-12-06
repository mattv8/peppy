// Package remote adapts a plugin process to network.Network, so the bridge server runs a plugin
// like any built-in network. Each process serves the wire protocol (§8) on its own connection.
//
// The Network holds one current process. A process is usable while it is current, live, not
// retired and not yet started for a session. Stop retires the started process synchronously, so no
// later Start can reuse it; Detach ends a retired or idle process, and Attach installs its
// replacement and starts it for the session that is active.
package remote

import (
	"context"
	"errors"
	"fmt"
	"net"
	"reflect"
	"sync"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/wire"
)

// Operation deadlines. Each RPC gets one on top of the caller's context. When one fires the plugin
// is unresponsive: its process is retired and killed. Tests shorten them before New copies them.
var (
	loginDeadline     = 30 * time.Second
	logoutDeadline    = 60 * time.Second
	sendDeadline      = 90 * time.Second
	pauseDeadline     = 10 * time.Second
	fetchIdleDeadline = 60 * time.Second // reset by every accepted chunk
	fetchLimit        = 10 * time.Minute // bounds a fetch overall, whatever its progress
)

// ErrStartRefused wraps the error Start returns when the plugin answered start with an error. Any
// other Start error is a lost process or connection, which the exit path handles.
var ErrStartRefused = errors.New("plugin refused start")

const (
	defaultInitTimeout  = 10 * time.Second
	defaultStartTimeout = 8 * time.Second // §17.7
	defaultCloseTimeout = 2 * time.Second
	killWait            = 5 * time.Second
	// Covers the server's aggregate terminal cleanup (cleanupTimeout + network.DatabaseCloseBudget)
	// plus a publication window.
	exitedStepTimeout = 30 * time.Second
	exitedCode        = "plugin_exited"
	exitedMessage     = "plugin exited during sign-in"
)

// Process is one launched plugin process, supplied by the host's supervisor.
type Process interface {
	Conn() net.Conn
	Kill() error           // ends the process group now
	Done() <-chan struct{} // closed once the process has exited
}

// Options configures a Network. Zero durations take their defaults.
type Options struct {
	PluginID, Version, NetworkID, AccountsDir string
	InitTimeout                               time.Duration                    // 0 → 10 s
	StartTimeout                              time.Duration                    // 0 → 8 s; the session's start and a re-start
	CloseTimeout                              time.Duration                    // 0 → 2 s; store_close
	Logf                                      func(format string, args ...any) // nil → no logs
}

// Network adapts plugin processes to network.Network. It lives as long as the bridge runs the
// plugin and outlives the processes it attaches.
type Network struct {
	opts       Options
	descriptor network.NetworkDescriptor
	deadlines  deadlines

	// lifeMu serializes the calls that change the process or the session: New, Start, Stop,
	// Attach and Detach. Nothing holds mu while it waits on a plugin or a sink.
	lifeMu sync.Mutex

	mu      sync.Mutex // guards the fields below and every process's state
	cur     *process
	session *session
	paused  bool // the desired pause state, reconciled into each process
	fetches map[string]*fetch
	// holders is every process that may hold a database handle: from session admission until Done is
	// observed, whether it is current, being attached, retired, detached or departing. Moving a
	// process out of cur never removes it from holders.
	holders map[*process]struct{}
	// attaching is a replacement that is being started. It is a holder, and it is admitted for
	// callbacks once its session is set.
	attaching *process
	refused   *process // most recent process whose start was explicitly refused
	inFlight  int
}

// deadlines are the operation deadlines a Network uses, copied from the package variables.
type deadlines struct {
	login, logout, send, pause, fetchIdle, fetchLimit time.Duration
}

// process is one attached plugin process and its connection. Fields other than proc and conn are
// guarded by Network.mu.
type process struct {
	proc     Process
	conn     *wire.Conn
	retired  bool     // no new calls, no callbacks; Detach ends it
	detached bool     // Detach closed the conn on purpose; the watcher leaves the process to its caller
	session  *session // the session it is started for: admission for callbacks, and exit notices
	applied  bool     // the pause state the plugin has acknowledged
	gone     bool     // the exit was observed
	logins   map[string]*login
	// stopSess is set while the stop RPC is in flight. Only store_delete_pending for the logins in
	// stopLogins is admitted meanwhile, under stopSess.
	stopSess   *session
	stopLogins map[string]struct{}
}

type loginState int

const (
	loginOpen     loginState = iota // tracked; a terminal step or the exit finishes it
	loginTerminal                   // a terminal step is with the sink
	loginExiting                    // the exit notice is with the sink
)

// login is one sign-in a process opened and has not finished.
type login struct {
	state loginState
}

// session is the sink and store of the session in progress.
type session struct {
	sink  network.EventSink
	store network.AccountStore
}

// fetch is one open fetch_media call. gate holds one token while a chunk is being written, so
// writes never overlap. offset is guarded by gate; the other fields are guarded by Network.mu.
type fetch struct {
	sink    network.MediaSink
	opCtx   context.Context // the operation context: the sink's write context derives from it
	proc    *process
	max     uint64
	gate    chan struct{}
	idle    *time.Timer
	err     error // latched: the first rejected chunk's error
	expired bool
	offset  uint64
}

// New runs init on p and returns the adapter. The descriptor must name opts.NetworkID. On failure
// New kills p and waits up to 5 s for it to exit.
func New(ctx context.Context, p Process, opts Options) (*Network, error) {
	n := &Network{
		opts:      withDefaults(opts),
		deadlines: deadlines{login: loginDeadline, logout: logoutDeadline, send: sendDeadline, pause: pauseDeadline, fetchIdle: fetchIdleDeadline, fetchLimit: fetchLimit},
		fetches:   map[string]*fetch{},
		holders:   map[*process]struct{}{},
	}
	c, desc, err := n.connect(ctx, p)
	if err != nil {
		n.abandon(c)
		waitExit(p)
		return nil, failure("init", err)
	}
	n.descriptor = desc
	n.publish(c)
	go n.watch(c)
	return n, nil
}

// Attach replaces the process after a restart. It runs init and requires the first descriptor.
// When a session is active it starts the process for that session and applies the desired pause
// state before the process is published. Attaching while a live process is current is an error,
// and the refused process is killed.
func (n *Network) Attach(ctx context.Context, p Process) error {
	n.lifeMu.Lock()
	defer n.lifeMu.Unlock()
	n.mu.Lock()
	stale := n.cur
	if stale != nil && !stale.retired {
		n.mu.Unlock()
		_ = p.Kill()
		return errors.New("remote: a plugin process is already attached")
	}
	if stale != nil {
		n.clearCurLocked(stale)
	}
	sess := n.session
	n.mu.Unlock()
	if stale != nil {
		n.abandon(stale)
	}

	c, desc, err := n.connect(ctx, p)
	if err == nil && !reflect.DeepEqual(desc, n.descriptor) {
		err = errors.New("remote: plugin descriptor changed")
	}
	if err != nil {
		n.abandon(c)
		return failure("init", err)
	}
	if sess == nil {
		n.publish(c)
		go n.watch(c)
		return nil
	}
	// Register the holder atomically with callback admission.
	n.mu.Lock()
	n.attaching = c
	c.session = sess
	n.addHolderLocked(c)
	n.mu.Unlock()
	if err := n.start(ctx, c); err != nil {
		n.abortAttach(c)
		return failure("start", err)
	}
	if err := n.syncPause(ctx, c, true); err != nil {
		n.abortAttach(c)
		return failure("pause", err)
	}
	go n.watch(c)
	return nil
}

// abortAttach ends a replacement that failed to start. It leaves the attaching slot first.
func (n *Network) abortAttach(c *process) {
	n.mu.Lock()
	if n.attaching == c {
		n.attaching = nil
	}
	n.mu.Unlock()
	n.abandon(c)
}

// Detach ends the current process when it is retired or was never started for a session. A process
// that is live and started belongs to a running session, so Detach leaves it alone; Stop must come
// first. It does nothing when no process is current.
func (n *Network) Detach() {
	n.lifeMu.Lock()
	defer n.lifeMu.Unlock()
	n.mu.Lock()
	c := n.cur
	if c == nil || (!c.retired && c.session != nil) {
		n.mu.Unlock()
		return
	}
	// Marked before the conn closes, so the watcher does not kill the process. The caller ends it
	// gracefully (SIGTERM, then a grace period).
	c.detached = true
	n.clearCurLocked(c)
	n.mu.Unlock()
	_ = c.conn.Close()
}

// CloseDatabase calls CloseDatabaseBy with a deadline one DatabaseCloseBudget from now.
// ctx bounds only the store_close RPC, not the wait for process exit.
func (n *Network) CloseDatabase(ctx context.Context, kind, id string) error {
	return n.CloseDatabaseBy(ctx, time.Now().Add(network.DatabaseCloseBudget), kind, id)
}

// CloseDatabaseBy asks admitted processes to close the handle. ctx bounds only the RPC;
// deadline is the absolute deadline for the RPC and all process-exit waits. A process that
// fails to acknowledge is killed; an unconfirmed exit wraps network.ErrCloseUnconfirmed.
func (n *Network) CloseDatabaseBy(ctx context.Context, deadline time.Time, kind, id string) error {
	teardown, cancel := context.WithDeadline(context.Background(), deadline)
	defer cancel()
	req := wire.StoreCloseRequest{Kind: kind, Network: n.opts.NetworkID, ID: id}
	if err := req.Validate(); err != nil {
		return err
	}
	// The current and the attaching process get store_close. One that does not acknowledge is killed.
	// Then every holder that did not acknowledge is waited on until its Done, bounded by deadline.
	n.mu.Lock()
	var live []*process
	if _, ok := n.holders[n.cur]; ok {
		live = append(live, n.cur)
	}
	if _, ok := n.holders[n.attaching]; ok && n.attaching != n.cur {
		live = append(live, n.attaching)
	}
	waits := make([]*process, 0, len(n.holders))
	for p := range n.holders {
		waits = append(waits, p)
	}
	n.mu.Unlock()
	rpcCtx, cancelRPC := context.WithCancel(ctx)
	stop := context.AfterFunc(teardown, cancelRPC)
	defer stop()
	defer cancelRPC()
	acked := map[*process]bool{}
	for _, c := range live {
		if n.storeClosed(rpcCtx, c, req) {
			acked[c] = true
			continue
		}
		n.retire(c)
	}
	for _, p := range waits {
		if acked[p] {
			continue
		}
		select {
		case <-p.proc.Done():
		case <-teardown.Done():
			return fmt.Errorf("%w: plugin exit not confirmed", network.ErrCloseUnconfirmed)
		}
	}
	return nil
}

// Active reports whether a usable process is attached.
func (n *Network) Active() bool {
	return n.usable() != nil
}

// InFlight reports whether a send, login, logout or media call is in flight.
func (n *Network) InFlight() bool {
	n.mu.Lock()
	defer n.mu.Unlock()
	return n.inFlight > 0
}

// Descriptor returns the descriptor that init reported.
func (n *Network) Descriptor() network.NetworkDescriptor {
	return n.descriptor
}

// Start begins a session with its sink and store. A process that is retired, already started, or
// dead is not used, and the session is remembered for the next Attach. A plugin that fails or misses
// StartTimeout is retired. A plugin error reply returns an error wrapping ErrStartRefused;
// transport loss and cancellation return nil.
func (n *Network) Start(ctx context.Context, sink network.EventSink, store network.AccountStore) error {
	n.lifeMu.Lock()
	defer n.lifeMu.Unlock()
	sess := &session{sink: sink, store: store}
	n.mu.Lock()
	n.session = sess
	c := n.cur
	fresh := c != nil && !c.retired && c.session == nil && c.alive()
	if c != nil && !fresh {
		c.retired = true
	}
	if fresh {
		c.session = sess
		n.addHolderLocked(c)
		clear(c.logins)
	}
	n.mu.Unlock()
	if !fresh {
		return nil
	}
	if err := n.start(ctx, c); err != nil {
		n.note("start", err)
		var remote *wire.RemoteError
		if errors.As(err, &remote) {
			n.mu.Lock()
			n.refused = c
			n.mu.Unlock()
			n.retire(c)
			return fmt.Errorf("%w: plugin_error", ErrStartRefused)
		}
		n.retire(c)
		return nil
	}
	if err := n.syncPause(ctx, c, false); err != nil {
		n.note("pause", err)
		n.retire(c)
	}
	return nil
}

// StartRefused reports whether p is the process whose start was most recently refused.
func (n *Network) StartRefused(p Process) bool {
	n.mu.Lock()
	defer n.mu.Unlock()
	return n.refused != nil && n.refused.proc == p
}

// Stop ends the session. A started process is retired before Stop returns, so nothing can start it
// again; then stop is called on it. The session, its logins and the paused state are cleared.
func (n *Network) Stop(ctx context.Context) error {
	n.lifeMu.Lock()
	defer n.lifeMu.Unlock()
	n.mu.Lock()
	n.session = nil
	n.paused = false
	var stopping *process
	// Stop does not move a process out of cur.
	if c := n.cur; c != nil {
		if !c.retired && c.session != nil {
			stopping = c
			c.retired = true
			// The open logins are the pending databases the plugin's stop may delete.
			c.stopSess = c.session
			c.stopLogins = make(map[string]struct{}, len(c.logins))
			for id := range c.logins {
				c.stopLogins[id] = struct{}{}
			}
		}
		c.session = nil
		clear(c.logins)
	}
	n.mu.Unlock()
	if stopping != nil {
		if err := stopping.conn.Call(ctx, wire.MStop, nil, nil); err != nil {
			n.note("stop", err)
		}
		n.mu.Lock()
		stopping.stopSess = nil
		stopping.stopLogins = nil
		n.mu.Unlock()
	}
	return nil
}

// Pause records the wanted state, then applies it to the current process.
func (n *Network) Pause(ctx context.Context) error {
	return n.setPaused(ctx, true)
}

// Resume records the wanted state, then applies it to the current process.
func (n *Network) Resume(ctx context.Context) error {
	return n.setPaused(ctx, false)
}

func (n *Network) setPaused(ctx context.Context, paused bool) error {
	n.mu.Lock()
	n.paused = paused
	c := n.usableLocked()
	n.mu.Unlock()
	if c == nil {
		return network.ErrPluginUnavailable
	}
	return n.setPause(ctx, c, paused)
}

// LoginStart opens a sign-in. The login is tracked before the call, so a process that dies during
// the call still reports it.
//
// Terminal ownership: the login is registered under the lock the exit snapshot uses, so a process
// that dies after this point reports it exactly once. A refusal (not written, or an error reply)
// forgets it and returns the error, and the server reports its own failure. Once the request was
// written, a lost connection or an adapter retirement leaves the login to the exit path and returns
// nil. A caller ctx that ends after the write returns ctx's error and keeps the login for the
// session teardown.
func (n *Network) LoginStart(ctx context.Context, loginID, flow string) error {
	n.mu.Lock()
	c := n.usableLocked()
	if c == nil {
		n.mu.Unlock()
		return network.ErrPluginUnavailable
	}
	c.logins[loginID] = &login{state: loginOpen}
	n.mu.Unlock()
	defer n.track()()

	err := n.call(ctx, c, n.deadlines.login, "login", wire.MLoginStart, wire.LoginStartRequest{LoginID: loginID, Flow: flow}, nil)
	if err == nil {
		return nil
	}
	var remote *wire.RemoteError
	if errors.Is(err, wire.ErrNotSent) || errors.As(err, &remote) {
		n.forgetLogin(c, loginID)
		return err
	}
	if ctx.Err() != nil {
		return ctx.Err()
	}
	return nil
}

// LoginInput submits values for a user_input step.
func (n *Network) LoginInput(ctx context.Context, loginID string, fields map[string]string) error {
	c := n.usable()
	if c == nil {
		return network.ErrPluginUnavailable
	}
	defer n.track()()
	return n.call(ctx, c, n.deadlines.login, "login", wire.MLoginInput, wire.LoginInputRequest{LoginID: loginID, Fields: fields}, nil)
}

// LoginCancel asks the plugin to cancel a sign-in. The login stays tracked until a terminal step
// arrives, because the cancel is not final until the plugin reports it.
func (n *Network) LoginCancel(ctx context.Context, loginID string) error {
	c := n.usable()
	if c == nil {
		return network.ErrPluginUnavailable
	}
	defer n.track()()
	return n.call(ctx, c, n.deadlines.login, "login", wire.MLoginCancel, wire.LoginCancelRequest{LoginID: loginID}, nil)
}

// Send makes one send attempt. The outcome is failed/unavailable only when the request was never
// written or the plugin refused it with an error reply; a written request that gets no answer, or
// whose connection is lost, is unknown.
func (n *Network) Send(ctx context.Context, req network.SendRequest) network.SendResult {
	c := n.usable()
	if c == nil {
		return sendResult(req.RequestID, network.SendFailed, wire.CodeUnavailable)
	}
	defer n.track()()
	var reply wire.SendResult
	if err := n.call(ctx, c, n.deadlines.send, "send", wire.MSend, wire.SendRequestToWire(req), &reply); err != nil {
		var remote *wire.RemoteError
		if errors.Is(err, wire.ErrNotSent) || errors.As(err, &remote) {
			return sendResult(req.RequestID, network.SendFailed, wire.CodeUnavailable)
		}
		return sendResult(req.RequestID, network.SendUnknown, "")
	}
	result, err := wire.SendResultFromWire(reply)
	if err != nil || result.RequestID != req.RequestID {
		return sendResult(req.RequestID, network.SendUnknown, "")
	}
	return result
}

// FetchMedia streams one object into sink. The fetch is registered on the process it was issued
// to, so its chunks are accepted until the call returns. The total is bounded by req.MaxBytes, and
// the first rejected write is returned by FetchMedia. The idle deadline resets on every accepted
// chunk; when it fires the process is killed. The sink must honor its context; returning on
// cancellation does not guarantee that a non-cooperative sink has stopped.
func (n *Network) FetchMedia(ctx context.Context, req network.MediaRequest, sink network.MediaSink) error {
	c := n.usable()
	if c == nil {
		return network.ErrPluginUnavailable
	}
	defer n.track()()
	opCtx, cancel := context.WithCancel(ctx)
	defer cancel()
	f := &fetch{sink: sink, opCtx: opCtx, proc: c, max: req.MaxBytes, gate: make(chan struct{}, 1)}
	// Both timers end the operation through its context and mark it expired, so the process is
	// retired. The idle timer is reset by each accepted chunk; the overall limit is not.
	f.idle = time.AfterFunc(n.deadlines.fetchIdle, func() { n.expireFetch(f, cancel) })
	defer f.idle.Stop()
	overall := time.AfterFunc(n.deadlines.fetchLimit, func() { n.expireFetch(f, cancel) })
	defer overall.Stop()

	n.mu.Lock()
	if _, dup := n.fetches[req.FetchID]; dup {
		n.mu.Unlock()
		return invalid(errors.New("duplicate media fetch"))
	}
	n.fetches[req.FetchID] = f
	n.mu.Unlock()

	err := c.conn.Call(opCtx, wire.MFetchMedia, wire.MediaRequestToWire(req), nil)

	n.mu.Lock()
	delete(n.fetches, req.FetchID)
	n.mu.Unlock()
	// A chunk still being written finishes first, but this waits no longer than the operation
	// context: an expired operation cancels the sink's write, so the wait ends with it.
	select {
	case f.gate <- struct{}{}:
		<-f.gate
	case <-opCtx.Done():
	}

	n.mu.Lock()
	expired, latched := f.expired, f.err
	n.mu.Unlock()
	if expired {
		n.expire(c, "fetch_media")
		return fmt.Errorf("plugin fetch_media: %w", context.DeadlineExceeded)
	}
	// The first latched chunk error is the cause, so it takes precedence over the reply's error.
	if latched != nil {
		return latched
	}
	return err
}

// expireFetch marks a fetch expired and cancels its operation.
func (n *Network) expireFetch(f *fetch, cancel context.CancelFunc) {
	n.mu.Lock()
	f.expired = true
	n.mu.Unlock()
	cancel()
}

// Logout asks the plugin to close one account.
func (n *Network) Logout(ctx context.Context, accountID string) error {
	c := n.usable()
	if c == nil {
		return network.ErrPluginUnavailable
	}
	defer n.track()()
	return n.call(ctx, c, n.deadlines.logout, "logout", wire.MLogout, wire.LogoutRequest{AccountID: accountID}, nil)
}

// connect wraps p in a connection and runs init on it. The returned process is never nil, so the
// caller can always abandon it.
func (n *Network) connect(ctx context.Context, p Process) (*process, network.NetworkDescriptor, error) {
	c := &process{proc: p, logins: map[string]*login{}}
	c.conn = wire.NewConn(p.Conn(), wire.Options{
		Handler:        n.serve(c),
		OnWriteTimeout: func() { _ = p.Kill() },
	})
	desc, err := n.initialize(ctx, c)
	return c, desc, err
}

// initialize runs init and checks the descriptor against the network this adapter serves.
func (n *Network) initialize(ctx context.Context, c *process) (network.NetworkDescriptor, error) {
	req := wire.InitRequest{
		API:         wire.Version,
		PluginID:    n.opts.PluginID,
		Version:     n.opts.Version,
		Network:     n.opts.NetworkID,
		AccountsDir: n.opts.AccountsDir,
	}
	if err := req.Validate(); err != nil {
		return network.NetworkDescriptor{}, err
	}
	ctx, cancel := context.WithTimeout(ctx, n.opts.InitTimeout)
	defer cancel()
	var reply wire.InitReply
	if err := c.conn.Call(ctx, wire.MInit, req, &reply); err != nil {
		return network.NetworkDescriptor{}, err
	}
	if err := reply.Validate(); err != nil {
		return network.NetworkDescriptor{}, err
	}
	desc, err := wire.DescriptorFromWire(reply.Descriptor)
	if err != nil {
		return network.NetworkDescriptor{}, err
	}
	if desc.ID != n.opts.NetworkID {
		return network.NetworkDescriptor{}, errors.New("plugin serves another network")
	}
	return desc, nil
}

// start runs the plugin's start under StartTimeout.
func (n *Network) start(ctx context.Context, c *process) error {
	ctx, cancel := context.WithTimeout(ctx, n.opts.StartTimeout)
	defer cancel()
	return c.conn.Call(ctx, wire.MStart, nil, nil)
}

// syncPause applies the desired pause state to c until c has acknowledged the latest one. When
// publish is set, c becomes current in the same critical section that checks the desired state, so
// a Pause or Resume that arrives during a restart is either applied here or sent to c afterwards.
func (n *Network) syncPause(ctx context.Context, c *process, publish bool) error {
	for {
		n.mu.Lock()
		want := n.paused
		if c.applied == want {
			if publish {
				n.cur = c
				if n.attaching == c {
					n.attaching = nil
				}
			}
			n.mu.Unlock()
			return nil
		}
		n.mu.Unlock()
		if err := n.setPause(ctx, c, want); err != nil {
			return err
		}
	}
}

// setPause sends pause or resume to c under the pause deadline and records the acknowledged state.
func (n *Network) setPause(ctx context.Context, c *process, paused bool) error {
	method := wire.MResume
	if paused {
		method = wire.MPause
	}
	if err := n.call(ctx, c, n.deadlines.pause, "pause", method, nil, nil); err != nil {
		return err
	}
	n.mu.Lock()
	c.applied = paused
	n.mu.Unlock()
	return nil
}

// call runs one RPC under the operation deadline. When that deadline fires the plugin is treated as
// unresponsive: its process is retired and killed. A request that never reached the plugin keeps
// its ErrNotSent classification, so the caller can still report it as not sent.
func (n *Network) call(ctx context.Context, c *process, d time.Duration, stage, method string, in, out any) error {
	opCtx, cancel := context.WithTimeout(ctx, d)
	defer cancel()
	err := c.conn.Call(opCtx, method, in, out)
	if err == nil || !expiredBy(ctx, opCtx) {
		return err
	}
	n.expire(c, stage)
	if errors.Is(err, wire.ErrNotSent) {
		return err
	}
	return fmt.Errorf("plugin %s: %w", stage, context.DeadlineExceeded)
}

// expiredBy reports whether op ended on its own deadline, not because the caller's ctx ended.
func expiredBy(parent, op context.Context) bool {
	return parent.Err() == nil && errors.Is(op.Err(), context.DeadlineExceeded)
}

// watch ends c when its process exits or its connection ends, then reports to the sink, once per
// login, every login that is still open. A login whose terminal step is with the sink is reported
// by that step if it fails.
func (n *Network) watch(c *process) {
	select {
	case <-c.proc.Done():
	case <-c.conn.Done():
		// An unexpected conn end kills the process. A detached one is the caller's to end.
		n.mu.Lock()
		detached := c.detached
		n.mu.Unlock()
		if !detached {
			_ = c.proc.Kill()
		}
	}
	n.mu.Lock()
	// The unexpected-EOF and exit paths both clear cur atomically with marking the process
	// departing; it stays a holder until its Done.
	n.clearCurLocked(c)
	_ = c.conn.Close()
	c.gone = true
	var sink network.EventSink
	if c.session != nil {
		sink = c.session.sink
	}
	var exiting []string
	for id, l := range c.logins {
		if l.state != loginOpen {
			continue
		}
		if sink == nil {
			delete(c.logins, id)
			continue
		}
		l.state = loginExiting
		exiting = append(exiting, id)
	}
	n.mu.Unlock()
	for _, id := range exiting {
		n.failLogin(sink, c, id)
	}
}

// failLogin reports to the sink that a login ended because its process exited.
func (n *Network) failLogin(sink network.EventSink, c *process, loginID string) {
	step, err := network.NewFailed(exitedCode, exitedMessage)
	if err != nil {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), exitedStepTimeout)
	defer cancel()
	deliveryErr := sink.LoginStep(ctx, loginID, step)
	n.mu.Lock()
	delete(c.logins, loginID)
	n.mu.Unlock()
	if deliveryErr != nil {
		n.logf("plugin %s: exit notice not delivered", n.opts.PluginID)
	}
}

// beginTerminal marks a tracked login as finishing. It reports whether the login is tracked and
// whether this terminal step may be delivered. A second terminal step for a login is refused.
func (n *Network) beginTerminal(c *process, loginID string) (tracked, ok bool) {
	n.mu.Lock()
	defer n.mu.Unlock()
	l, tracked := c.logins[loginID]
	if !tracked {
		return false, true
	}
	if l.state != loginOpen {
		return true, false
	}
	l.state = loginTerminal
	return true, true
}

// endTerminal settles a terminal step after the sink answered. A delivered step forgets the login.
// A rejected step keeps it open for the exit notice. If the process already exited, the exit notice
// is sent here, because the watcher skipped the login while its step was in flight.
func (n *Network) endTerminal(c *process, sink network.EventSink, loginID string, tracked bool, deliveryErr error) {
	if !tracked {
		return
	}
	n.mu.Lock()
	l := c.logins[loginID]
	if l == nil {
		n.mu.Unlock()
		return
	}
	if deliveryErr == nil {
		delete(c.logins, loginID)
		n.mu.Unlock()
		return
	}
	if !c.gone {
		l.state = loginOpen
		n.mu.Unlock()
		return
	}
	l.state = loginExiting
	n.mu.Unlock()
	n.failLogin(sink, c, loginID)
}

// storeClosed asks c to close a handle. A dead connection is not an acknowledgment.
func (n *Network) storeClosed(ctx context.Context, c *process, req wire.StoreCloseRequest) bool {
	if !c.alive() {
		return false
	}
	closeCtx, cancel := context.WithTimeout(ctx, n.opts.CloseTimeout)
	defer cancel()
	if err := c.conn.Call(closeCtx, wire.MStoreClose, req, nil); err != nil {
		n.note("store close", err)
		return false
	}
	return true
}

// publish makes c the current process.
func (n *Network) publish(c *process) {
	n.mu.Lock()
	n.cur = c
	n.mu.Unlock()
}

// usable returns the current process when it is live, not retired and attached.
func (n *Network) usable() *process {
	n.mu.Lock()
	defer n.mu.Unlock()
	return n.usableLocked()
}

func (n *Network) usableLocked() *process {
	c := n.cur
	if c == nil || c.retired || !c.alive() {
		return nil
	}
	return c
}

// clearCurLocked moves c out of cur; admitted holders remain tracked until Done.
func (n *Network) clearCurLocked(c *process) {
	if n.cur == c {
		n.cur = nil
	}
}

// addHolderLocked records a lease-capable process until it exits. Caller holds mu.
func (n *Network) addHolderLocked(c *process) {
	n.holders[c] = struct{}{}
	go func() {
		<-c.proc.Done()
		n.mu.Lock()
		delete(n.holders, c)
		n.mu.Unlock()
	}()
}

// admit returns the session a callback from c may use, or nil. It is checked when each callback
// arrives. Outside a stop, c must be admitted to the current session. While c's stop RPC is in
// flight, only store_delete_pending is admitted (scoped reports that), and the caller limits it to
// the logins the session left open.
func (n *Network) admit(c *process, method string) (sess *session, scoped bool) {
	n.mu.Lock()
	defer n.mu.Unlock()
	if c.stopSess != nil {
		if method == wire.MStoreDeletePending {
			return c.stopSess, true
		}
		return nil, false
	}
	if c.retired || c.session == nil || c.session != n.session {
		return nil, false
	}
	return c.session, false
}

// stoppingHasLogin reports whether loginID is one of the logins c's session left open at stop.
func (n *Network) stoppingHasLogin(c *process, loginID string) bool {
	n.mu.Lock()
	defer n.mu.Unlock()
	_, ok := c.stopLogins[loginID]
	return ok
}

// retire stops c from taking new work and kills its process. The watcher reports its logins.
func (n *Network) retire(c *process) {
	n.mu.Lock()
	c.retired = true
	n.mu.Unlock()
	n.abandon(c)
}

// expire retires c after one of its operations hit the adapter's deadline.
func (n *Network) expire(c *process, stage string) {
	n.logf("plugin %s: %s timed out", n.opts.PluginID, stage)
	n.retire(c)
}

// abandon closes c's connection and kills its process. c stays in holders until its Done.
func (n *Network) abandon(c *process) {
	_ = c.conn.Close()
	_ = c.proc.Kill()
}

// forgetLogin drops a tracked login whose start was refused.
func (n *Network) forgetLogin(c *process, loginID string) {
	n.mu.Lock()
	defer n.mu.Unlock()
	delete(c.logins, loginID)
}

// track counts one in-flight call; the returned function ends it.
func (n *Network) track() func() {
	n.mu.Lock()
	n.inFlight++
	n.mu.Unlock()
	return func() {
		n.mu.Lock()
		n.inFlight--
		n.mu.Unlock()
	}
}

// logf writes one line through Options.Logf. Callers pass only local reasons (see logReason).
func (n *Network) logf(format string, args ...any) {
	n.opts.Logf(format, args...)
}

// note logs a failed lifecycle stage with a local reason only.
func (n *Network) note(stage string, err error) {
	n.logf("plugin %s: %s failed: %s", n.opts.PluginID, stage, logReason(err))
}

// failure wraps an error from a lifecycle stage without the peer's text.
func failure(stage string, err error) error {
	return fmt.Errorf("plugin %s failed: %s", stage, logReason(err))
}

// logReason maps an error to a local allowlisted reason. Peer-supplied codes and messages never
// appear in the result.
func logReason(err error) string {
	var remote *wire.RemoteError
	switch {
	case errors.As(err, &remote):
		return "plugin_error"
	case errors.Is(err, context.DeadlineExceeded):
		return "timeout"
	case errors.Is(err, context.Canceled):
		return "canceled"
	case errors.Is(err, wire.ErrNotSent), errors.Is(err, network.ErrPluginUnavailable):
		return "unavailable"
	case errors.Is(err, network.ErrInvalid):
		return "invalid"
	default:
		return "failed"
	}
}

func (c *process) alive() bool {
	select {
	case <-c.conn.Done():
		return false
	case <-c.proc.Done():
		return false
	default:
		return true
	}
}

func withDefaults(opts Options) Options {
	if opts.InitTimeout <= 0 {
		opts.InitTimeout = defaultInitTimeout
	}
	if opts.StartTimeout <= 0 {
		opts.StartTimeout = defaultStartTimeout
	}
	if opts.CloseTimeout <= 0 {
		opts.CloseTimeout = defaultCloseTimeout
	}
	if opts.Logf == nil {
		opts.Logf = func(string, ...any) {}
	}
	return opts
}

// waitExit waits up to killWait for p to exit.
func waitExit(p Process) {
	timer := time.NewTimer(killWait)
	defer timer.Stop()
	select {
	case <-p.Done():
	case <-timer.C:
	}
}

// sendResult builds a send outcome that carries no remote id. The request id must be a canonical
// UUID; the server rejects any result that does not validate.
func sendResult(requestID string, outcome network.SendOutcome, code string) network.SendResult {
	result, err := network.NewSendResult(requestID, outcome, "", code)
	if err != nil {
		return network.SendResult{RequestID: requestID, Outcome: network.SendUnknown}
	}
	return result
}
