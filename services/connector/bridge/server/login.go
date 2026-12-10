package server

import (
	"context"
	"database/sql"
	"errors"
	"log"
	"sync"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	pluginwire "github.com/mattv8/peppy/services/connector/bridge/plugin/wire"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

var (
	errUnknownLogin   = network.ErrUnknownLogin
	errForeignLogin   = network.ErrWrongNetwork
	errPromotionLimit = errors.New("login promotion attempt limit reached")
)

const maxPromotionAttempts = 4

// login is one open sign-in. step is the last stepSeq sent for it. calls serializes the input
// and cancel calls the host makes into the network for this login.
type login struct {
	network           string
	step              uint32
	calls             sync.Mutex
	started           chan struct{}
	pendingMu         sync.Mutex
	pendingClosed     bool
	promotionAttempts map[string]struct{} // guarded by pendingMu
	admissionRevision uint64
}

type loginAccountStore struct {
	AccountStore
	session *session
}

func (s loginAccountStore) OpenAccount(ctx context.Context, networkID, accountID string) (*sql.DB, error) {
	key := accountKey{network: networkID, id: accountID}
	if !s.session.accountWork.admit(key) {
		return nil, errAccountFenced
	}
	defer s.session.accountWork.finish(key)
	return s.AccountStore.OpenAccount(ctx, networkID, accountID)
}

func (s loginAccountStore) LeaseAccount(ctx context.Context, networkID, accountID string) (network.DatabaseLease, error) {
	key := accountKey{network: networkID, id: accountID}
	if !s.session.accountWork.admit(key) {
		return network.DatabaseLease{}, errAccountFenced
	}
	defer s.session.accountWork.finish(key)
	store, ok := s.AccountStore.(network.KeyedAccountStore)
	if !ok {
		return network.DatabaseLease{}, errors.New("store does not support database leases")
	}
	return store.LeaseAccount(ctx, networkID, accountID)
}

func (s loginAccountStore) LeasePending(ctx context.Context, networkID, loginID string) (network.DatabaseLease, error) {
	open, err := s.pendingLogin(networkID, loginID)
	if err != nil {
		return network.DatabaseLease{}, err
	}
	open.pendingMu.Lock()
	defer open.pendingMu.Unlock()
	if open.pendingClosed || s.session.ctx.Err() != nil {
		return network.DatabaseLease{}, errUnknownLogin
	}
	store, ok := s.AccountStore.(network.KeyedAccountStore)
	if !ok {
		return network.DatabaseLease{}, errors.New("store does not support database leases")
	}
	return store.LeasePending(ctx, networkID, loginID)
}

func (s loginAccountStore) pendingLogin(networkID, loginID string) (*login, error) {
	s.session.stepMu.Lock()
	defer s.session.stepMu.Unlock()
	open := s.session.logins[loginID]
	if open == nil || open.network != networkID {
		return nil, errUnknownLogin
	}
	return open, nil
}

func (s loginAccountStore) OpenPending(ctx context.Context, networkID, loginID string) (*sql.DB, error) {
	open, err := s.pendingLogin(networkID, loginID)
	if err != nil {
		return nil, err
	}
	open.pendingMu.Lock()
	defer open.pendingMu.Unlock()
	if open.pendingClosed || s.session.ctx.Err() != nil {
		return nil, errUnknownLogin
	}
	return s.AccountStore.OpenPending(ctx, networkID, loginID)
}

func (s loginAccountStore) PromotePending(ctx context.Context, networkID, loginID, accountID string) error {
	open, err := s.pendingLogin(networkID, loginID)
	if err != nil {
		return err
	}
	key := accountKey{network: networkID, id: accountID}
	for {
		if err := ctx.Err(); err != nil {
			return err
		}
		if wait := s.session.accountWork.loginCompletionWait(key, open.admissionRevision); wait != nil {
			select {
			case <-wait:
				continue
			case <-ctx.Done():
				return ctx.Err()
			case <-s.session.ctx.Done():
				return errSessionClosed
			}
		}
		current, err := s.pendingLogin(networkID, loginID)
		if err != nil || current != open {
			return errUnknownLogin
		}
		open.pendingMu.Lock()
		if open.pendingClosed || s.session.ctx.Err() != nil {
			open.pendingMu.Unlock()
			return errUnknownLogin
		}
		if err := ctx.Err(); err != nil {
			open.pendingMu.Unlock()
			return err
		}
		if open.promotionAttempts == nil {
			open.promotionAttempts = make(map[string]struct{})
		}
		if _, exists := open.promotionAttempts[accountID]; !exists && len(open.promotionAttempts) >= maxPromotionAttempts {
			open.pendingMu.Unlock()
			return errPromotionLimit
		}
		open.promotionAttempts[accountID] = struct{}{}
		admitted, wait := s.session.accountWork.admitRelinkOrWait(key, open.admissionRevision)
		if admitted {
			defer open.pendingMu.Unlock()
			defer s.session.accountWork.finish(key)
			return s.AccountStore.PromotePending(ctx, networkID, loginID, accountID)
		}
		open.pendingMu.Unlock()
		if wait == nil {
			return errAccountFenced
		}
		select {
		case <-wait:
		case <-ctx.Done():
			return ctx.Err()
		case <-s.session.ctx.Done():
			return errSessionClosed
		}
	}
}

// moduleSink is the sink one network receives before network.Scope wraps it. It refuses login
// steps for logins that this network did not start.
type moduleSink struct {
	session *session
	network string
}

// LoginStep forwards a step only for a login this network started.
func (m moduleSink) LoginStep(ctx context.Context, loginID string, step network.LoginStep) error {
	return m.session.loginStep(ctx, loginID, step, m.network)
}

// AccountState forwards an account state change.
func (m moduleSink) AccountState(ctx context.Context, state network.AccountState) error {
	return m.session.AccountState(ctx, state)
}

// Event forwards an event.
func (m moduleSink) Event(ctx context.Context, ev network.Event) error {
	return m.session.Event(ctx, ev)
}

// startLogin opens a sign-in on a network flow. At most protocol.MaxActiveLogins may be open.
func (s *session) startLogin(replyTo protocol.WireUUID, body protocol.LoginStart) {
	module, ok := s.networks[body.Network]
	if !ok {
		s.replyError(replyTo, "unknown_network")
		return
	}
	if !hasLoginFlow(pluginwire.DescriptorToWire(module.Descriptor()), body.Flow) {
		s.replyError(replyTo, "unknown_flow")
		return
	}
	loginID := string(body.LoginID)
	open := &login{network: body.Network, started: make(chan struct{})}
	if code := s.reserveLogin(loginID, open); code != "" {
		s.replyError(replyTo, code)
		return
	}

	go func() {
		defer close(open.started)
		if err := module.LoginStart(s.ctx, loginID, body.Flow); err != nil {
			log.Printf("bridge: login start failed on %s", body.Network)
			_ = s.LoginStep(s.ctx, loginID, network.Failed{Code: "start_failed"})
		}
	}()
}

// reserveLogin records a new open login. It returns the refusal code, or "" when the login is admitted.
// A closing session admits nothing.
func (s *session) reserveLogin(loginID string, open *login) string {
	s.admitMu.Lock()
	defer s.admitMu.Unlock()
	s.stepMu.Lock()
	defer s.stepMu.Unlock()
	_, exists := s.usedLogins[loginID]
	switch {
	case s.closing:
		return "busy"
	case exists:
		return "duplicate_login"
	case len(s.usedLogins) >= protocol.MaxReplayIDs, len(s.logins) >= protocol.MaxActiveLogins:
		return "login_limit"
	}
	open.admissionRevision, _ = s.accountWork.snapshot()
	s.logins[loginID] = open
	s.usedLogins[loginID] = struct{}{}
	return ""
}

// loginInput forwards user-entered values to an open login. Inputs and cancels for one login run
// one at a time, and at most maxLoginCalls run across the connection; the rest are refused.
func (s *session) loginInput(replyTo protocol.WireUUID, body protocol.LoginInput) {
	loginID := string(body.LoginID)
	open, module := s.openLogin(loginID)
	if open == nil {
		s.replyError(replyTo, "not_found")
		return
	}
	if !s.admitCall(s.loginCalls) {
		s.replyError(replyTo, "busy")
		return
	}
	go func() {
		defer release(s.loginCalls)
		select {
		case <-open.started:
		case <-s.ctx.Done():
			return
		}
		open.calls.Lock()
		defer open.calls.Unlock()
		if !s.loginIsOpen(loginID, open) {
			return
		}
		if err := module.LoginInput(s.ctx, loginID, body.Fields); err != nil {
			log.Printf("bridge: login input rejected")
		}
	}()
}

// cancelLogin asks the network to stop a login. A refusal retains the open login for retry.
// It shares the login's call lock with input.
func (s *session) cancelLogin(replyTo protocol.WireUUID, body protocol.LoginCancel) {
	loginID := string(body.LoginID)
	open, module := s.openLogin(loginID)
	if open == nil {
		s.replyError(replyTo, "not_found")
		return
	}
	if !s.admitCall(s.loginCalls) {
		s.replyError(replyTo, "busy")
		return
	}
	go func() {
		defer release(s.loginCalls)
		select {
		case <-open.started:
		case <-s.ctx.Done():
			return
		}
		open.calls.Lock()
		defer open.calls.Unlock()
		if !s.loginIsOpen(loginID, open) {
			return
		}
		if err := module.LoginCancel(s.ctx, loginID); err != nil {
			s.replyError(replyTo, "failed")
		}
	}()
}

// LoginStep is the host's entry point for sign-in steps. Each step gets the next stepSeq for
// its login. A terminal step closes the login. Steps go out under stepMu so their order holds.
func (s *session) LoginStep(ctx context.Context, loginID string, step network.LoginStep) error {
	return s.loginStep(ctx, loginID, step, "")
}

func (s *session) loginStep(ctx context.Context, loginID string, step network.LoginStep, networkID string) error {
	wire, err := loginStepOf(step)
	if err != nil {
		return err
	}
	s.stepMu.Lock()
	defer s.stepMu.Unlock()
	open, err := s.lookupLoginStep(loginID, networkID)
	if err != nil {
		return err
	}
	var terminalErr error
	if complete, ok := wire.(protocol.Complete); ok {
		var release func()
		wire, release, terminalErr = s.admitCompletion(ctx, open, complete)
		defer release()
	}
	if isTerminalStep(wire) {
		defer delete(s.logins, loginID)
		if err := s.closeLoginPending(loginID, open, wire); err != nil {
			log.Printf("bridge: login cleanup_failed")
			s.stop()
			return err
		}
	}
	if terminalErr != nil {
		log.Printf("bridge: login terminal_publish_failed")
		return terminalErr
	}
	return s.publishLoginStep(ctx, loginID, open, wire)
}

// lookupLoginStep returns the open login a step addresses. A non-empty networkID must be the
// network that started the login.
func (s *session) lookupLoginStep(loginID, networkID string) (*login, error) {
	open, ok := s.logins[loginID]
	if networkID != "" && (!ok || open.network != networkID) {
		return nil, errForeignLogin
	}
	if !ok {
		return nil, errUnknownLogin
	}
	return open, nil
}

// admitCompletion waits until the account has no competing login work, then admits the relink
// for complete. It returns the step to publish, and release, which ends the admission. A failed
// wait returns a login_stale failure with the error to report; a refused admission returns a
// login_stale failure and no error.
func (s *session) admitCompletion(ctx context.Context, open *login, complete protocol.Complete) (protocol.LoginStep, func(), error) {
	key := accountKey{network: open.network, id: complete.AccountID}
	if err := s.waitLoginCompletion(ctx, key, open); err != nil {
		return loginStaleFailure(), func() {}, err
	}
	if !s.accountWork.admitRelink(key, open.admissionRevision) {
		return loginStaleFailure(), func() {}, nil
	}
	return complete, func() { s.accountWork.finish(key) }, nil
}

// waitLoginCompletion blocks while another login holds the account's completion slot. It returns
// the context error or errSessionClosed when the wait ends early.
func (s *session) waitLoginCompletion(ctx context.Context, key accountKey, open *login) error {
	for {
		wait := s.accountWork.loginCompletionWait(key, open.admissionRevision)
		if wait == nil {
			return nil
		}
		select {
		case <-wait:
		case <-ctx.Done():
			return ctx.Err()
		case <-s.ctx.Done():
			return errSessionClosed
		}
	}
}

func loginStaleFailure() protocol.LoginStep {
	return protocol.Failed{Type: "failed", Code: "login_stale"}
}

// closeLoginPending marks the login closed for pending-store access, deletes its pending record
// and rolls back promotions that the terminal step does not keep. It must run under stepMu.
func (s *session) closeLoginPending(loginID string, open *login, wire protocol.LoginStep) error {
	open.pendingMu.Lock()
	open.pendingClosed = true
	cleanupCtx, cancel := context.WithTimeout(context.Background(), cleanupTimeout+databaseCloseBudget)
	deadline, _ := cleanupCtx.Deadline()
	cleanupCtx = network.WithCloseDeadline(cleanupCtx, deadline)
	err := s.stores.Accounts.DeletePending(cleanupCtx, open.network, loginID)
	err = errors.Join(err, s.rollbackPromotions(cleanupCtx, loginID, open, keptAccount(wire)))
	cancel()
	open.pendingMu.Unlock()
	return err
}

// keptAccount returns the account a completed login keeps, or "" for any other step.
func keptAccount(wire protocol.LoginStep) string {
	if complete, ok := wire.(protocol.Complete); ok {
		return complete.AccountID
	}
	return ""
}

// publishLoginStep sends the step as the login's next frame and advances its step sequence. It
// must run under stepMu.
func (s *session) publishLoginStep(ctx context.Context, loginID string, open *login, wire protocol.LoginStep) error {
	frame := protocol.Frame{
		ID: newWireID(),
		Body: protocol.LoginStepFrame{
			LoginID: protocol.WireUUID(loginID),
			StepSeq: open.step + 1,
			Step:    wire,
		},
	}
	if complete, ok := wire.(protocol.Complete); ok {
		s.accountWork.completeLogin(accountKey{network: open.network, id: complete.AccountID}, open.admissionRevision)
	}
	publishCtx := ctx
	if isTerminalStep(wire) {
		var cancel context.CancelFunc
		publishCtx, cancel = context.WithTimeout(context.WithoutCancel(ctx), cleanupTimeout)
		defer cancel()
	}
	if err := s.enqueue(publishCtx, frame); err != nil {
		if isTerminalStep(wire) {
			log.Printf("bridge: login terminal_publish_failed")
		}
		return err
	}
	open.step++
	return nil
}

type promotionRollbackStore interface {
	RollbackPromotion(context.Context, string, string, string) error
}

// rollbackPromotions is called with pendingMu held; stores without promotion ownership are no-ops.
func (s *session) rollbackPromotions(ctx context.Context, loginID string, open *login, kept string) error {
	store, ok := s.stores.Accounts.(promotionRollbackStore)
	if !ok {
		return nil
	}
	var err error
	for account := range open.promotionAttempts {
		if account != kept {
			err = errors.Join(err, store.RollbackPromotion(ctx, open.network, loginID, account))
		}
	}
	return err
}

// openLogin returns the open login and its network, or nil when no such login is open.
func (s *session) openLogin(loginID string) (*login, Network) {
	s.stepMu.Lock()
	defer s.stepMu.Unlock()
	open, ok := s.logins[loginID]
	if !ok {
		return nil, nil
	}
	return open, s.networks[open.network]
}

// loginIsOpen checks the same login remains active after waiting for its call lock.
func (s *session) loginIsOpen(loginID string, open *login) bool {
	s.stepMu.Lock()
	defer s.stepMu.Unlock()
	return s.ctx.Err() == nil && s.logins[loginID] == open
}

func isTerminalStep(step protocol.LoginStep) bool {
	switch step.(type) {
	case protocol.Complete, protocol.Failed, protocol.Cancelled:
		return true
	default:
		return false
	}
}

func hasLoginFlow(descriptor protocol.NetworkDescriptor, flow string) bool {
	for _, candidate := range descriptor.LoginFlows {
		if candidate.ID == flow {
			return true
		}
	}
	return false
}
