package server

import (
	"context"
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
	network string
	step    uint32
	calls   sync.Mutex
}

// moduleSink is the sink one network receives before network.Scope wraps it. It refuses login
// steps for logins that this network did not start.
type moduleSink struct {
	session *session
	network string
}

// LoginStep forwards a step only for a login this network started.
func (m moduleSink) LoginStep(ctx context.Context, loginID string, step network.LoginStep) error {
	if !m.session.ownsLogin(m.network, loginID) {
		return errForeignLogin
	}
	return m.session.LoginStep(ctx, loginID, step)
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
	open := &login{network: body.Network}
	s.stepMu.Lock()
	if _, exists := s.logins[loginID]; exists {
		s.stepMu.Unlock()
		s.replyError(replyTo, "duplicate_login")
		return
	}
	if len(s.logins) >= protocol.MaxActiveLogins {
		s.stepMu.Unlock()
		s.replyError(replyTo, "login_limit")
		return
	}
	s.logins[loginID] = open
	s.stepMu.Unlock()

	go func() {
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
		open.calls.Lock()
		defer open.calls.Unlock()
		if err := module.LoginInput(s.ctx, loginID, body.Fields); err != nil {
			log.Printf("bridge: login input rejected")
		}
	}()
}

// cancelLogin asks the network to stop a login. If the network cannot, the host closes the login
// itself with a cancelled step so the slot is freed. It shares the login's call lock with input.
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
		open.calls.Lock()
		defer open.calls.Unlock()
		if err := module.LoginCancel(s.ctx, loginID); err != nil {
			_ = s.LoginStep(s.ctx, loginID, network.Cancelled{})
		}
	}()
}

// LoginStep is the host's entry point for sign-in steps. Each step gets the next stepSeq for
// its login. A terminal step closes the login. Steps go out under stepMu so their order holds.
func (s *session) LoginStep(ctx context.Context, loginID string, step network.LoginStep) error {
	wire, err := loginStepOf(step)
	if err != nil {
		return err
	}
	s.stepMu.Lock()
	defer s.stepMu.Unlock()
	open, ok := s.logins[loginID]
	if !ok {
		return errUnknownLogin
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
	open.step++
	if isTerminalStep(wire) {
		delete(s.logins, loginID)
	}
	return nil
}

// ownsLogin reports whether loginID is open and was started by networkID.
func (s *session) ownsLogin(networkID, loginID string) bool {
	s.stepMu.Lock()
	defer s.stepMu.Unlock()
	open, ok := s.logins[loginID]
	return ok && open.network == networkID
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

// loginNetwork returns the network of an open login, or nil when no such login is open.
func (s *session) loginNetwork(loginID string) Network {
	_, module := s.openLogin(loginID)
	return module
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
