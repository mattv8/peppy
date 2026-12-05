package server

import (
	"context"
	"net"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

type orderedLoginModule struct {
	*fakeModule
	started chan struct{}
	release chan struct{}
	inputs  chan struct{}
	cancels chan struct{}
}

func (m *orderedLoginModule) LoginStart(ctx context.Context, _, _ string) error {
	close(m.started)
	select {
	case <-m.release:
	case <-ctx.Done():
	}
	return nil
}

func (m *orderedLoginModule) LoginInput(context.Context, string, map[string]string) error {
	m.inputs <- struct{}{}
	return nil
}

func (m *orderedLoginModule) LoginCancel(context.Context, string) error {
	m.cancels <- struct{}{}
	return nil
}

func TestLoginCallsWaitForStartAndSkipClosedLogin(t *testing.T) {
	for _, action := range []string{"input", "cancel"} {
		t.Run(action, func(t *testing.T) {
			module := &orderedLoginModule{fakeModule: newFakeModule(), started: make(chan struct{}), release: make(chan struct{}), inputs: make(chan struct{}, 1), cancels: make(chan struct{}, 1)}
			conn, peer := net.Pipe()
			defer peer.Close()
			s := newSession(context.Background(), &Server{}, conn, Stores{Accounts: &fakeAccounts{}}, map[string]Network{testNetwork: module})
			defer s.cleanup()
			id := newID()
			s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
			<-module.started
			if action == "input" {
				s.loginInput(newID(), protocol.LoginInput{LoginID: id, Fields: map[string]string{"code": "1"}})
			} else {
				s.cancelLogin(newID(), protocol.LoginCancel{LoginID: id})
			}
			select {
			case <-module.inputs:
				t.Fatal("input overtook login start")
			case <-module.cancels:
				t.Fatal("cancel overtook login start")
			case <-time.After(100 * time.Millisecond):
			}
			if action == "input" {
				if err := s.LoginStep(context.Background(), string(id), network.Cancelled{}); err != nil {
					t.Fatal(err)
				}
			}
			close(module.release)
			if action == "cancel" {
				select {
				case <-module.cancels:
				case <-time.After(5 * time.Second):
					t.Fatal("cancel did not run after login start")
				}
			} else {
				waitFor(t, "login input to finish", func() bool { return len(s.loginCalls) == 0 })
				select {
				case <-module.inputs:
					t.Fatal("input reached a closed login")
				default:
				}
			}
		})
	}
}

type disconnectLoginModule struct {
	*orderedLoginModule
	stopped chan struct{}
}

func (m *disconnectLoginModule) LoginStart(context.Context, string, string) error {
	close(m.started)
	<-m.release
	return nil
}

func (m *disconnectLoginModule) Stop(context.Context) error {
	close(m.stopped)
	return nil
}

func TestDisconnectUsesStopWithoutOvertakingLoginStart(t *testing.T) {
	module := &disconnectLoginModule{orderedLoginModule: &orderedLoginModule{
		fakeModule: newFakeModule(), started: make(chan struct{}), release: make(chan struct{}),
		inputs: make(chan struct{}, 1), cancels: make(chan struct{}, 1),
	}, stopped: make(chan struct{})}
	conn, peer := net.Pipe()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{}, map[string]Network{testNetwork: module})
	s.startLogin(newID(), protocol.LoginStart{LoginID: newID(), Network: testNetwork, Flow: "qr_login"})
	<-module.started
	s.cleanup()
	select {
	case <-module.cancels:
		t.Fatal("cleanup canceled login before LoginStart returned")
	default:
	}
	select {
	case <-module.stopped:
	default:
		t.Fatal("cleanup did not stop the provider")
	}
	close(module.release)
}
