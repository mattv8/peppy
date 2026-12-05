package server

import (
	"context"
	"database/sql"
	"errors"
	"log"
	"sync"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

var (
	errUnknownLogin = errors.New("unknown login")
	errForeignLogin = errors.New("login was started by another network")
)

// login is one open sign-in. step is the last stepSeq sent for it. calls serializes the input
// and cancel calls the host makes into the network for this login.
type login struct {
	network           string
	step              uint32
	calls             sync.Mutex
	started           chan struct{}
	pendingMu         sync.Mutex
	pendingClosed     bool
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
	if !hasLoginFlow(descriptorOf(module), body.Flow) {
		s.replyError(replyTo, "unknown_flow")
		return
	}
	loginID := string(body.LoginID)
	open := &login{network: body.Network, started: make(chan struct{})}
	s.stepMu.Lock()
	if _, exists := s.usedLogins[loginID]; exists {
		s.stepMu.Unlock()
		s.replyError(replyTo, "duplicate_login")
		return
	}
	if len(s.usedLogins) >= protocol.MaxReplayIDs {
		s.stepMu.Unlock()
		s.replyError(replyTo, "login_limit")
		return
	}
	if len(s.logins) >= protocol.MaxActiveLogins {
		s.stepMu.Unlock()
		s.replyError(replyTo, "login_limit")
		return
	}
	open.admissionRevision, _ = s.accountWork.snapshot()
	s.logins[loginID] = open
	s.usedLogins[loginID] = struct{}{}
	s.stepMu.Unlock()

	go func() {
		defer close(open.started)
		if err := module.LoginStart(s.ctx, loginID, body.Flow); err != nil {
			log.Printf("bridge: login start failed on %s", body.Network)
			_ = s.LoginStep(s.ctx, loginID, network.Failed{Code: "start_failed"})
		}
	}()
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
	if !acquire(s.loginCalls) {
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
	if !acquire(s.loginCalls) {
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
	open, ok := s.logins[loginID]
	if networkID != "" && (!ok || open.network != networkID) {
		return errForeignLogin
	}
	if !ok {
		return errUnknownLogin
	}
	if complete, ok := wire.(protocol.Complete); ok {
		key := accountKey{network: open.network, id: complete.AccountID}
		for {
			wait := s.accountWork.loginCompletionWait(key, open.admissionRevision)
			if wait == nil {
				break
			}
			select {
			case <-wait:
			case <-ctx.Done():
				return ctx.Err()
			case <-s.ctx.Done():
				return errSessionClosed
			}
		}
		if !s.accountWork.admitRelink(key, open.admissionRevision) {
			wire = protocol.Failed{Type: "failed", Code: "login_stale"}
		} else {
			defer s.accountWork.finish(key)
		}
	}
	if isTerminalStep(wire) {
		open.pendingMu.Lock()
		open.pendingClosed = true
		cleanupCtx, cancel := context.WithTimeout(context.Background(), cleanupTimeout)
		err := s.stores.Accounts.DeletePending(cleanupCtx, open.network, loginID)
		if err == nil {
			err = cleanupCtx.Err()
		}
		cancel()
		open.pendingMu.Unlock()
		if err != nil {
			s.stop()
			return err
		}
	}
	frame := protocol.Frame{
		ID: newWireID(),
		Body: protocol.LoginStepFrame{
			LoginID: protocol.WireUUID(loginID),
			StepSeq: open.step + 1,
			Step:    wire,
		},
	}
	if err := s.enqueue(ctx, frame); err != nil {
		return err
	}
	if complete, ok := wire.(protocol.Complete); ok {
		s.accountWork.completeLogin(accountKey{network: open.network, id: complete.AccountID}, open.admissionRevision)
	}
	open.step++
	if isTerminalStep(wire) {
		delete(s.logins, loginID)
	}
	return nil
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
