package server

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"os"
	"sync/atomic"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

type unjoinedModule struct {
	*fakeModule
	started chan struct{}
	release chan struct{}
	stop    chan struct{}
}

func (m *unjoinedModule) Start(context.Context, network.EventSink, network.AccountStore) error {
	close(m.started)
	<-m.release
	return nil
}

func (m *unjoinedModule) Stop(context.Context) error {
	close(m.stop)
	<-m.release
	return nil
}

func TestServeFailsWithoutReleasingUnjoinedStart(t *testing.T) {
	rig := newRig(t)
	module := &unjoinedModule{fakeModule: newFakeModule(), started: make(chan struct{}), release: make(chan struct{}), stop: make(chan struct{})}
	defer close(module.release)
	var opened atomic.Int32
	closed := make(chan struct{}, 1)
	cfg := rig.config(uint32(os.Geteuid()))
	cfg.Networks = []Network{module}
	cfg.OpenStores = func(key []byte) (Stores, error) {
		zero(key)
		opened.Add(1)
		return Stores{Host: rig.host, Accounts: rig.accounts, Close: func() error { closed <- struct{}{}; return nil }}, nil
	}
	srv, err := New(cfg)
	if err != nil {
		t.Fatal(err)
	}
	srv.startupWait = 500 * time.Millisecond
	srv.startupGrace = 100 * time.Millisecond
	defer srv.Close()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan error, 1)
	go func() { done <- srv.Serve(ctx) }()
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	<-module.started
	rig.dial(t)
	select {
	case err := <-done:
		if !errors.Is(err, errUnjoinedStart) {
			t.Fatalf("Serve returned %v, want fatal lifecycle error", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Serve blocked behind unjoined Start or Stop")
	}
	select {
	case <-module.stop:
		t.Fatal("Stop ran under unjoined Start")
	default:
	}
	select {
	case <-closed:
		t.Fatal("storage closed under unjoined Start")
	default:
	}
	if got := opened.Load(); got != 1 {
		t.Fatalf("opened %d generations, want 1", got)
	}
}

func TestServeClosesStoresAfterCooperativeStartupCancellation(t *testing.T) {
	rig := newRig(t)
	module := &gatedStartModule{fakeModule: newFakeModule(), entered: make(chan struct{}), release: make(chan error, 1)}
	closed := make(chan struct{}, 1)
	cfg := rig.config(uint32(os.Geteuid()))
	cfg.Networks = []Network{module}
	cfg.OpenStores = func(key []byte) (Stores, error) {
		zero(key)
		return Stores{Host: rig.host, Accounts: rig.accounts, Close: func() error { closed <- struct{}{}; return nil }}, nil
	}
	srv, err := New(cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer srv.Close()
	srv.startupGrace = time.Second
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan error, 1)
	go func() { done <- srv.Serve(ctx) }()
	token := newToken(t)
	rig.writeToken(t, token)
	rig.dial(t).hello(token, nil)
	<-module.entered
	cancel()
	select {
	case err := <-done:
		if err != nil {
			t.Fatalf("cooperative Serve error: %v", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Serve did not finish after cooperative cancellation")
	}
	select {
	case <-closed:
	default:
		t.Fatal("stores were not closed")
	}
}

type gatedStartModule struct {
	*fakeModule
	entered chan struct{}
	release chan error
	calls   chan struct{}
}

func (m *gatedStartModule) Start(ctx context.Context, sink network.EventSink, store network.AccountStore) error {
	close(m.entered)
	select {
	case err := <-m.release:
		if err != nil {
			return err
		}
		return m.fakeModule.Start(ctx, sink, store)
	case <-ctx.Done():
		return ctx.Err()
	}
}

func (m *gatedStartModule) LoginStart(ctx context.Context, loginID, flow string) error {
	m.calls <- struct{}{}
	return m.fakeModule.LoginStart(ctx, loginID, flow)
}

type unwindingStartModule struct {
	*fakeModule
	entered  chan struct{}
	canceled chan struct{}
	release  chan struct{}
}

func (m *unwindingStartModule) Start(ctx context.Context, _ network.EventSink, _ network.AccountStore) error {
	close(m.entered)
	<-ctx.Done()
	close(m.canceled)
	<-m.release
	return ctx.Err()
}

func TestStartupFailureWaitsForCooperativeStart(t *testing.T) {
	failing := &gatedStartModule{fakeModule: newFakeModule(), entered: make(chan struct{}), release: make(chan error, 1)}
	waiting := &unwindingStartModule{fakeModule: newNamedModule("other"), entered: make(chan struct{}), canceled: make(chan struct{}), release: make(chan struct{})}
	conn, peer := net.Pipe()
	defer conn.Close()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Host: newFakeHost(), Accounts: &fakeAccounts{}},
		map[string]Network{testNetwork: failing, "other": waiting})
	done := make(chan error, 1)
	go func() { done <- s.startNetworks() }()
	<-failing.entered
	<-waiting.entered
	failing.release <- errors.New("startup failed")
	select {
	case <-waiting.canceled:
	case <-time.After(5 * time.Second):
		t.Fatal("other Start was not canceled")
	}
	select {
	case <-done:
		t.Fatal("startup returned while canceled Start was unwinding")
	default:
	}
	close(waiting.release)
	select {
	case err := <-done:
		if err == nil {
			t.Fatal("startup failure was lost")
		}
	case <-time.After(5 * time.Second):
		t.Fatal("startup did not finish after Start unwound")
	}
}

func TestRunWaitsForNetworkReadiness(t *testing.T) {
	for _, fail := range []bool{false, true} {
		t.Run(map[bool]string{false: "success", true: "failure"}[fail], func(t *testing.T) {
			module := &gatedStartModule{fakeModule: newFakeModule(), entered: make(chan struct{}), release: make(chan error, 1), calls: make(chan struct{}, 1)}
			serverConn, clientConn := net.Pipe()
			host := newFakeHost()
			_, err := host.AppendEvent(context.Background(), protocol.Event{Network: testNetwork, AccountID: "acct-1", Kind: "message", Payload: json.RawMessage(`{"text":"hi"}`)})
			if err != nil {
				t.Fatal(err)
			}
			s := newSession(context.Background(), &Server{replay: newIDSet(protocol.MaxReplayIDs)}, serverConn,
				Stores{Host: host, Accounts: &fakeAccounts{}}, map[string]Network{testNetwork: module})
			done := make(chan struct{})
			go func() { defer close(done); s.run() }()
			defer func() {
				clientConn.Close()
				s.cancel()
				<-done
			}()
			<-module.entered
			frame := protocol.Frame{ID: newID(), Body: protocol.LoginStart{LoginID: newID(), Network: testNetwork, Flow: "qr_login"}}
			data, err := protocol.Encode(frame)
			if err != nil {
				t.Fatal(err)
			}
			sent := make(chan error, 1)
			go func() { _, err := clientConn.Write(data); sent <- err }()
			select {
			case <-module.calls:
				t.Fatal("request dispatched before Start completed")
			case <-time.After(100 * time.Millisecond):
			}
			if _, err := readFrame(clientConn, time.Now().Add(100*time.Millisecond)); err == nil {
				t.Fatal("event delivered before Start completed")
			} else if timeout, ok := err.(net.Error); !ok || !timeout.Timeout() {
				t.Fatalf("waiting for startup: %v", err)
			}
			if fail {
				module.release <- errors.New("startup failed")
				select {
				case <-done:
				case <-time.After(5 * time.Second):
					t.Fatal("session did not close after startup failure")
				}
				select {
				case <-module.calls:
					t.Fatal("request dispatched after startup failure")
				default:
				}
				return
			}
			module.release <- nil
			frame, err = readFrame(clientConn, time.Now().Add(5*time.Second))
			if err != nil {
				t.Fatalf("event not delivered after startup: %v", err)
			}
			if _, ok := frame.Body.(protocol.Event); !ok {
				t.Fatalf("expected event, got %T", frame.Body)
			}
			select {
			case <-module.calls:
			case <-time.After(5 * time.Second):
				t.Fatal("request not dispatched after startup")
			}
		})
	}
}
