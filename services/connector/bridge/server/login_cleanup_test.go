package server

import (
	"context"
	"database/sql"
	"errors"
	"net"
	"sync"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

type trackingPendingStore struct {
	AccountStore
	deleted chan string
}

type blockedPendingStore struct {
	*trackingPendingStore
	entered chan struct{}
	release chan struct{}
}

func (s *blockedPendingStore) OpenPending(context.Context, string, string) (*sql.DB, error) {
	close(s.entered)
	<-s.release
	return nil, nil
}

type failingPendingStore struct{ AccountStore }

func (s failingPendingStore) DeletePending(context.Context, string, string) error {
	return errors.New("delete failed")
}

func (s *trackingPendingStore) DeletePending(_ context.Context, _, id string) error {
	s.deleted <- id
	return nil
}

func TestTerminalLoginDeletesPendingBeforeRetiringID(t *testing.T) {
	rig := newRig(t)
	store := &trackingPendingStore{AccountStore: rig.accounts, deleted: make(chan string, 1)}
	conn, peer := net.Pipe()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Accounts: store}, map[string]Network{testNetwork: rig.module})
	defer s.cleanup()
	id := newID()
	s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
	open, _ := s.openLogin(string(id))
	<-open.started
	if err := s.LoginStep(context.Background(), string(id), network.Cancelled{}); err != nil {
		t.Fatal(err)
	}
	select {
	case deleted := <-store.deleted:
		if deleted != string(id) {
			t.Fatalf("deleted wrong pending login %q", deleted)
		}
	default:
		t.Fatal("terminal login did not delete pending store")
	}
	s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
	if current, _ := s.openLogin(string(id)); current != nil {
		t.Fatal("retired login id was reused")
	}
}

func TestPendingOperationsFenceTerminalAndRefuseLateUse(t *testing.T) {
	rig := newRig(t)
	store := &blockedPendingStore{
		trackingPendingStore: &trackingPendingStore{AccountStore: rig.accounts, deleted: make(chan string, 1)},
		entered:              make(chan struct{}), release: make(chan struct{}),
	}
	conn, peer := net.Pipe()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Accounts: store}, map[string]Network{testNetwork: rig.module})
	defer s.cleanup()
	id := newID()
	s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
	open, _ := s.openLogin(string(id))
	<-open.started
	wrapped := loginAccountStore{AccountStore: store, session: s}
	if err := wrapped.PromotePending(context.Background(), "other", string(id), "acct"); !errors.Is(err, errUnknownLogin) {
		t.Fatalf("foreign network promotion returned %v", err)
	}
	result := make(chan error, 1)
	var workers sync.WaitGroup
	var releaseOnce sync.Once
	defer func() {
		releaseOnce.Do(func() { close(store.release) })
		workers.Wait()
	}()
	workers.Add(1)
	go func() {
		defer workers.Done()
		_, err := wrapped.OpenPending(context.Background(), testNetwork, string(id))
		result <- err
	}()
	<-store.entered
	terminal := make(chan error, 1)
	workers.Add(1)
	go func() {
		defer workers.Done()
		terminal <- s.LoginStep(context.Background(), string(id), network.Cancelled{})
	}()
	// loginStep holds stepMu while waiting for the pending operation's mutex.
	waitFor(t, "terminal step holds stepMu", func() bool {
		if s.stepMu.TryLock() {
			s.stepMu.Unlock()
			return false
		}
		return true
	})
	select {
	case <-store.deleted:
		t.Fatal("cleanup overtook admitted pending open")
	case <-time.After(100 * time.Millisecond):
	}
	releaseOnce.Do(func() { close(store.release) })
	if err := <-result; err != nil {
		t.Fatal(err)
	}
	if err := <-terminal; err != nil {
		t.Fatal(err)
	}
	if _, err := wrapped.OpenPending(context.Background(), testNetwork, string(id)); !errors.Is(err, errUnknownLogin) {
		t.Fatalf("retired pending open returned %v", err)
	}
	if err := wrapped.PromotePending(context.Background(), testNetwork, string(id), "acct"); !errors.Is(err, errUnknownLogin) {
		t.Fatalf("retired promotion returned %v", err)
	}
}

func TestStartFailureDeletesPending(t *testing.T) {
	rig := newRig(t)
	store := &trackingPendingStore{AccountStore: rig.accounts, deleted: make(chan string, 1)}
	rig.module.setHooks(func(context.Context, string, network.EventSink) error {
		return errors.New("start failed")
	}, nil, nil)
	conn, peer := net.Pipe()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Accounts: store}, map[string]Network{testNetwork: rig.module})
	defer s.cleanup()
	id := newID()
	s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
	select {
	case deleted := <-store.deleted:
		if deleted != string(id) {
			t.Fatalf("deleted wrong pending login %q", deleted)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("start failure did not delete pending store")
	}
	select {
	case out := <-s.outbox:
		frame, err := protocol.Decode(out.encoded[4:])
		if err != nil {
			t.Fatal(err)
		}
		step, ok := frame.Body.(protocol.LoginStepFrame)
		if !ok {
			t.Fatalf("expected failed login step, got %#v", frame.Body)
		}
		if _, ok := step.Step.(protocol.Failed); !ok {
			t.Fatalf("expected failed login step, got %#v", step.Step)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("start failure step not emitted")
	}
}

func TestPendingDeleteFailureClosesSessionWithoutTerminal(t *testing.T) {
	rig := newRig(t)
	conn, peer := net.Pipe()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Accounts: failingPendingStore{rig.accounts}}, map[string]Network{testNetwork: rig.module})
	id := newID()
	s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
	open, _ := s.openLogin(string(id))
	<-open.started
	if err := s.LoginStep(context.Background(), string(id), network.Failed{Code: "failed"}); err == nil {
		t.Fatal("pending cleanup failure was ignored")
	}
	if s.ctx.Err() == nil {
		t.Fatal("cleanup failure did not close session")
	}
	select {
	case <-s.outbox:
		t.Fatal("terminal step emitted despite failed cleanup")
	default:
	}
}

type refusingCancelModule struct{ *fakeModule }

func (m *refusingCancelModule) LoginCancel(context.Context, string) error {
	return errors.New("refused")
}

func TestRefusedLoginCancelRetainsOpenLogin(t *testing.T) {
	module := &refusingCancelModule{fakeModule: newFakeModule()}
	conn, peer := net.Pipe()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{}, map[string]Network{testNetwork: module})
	defer s.cleanup()
	id := newID()
	s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
	open, _ := s.openLogin(string(id))
	select {
	case <-open.started:
	case <-time.After(5 * time.Second):
		t.Fatal("login did not start")
	}
	s.cancelLogin(newID(), protocol.LoginCancel{LoginID: id})
	waitFor(t, "cancel call to finish", func() bool { return len(s.loginCalls) == 0 })
	if current, _ := s.openLogin(string(id)); current != open {
		t.Fatal("refused cancel closed the login and released its pending cleanup obligation")
	}
	select {
	case out := <-s.outbox:
		frame, err := protocol.Decode(out.encoded[4:])
		if err != nil {
			t.Fatal(err)
		}
		if step, ok := frame.Body.(protocol.LoginStepFrame); ok {
			t.Fatalf("refused cancellation emitted terminal step: %#v", step.Step)
		}
	default:
	}
}
