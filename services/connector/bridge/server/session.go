package server

import (
	"context"
	"errors"
	"log"
	"net"
	"sync"
	"time"

	"github.com/google/uuid"
	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

const (
	// deliverBatch is how many pending events are read from the store at once.
	deliverBatch   = 64
	startupTimeout = 10 * time.Second
	// cleanupTimeout bounds the network calls made when a connection ends.
	// maxLoginCalls caps the login input and cancel calls in flight on one connection.
	maxLoginCalls = 4
	// maxLogoutCalls caps the logouts in flight on one connection.
	maxLogoutCalls = 2
	// maxSendsInFlight caps the send attempts running on one connection.
	maxSendsInFlight = 8
)

// These bounds are variables so tests can shorten them.
var (
	cleanupTimeout      = 5 * time.Second
	databaseCloseBudget = network.DatabaseCloseBudget
)

// quietGrace is how long a session stays unquiet after its networks have started, so a session that
// has just joined is not switched out at once. Tests shorten it.
var quietGrace = 30 * time.Second

var (
	errSessionClosed  = network.ErrSessionClosed
	errReplayedFrame  = errors.New("frame id was already seen")
	errDirection      = errors.New("frame type is not accepted from this peer")
	errUnmatchedReply = errors.New("replyTo matches no frame")
	errAckWithoutID   = errors.New("ack must name the event it acknowledges in replyTo")
	errUnjoinedStart  = errors.New("bridge: network startup did not stop")
)

// ackHistory remembers the sequence of up to limit acknowledged events, forgetting the oldest
// first. It makes a repeated ack idempotent and bounds the memory a connection keeps.
type ackHistory struct {
	limit int
	seqs  map[protocol.WireUUID]uint64
	order []protocol.WireUUID
}

func newAckHistory(limit int) *ackHistory {
	return &ackHistory{limit: limit, seqs: make(map[protocol.WireUUID]uint64, limit)}
}

func (h *ackHistory) add(id protocol.WireUUID, seq uint64) {
	if _, ok := h.seqs[id]; ok {
		return
	}
	if len(h.order) >= h.limit {
		delete(h.seqs, h.order[0])
		h.order = h.order[1:]
	}
	h.order = append(h.order, id)
	h.seqs[id] = seq
}

func (h *ackHistory) seq(id protocol.WireUUID) (uint64, bool) {
	seq, ok := h.seqs[id]
	return seq, ok
}

// outbound is one encoded frame waiting for the writer. A media chunk frame holds fetched bytes,
// so the writer zeroes it once the write has finished, whether or not the write succeeded.
type outbound struct {
	encoded   []byte
	sensitive bool
	ready     <-chan struct{}
}

// session is one authenticated connection. Every outbound frame is encoded by the code that
// produces it and queued on outbox; a single writer goroutine writes them in order. Events are
// delivered from the host store by deliverLoop, so redelivery after reconnect is the same path.
type session struct {
	srv                     *Server
	conn                    net.Conn
	stores                  Stores
	networks                map[string]Network
	ctx                     context.Context
	cancel                  context.CancelFunc
	outbox                  chan outbound
	observeWrite            func(encoded []byte, sensitive bool)
	notify                  chan struct{}
	ackedThrough            uint64
	afterLogoutConfirmation func() // test hook, called after confirmation is queued

	// admitMu gates admission against EndSessionIfQuiet. Work is admitted only while closing is false,
	// and the quiet check runs under this lock, so each call is either counted as in flight or refused.
	// Lock order: admitMu, then stepMu, then mu.
	admitMu sync.Mutex
	closing bool
	// readyAt is when startNetworks finished, guarded by admitMu. It is zero until then.
	readyAt time.Time

	outboxMu      sync.Mutex
	outboxStopped bool
	enqueues      sync.WaitGroup
	writer        sync.WaitGroup

	stepMu     sync.Mutex
	logins     map[string]*login
	usedLogins map[string]struct{}

	// loginCalls, logoutCalls and sendSlots are semaphores over the work in flight.
	loginCalls  chan struct{}
	logoutCalls chan struct{}
	sendSlots   chan struct{}
	// logouts tracks the erasures running in the background, so cleanup can wait for them.
	logouts     sync.WaitGroup
	accountWork accountWork

	mu         sync.Mutex
	eventIDs   map[protocol.WireUUID]uint64 // delivered event frame id -> seq, not yet acknowledged
	delivered  uint64
	acked      *ackHistory // acknowledged event frame id -> seq, bounded
	fetches    map[string]context.CancelFunc
	rustPaused bool
	storeFull  bool
	// Pause state. applyPause runs on one goroutine and applies the latest wanted state.
	pauseWanted  bool
	pauseApplied bool
	pauseRunning bool
}

func newSession(parent context.Context, srv *Server, conn net.Conn, stores Stores, networks map[string]Network) *session {
	ctx, cancel := context.WithCancel(parent)
	return &session{
		srv:          srv,
		conn:         conn,
		stores:       stores,
		networks:     networks,
		ctx:          ctx,
		cancel:       cancel,
		outbox:       make(chan outbound, protocol.MaxQueuedCallback),
		observeWrite: srv.observeWrite,
		notify:       make(chan struct{}, 1),
		logins:       make(map[string]*login),
		usedLogins:   make(map[string]struct{}),
		loginCalls:   make(chan struct{}, maxLoginCalls),
		logoutCalls:  make(chan struct{}, maxLogoutCalls),
		sendSlots:    make(chan struct{}, maxSendsInFlight),
		eventIDs:     make(map[protocol.WireUUID]uint64),
		acked:        newAckHistory(protocol.MaxReplayIDs),
		fetches:      make(map[string]context.CancelFunc),
	}
}

// acquire takes one slot without waiting. It reports false when every slot is taken, so callers
// refuse the work instead of queueing it.
func acquire(slots chan struct{}) bool {
	select {
	case slots <- struct{}{}:
		return true
	default:
		return false
	}
}

func release(slots chan struct{}) {
	<-slots
}

// run serves the connection until it ends, then tears it down.
func (s *session) run() (fatal error) {
	defer func() {
		if errors.Is(fatal, errUnjoinedStart) {
			s.cleanupOutbox()
		} else {
			s.cleanup()
		}
	}()
	// A cursor beyond the sequences the store issued means the store was recreated. It is clamped
	// to the store's bound, so delivery restarts from there and nothing past the bound is deleted.
	maxSeq, err := s.stores.Host.MaxSeq(s.ctx)
	if err != nil {
		log.Printf("bridge: reading store bound failed")
		return nil
	}
	cursor := min(s.ackedThrough, maxSeq)
	if cursor != s.ackedThrough {
		log.Printf("bridge: hello ackedThrough is beyond the store; redelivering from the store bound")
	}
	if err := s.stores.Host.AckThrough(s.ctx, cursor); err != nil {
		log.Printf("bridge: applying hello ackedThrough failed")
		return nil
	}
	s.writer.Add(1)
	go s.writeLoop()
	if err := s.startNetworks(); err != nil {
		log.Printf("bridge: network startup failed")
		if errors.Is(err, errUnjoinedStart) {
			return errUnjoinedStart
		}
		return nil
	}
	s.admitMu.Lock()
	s.readyAt = time.Now()
	s.admitMu.Unlock()
	go s.deliverLoop(cursor)
	if err := s.reportInFlightSends(); err != nil {
		log.Printf("bridge: reporting in-flight sends failed")
		return nil
	}
	for {
		frame, err := readFrame(s.conn, time.Time{})
		if err != nil {
			var unsupported protocol.UnsupportedError
			if errors.As(err, &unsupported) {
				s.replyError(unsupported.ID, "unsupported")
				continue
			}
			return nil
		}
		if err := s.dispatch(frame); err != nil {
			return nil
		}
	}
}

// dispatch routes one authenticated inbound frame. An error closes the connection.
func (s *session) dispatch(frame protocol.Frame) error {
	if !s.srv.replay.add(frame.ID) {
		return errReplayedFrame
	}
	switch body := frame.Body.(type) {
	case protocol.LoginStart:
		s.startLogin(frame.ID, body)
	case protocol.LoginInput:
		s.loginInput(frame.ID, body)
	case protocol.LoginCancel:
		s.cancelLogin(frame.ID, body)
	case protocol.Ack:
		return s.acknowledge(frame, body)
	case protocol.MediaFetch:
		s.startMedia(body)
	case protocol.MediaCancel:
		s.cancelMedia(body)
	case protocol.Send:
		s.startSend(frame.ID, body)
	case protocol.Logout:
		s.logout(frame.ID, body)
	case protocol.Pause:
		s.changePause(func(p *session) { p.rustPaused = true })
	case protocol.Resume:
		s.changePause(func(p *session) { p.rustPaused = false })
	case protocol.ErrorBody:
		// The worker reports its own failures; nothing to do.
	default:
		// Hello after authentication, and frames only the host sends, are protocol violations.
		return errDirection
	}
	return nil
}

// acknowledge applies an ack. The replyTo must name a delivered event, and the ack's seq must
// equal that event's exact seq. A repeat of an acknowledged event with the same seq is a no-op.
// Anything else is a protocol error that closes the connection before the store is touched.
func (s *session) acknowledge(frame protocol.Frame, body protocol.Ack) error {
	if frame.ReplyTo == nil {
		return errAckWithoutID
	}
	seq := uint64(body.Seq)
	s.mu.Lock()
	if eventSeq, pending := s.eventIDs[*frame.ReplyTo]; pending {
		if eventSeq != seq {
			s.mu.Unlock()
			return errUnmatchedReply
		}
	} else if acked, ok := s.acked.seq(*frame.ReplyTo); ok {
		s.mu.Unlock()
		if acked != seq {
			return errUnmatchedReply
		}
		return nil
	} else {
		s.mu.Unlock()
		return errUnmatchedReply
	}
	s.mu.Unlock()
	if err := s.stores.Host.AckThrough(s.ctx, seq); err != nil {
		return err
	}
	s.mu.Lock()
	for id, eventSeq := range s.eventIDs {
		if eventSeq <= seq {
			delete(s.eventIDs, id)
			s.acked.add(id, eventSeq)
		}
	}
	s.mu.Unlock()
	s.changePause(func(p *session) { p.storeFull = false })
	s.wake()
	return nil
}

// changePause mutates the pause reasons and asks applyPause to bring the networks in line with
// the combined state. Requests made while it runs coalesce into the latest state, so one
// goroutine per session is enough. A network may call back into the sink without deadlocking,
// because this never waits for the networks.
func (s *session) changePause(mutate func(*session)) {
	s.mu.Lock()
	mutate(s)
	s.pauseWanted = s.rustPaused || s.storeFull
	start := !s.pauseRunning
	s.pauseRunning = true
	s.mu.Unlock()
	if start {
		go s.applyPause()
	}
}

// applyPause calls Pause or Resume on every network until the applied state matches the wanted
// state, then exits.
func (s *session) applyPause() {
	for {
		s.mu.Lock()
		want := s.pauseWanted
		if want == s.pauseApplied {
			s.pauseRunning = false
			s.mu.Unlock()
			return
		}
		s.pauseApplied = want
		s.mu.Unlock()
		for _, module := range s.networks {
			if want {
				_ = module.Pause(s.ctx)
			} else {
				_ = module.Resume(s.ctx)
			}
		}
	}
}

// startNetworks starts every enabled network behind its own scope. Each network sees only its
// own events, account states and stores, and only its own logins can be stepped by it.
func (s *session) startNetworks() error {
	results := make(chan error, len(s.networks))
	for id, module := range s.networks {
		sink, accounts := network.Scope(id, moduleSink{session: s, network: id}, loginAccountStore{AccountStore: s.stores.Accounts, session: s})
		go func(module Network) {
			results <- module.Start(s.ctx, sink, accounts)
		}(module)
	}
	timeout := s.srv.startupWait
	if timeout <= 0 {
		timeout = startupTimeout
	}
	timer := time.NewTimer(timeout)
	defer timer.Stop()
	remaining := len(s.networks)
	for remaining > 0 {
		select {
		case err := <-results:
			remaining--
			if err == nil {
				continue
			}
			s.stop()
			if !s.waitStarts(results, remaining) {
				return errUnjoinedStart
			}
			return err
		case <-timer.C:
			s.stop()
			if !s.waitStarts(results, remaining) {
				return errUnjoinedStart
			}
			return context.DeadlineExceeded
		case <-s.ctx.Done():
			s.stop()
			if !s.waitStarts(results, remaining) {
				return errUnjoinedStart
			}
			return s.ctx.Err()
		}
	}
	return s.ctx.Err()
}

func (s *session) waitStarts(results <-chan error, remaining int) bool {
	timeout := s.srv.startupGrace
	if timeout <= 0 {
		timeout = cleanupTimeout
	}
	timer := time.NewTimer(timeout)
	defer timer.Stop()
	for remaining > 0 {
		select {
		case <-results:
			remaining--
		case <-timer.C:
			log.Printf("bridge: network startup did not stop")
			return false
		}
	}
	return true
}

// reportInFlightSends answers, as unknown, every send that was in flight when the host last
// stopped. Each is finished in the ledger, so it is never transmitted again.
func (s *session) reportInFlightSends() error {
	ids, err := s.stores.Host.InFlightSends(s.ctx)
	if err != nil {
		return err
	}
	for _, id := range ids {
		result := protocol.SendResult{RequestID: protocol.WireUUID(id), Outcome: "unknown"}
		if err := s.stores.Host.FinishSend(s.ctx, id, result); err != nil {
			return err
		}
		if err := s.enqueue(s.ctx, protocol.Frame{ID: newWireID(), Body: result}); err != nil {
			return err
		}
	}
	return nil
}

// deliverLoop sends stored events in seq order after ackedThrough, and pauses while too many
// delivered events are unacknowledged.
func (s *session) deliverLoop(cursor uint64) {
	for {
		if s.ctx.Err() != nil {
			return
		}
		slots := s.availableCallbackSlots()
		if slots <= 0 {
			s.waitForChange()
			continue
		}
		revision, changed := s.accountWork.snapshot()
		rows, err := s.stores.Host.Pending(s.ctx, cursor, min(deliverBatch, slots))
		if err != nil {
			log.Printf("bridge: reading pending events failed")
			s.stop()
			return
		}
		if len(rows) == 0 {
			select {
			case <-s.notify:
			case <-changed:
			case <-s.ctx.Done():
			}
			continue
		}
		for _, row := range rows {
			key := accountKey{network: row.Body.Network, id: row.Body.AccountID}
			admitted, wait := s.accountWork.admitDelivery(key, revision)
			if !admitted {
				if wait != nil {
					select {
					case <-wait:
					case <-s.ctx.Done():
						return
					}
				}
				break
			}
			err := s.deliver(row)
			s.accountWork.finish(key)
			if err != nil {
				s.stop()
				return
			}
			cursor = row.Seq
		}
	}
}

func (s *session) deliver(row StoredEvent) error {
	id := newWireID()
	s.mu.Lock()
	s.eventIDs[id] = row.Seq
	s.delivered = row.Seq
	s.mu.Unlock()
	body := row.Body
	body.Seq = protocol.DecimalU64(row.Seq)
	return s.enqueue(s.ctx, protocol.Frame{ID: id, Body: body})
}

func (s *session) availableCallbackSlots() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return protocol.MaxQueuedCallback - len(s.eventIDs)
}

func (s *session) waitForChange() {
	select {
	case <-s.notify:
	case <-s.ctx.Done():
	}
}

// wake tells deliverLoop that new events or acks exist. A pending signal is enough.
func (s *session) wake() {
	select {
	case s.notify <- struct{}{}:
	default:
	}
}

// enqueue encodes a frame, which validates it, and queues the bytes for the writer.
func (s *session) enqueue(ctx context.Context, frame protocol.Frame) error {
	return s.enqueueWhenReady(ctx, frame, nil)
}

func (s *session) enqueueWhenReady(ctx context.Context, frame protocol.Frame, ready <-chan struct{}) error {
	s.outboxMu.Lock()
	if s.outboxStopped {
		s.outboxMu.Unlock()
		return errSessionClosed
	}
	s.enqueues.Add(1)
	s.outboxMu.Unlock()
	defer s.enqueues.Done()

	encoded, err := protocol.Encode(frame)
	if err != nil {
		return err
	}
	_, media := frame.Body.(protocol.MediaChunk)
	select {
	case s.outbox <- outbound{encoded: encoded, sensitive: media, ready: ready}:
		return nil
	case <-ctx.Done():
		s.clearOutbound(outbound{encoded: encoded, sensitive: media})
		return ctx.Err()
	case <-s.ctx.Done():
		s.clearOutbound(outbound{encoded: encoded, sensitive: media})
		return errSessionClosed
	}
}

func (s *session) replyError(replyTo protocol.WireUUID, code string) {
	_ = s.enqueue(s.ctx, protocol.Frame{
		ID:      newWireID(),
		ReplyTo: &replyTo,
		Body:    protocol.ErrorBody{Code: code},
	})
}

func (s *session) writeLoop() {
	defer s.writer.Done()
	for {
		select {
		case <-s.ctx.Done():
			return
		case out := <-s.outbox:
			if out.ready != nil {
				select {
				case <-out.ready:
				case <-s.ctx.Done():
					s.clearOutbound(out)
					return
				}
			}
			err := s.write(out.encoded)
			s.clearOutbound(out)
			if err != nil {
				s.stop()
				return
			}
		}
	}
}

func (s *session) clearOutbound(out outbound) {
	if out.sensitive {
		zero(out.encoded)
		if s.observeWrite != nil {
			s.observeWrite(out.encoded, true)
		}
	}
}

func (s *session) write(encoded []byte) error {
	if err := s.conn.SetWriteDeadline(time.Now().Add(writeTimeout)); err != nil {
		return err
	}
	_, err := s.conn.Write(encoded)
	return err
}

// stop ends the session: it cancels every call and closes the socket, which unblocks the reader.
func (s *session) stop() {
	s.outboxMu.Lock()
	s.outboxStopped = true
	s.outboxMu.Unlock()
	s.cancel()
	_ = s.conn.Close()
}

// cleanup stops the networks and closes the stores.
func (s *session) cleanup() {
	s.cleanupOutbox()
	ctx, cancel := context.WithTimeout(context.Background(), cleanupTimeout)
	defer cancel()
	for _, module := range s.networks {
		_ = module.Stop(ctx)
	}
	s.waitLogouts()
	s.cleanupOpenLogins()
	closeStores(s.stores)
}

// cleanupOpenLogins rolls back promotions whose logins never reached a terminal step.
func (s *session) cleanupOpenLogins() {
	s.stepMu.Lock()
	defer s.stepMu.Unlock()
	for id, open := range s.logins {
		open.pendingMu.Lock()
		open.pendingClosed = true
		if len(open.promotionAttempts) != 0 {
			ctx, cancel := context.WithTimeout(context.Background(), cleanupTimeout+databaseCloseBudget)
			if err := s.rollbackPromotions(ctx, id, open, ""); err != nil {
				log.Printf("bridge: login rollback_failed")
			}
			cancel()
		}
		open.pendingMu.Unlock()
		delete(s.logins, id)
	}
}

func (s *session) cleanupOutbox() {
	s.stop()
	s.enqueues.Wait()
	s.writer.Wait()
	for {
		select {
		case out := <-s.outbox:
			s.clearOutbound(out)
		default:
			return
		}
	}
}

// waitLogouts gives running logout erasures a bounded time to finish, so the stores are not closed
// under them. A logout that overruns the bound is abandoned; its erase may then fail.
func (s *session) waitLogouts() {
	done := make(chan struct{})
	go func() {
		s.logouts.Wait()
		close(done)
	}()
	// Logout may wait cleanupTimeout for account work, then cleanupTimeout for purge RPCs,
	// followed by databaseCloseBudget for process exit before unlinking.
	timer := time.NewTimer(2*cleanupTimeout + databaseCloseBudget)
	defer timer.Stop()
	select {
	case <-done:
	case <-timer.C:
		log.Printf("bridge: logout erase still running at disconnect; closing stores")
	}
}

// Event is the EventSink entry point. It checks and canonicalizes the event before anything is
// stored, so a refused event leaves no pending row. It persists the event before returning. At
// the store bound it pauses the networks and returns ErrStoreFull, so the network holds the event.
func (s *session) Event(ctx context.Context, ev network.Event) error {
	key := accountKey{network: ev.Network, id: ev.AccountID}
	if !s.accountWork.admit(key) {
		return errAccountFenced
	}
	defer s.accountWork.finish(key)
	body, err := protocol.CanonicalEvent(eventOf(ev))
	if err != nil {
		return err
	}
	if _, err := s.stores.Host.AppendEvent(ctx, body); err != nil {
		if errors.Is(err, ErrStoreFull) {
			s.changePause(func(p *session) { p.storeFull = true })
		}
		return err
	}
	s.wake()
	return nil
}

// AccountState is the EventSink entry point for account state changes.
func (s *session) AccountState(ctx context.Context, state network.AccountState) error {
	if err := state.Validate(); err != nil {
		return err
	}
	key := accountKey{network: state.Network, id: state.AccountID}
	admitted, consumed := s.accountWork.admitAccountState(key, state.State == network.AccountLoggedOut)
	if consumed {
		return nil
	}
	if !admitted {
		return errAccountFenced
	}
	defer s.accountWork.finish(key)
	return s.enqueue(ctx, protocol.Frame{ID: newWireID(), Body: accountStateOf(state)})
}

// admitCall takes one slot of slots for a send, login or logout call. It refuses the call when the
// session is closing or every slot is taken. Callers must not hold admitMu.
func (s *session) admitCall(slots chan struct{}) bool {
	s.admitMu.Lock()
	defer s.admitMu.Unlock()
	return !s.closing && acquire(slots)
}

// closeIfQuiet marks the session closing when it is quiet and past its grace. It reports whether it did.
// The check and the mark happen under admitMu, so no call is admitted between them.
func (s *session) closeIfQuiet() bool {
	s.admitMu.Lock()
	defer s.admitMu.Unlock()
	if s.closing || s.readyAt.IsZero() || time.Since(s.readyAt) < quietGrace || !s.idle() {
		return false
	}
	s.closing = true
	return true
}

// endIfQuiet ends the session when closeIfQuiet succeeds.
func (s *session) endIfQuiet() bool {
	if !s.closeIfQuiet() {
		return false
	}
	s.stop()
	return true
}

// idle reports whether no send, login, logout or media work is in flight, and no login is open.
// Callers must hold admitMu, or accept that admission may race the answer.
func (s *session) idle() bool {
	if len(s.sendSlots) > 0 || len(s.loginCalls) > 0 || len(s.logoutCalls) > 0 {
		return false
	}
	s.stepMu.Lock()
	openLogins := len(s.logins)
	s.stepMu.Unlock()
	s.mu.Lock()
	defer s.mu.Unlock()
	return openLogins == 0 && len(s.fetches) == 0
}

func (s *Server) setActive(sess *session) {
	s.activeMu.Lock()
	defer s.activeMu.Unlock()
	s.active = sess
}

func (s *Server) activeSession() *session {
	s.activeMu.Lock()
	defer s.activeMu.Unlock()
	return s.active
}

// EndSession ends the active worker session, if any, as a lost connection would. It returns false when
// no session is active. The worker reconnects on its own.
func (s *Server) EndSession() bool {
	sess := s.activeSession()
	if sess == nil {
		return false
	}
	sess.stop()
	return true
}

// EndSessionIfQuiet ends the active session only if it is quiet, atomically with admission: no send,
// login, logout or media call can be admitted between the check and the end. It returns false when no
// session is active, the session is still starting, or work is in flight.
func (s *Server) EndSessionIfQuiet() bool {
	sess := s.activeSession()
	if sess == nil {
		return false
	}
	return sess.endIfQuiet()
}

// Quiet reports whether no session is active, or the active session has no send, login, logout or media
// work in flight.
func (s *Server) Quiet() bool {
	sess := s.activeSession()
	return sess == nil || sess.idle()
}

func newWireID() protocol.WireUUID {
	return protocol.NewWireUUID(uuid.New())
}
