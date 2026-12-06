package server

import (
	"context"
	"net"
	"os"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

type delayedPendingStore struct{ AccountStore }

type delayedAccountStore struct {
	AccountStore
	entered chan struct{}
	purged  chan struct{}
}

func (s delayedAccountStore) DeleteAccount(context.Context, string, string) error {
	close(s.entered)
	time.Sleep(2*cleanupTimeout + databaseCloseBudget/2)
	close(s.purged)
	return nil
}

func (s delayedPendingStore) DeletePending(ctx context.Context, _, _ string) error {
	time.Sleep(2 * cleanupTimeout)
	return ctx.Err()
}

func shortCleanupBounds(t *testing.T) {
	t.Helper()
	oldCleanup, oldBudget := cleanupTimeout, databaseCloseBudget
	cleanupTimeout, databaseCloseBudget = 40*time.Millisecond, 200*time.Millisecond
	t.Cleanup(func() { cleanupTimeout, databaseCloseBudget = oldCleanup, oldBudget })
}

func TestTerminalPendingDeletionUsesCloseBudget(t *testing.T) {
	shortCleanupBounds(t)
	rig := newRig(t)
	conn, peer := net.Pipe()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Accounts: delayedPendingStore{rig.accounts}}, map[string]Network{testNetwork: rig.module})
	defer s.cleanup()
	id := newID()
	s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
	open, _ := s.openLogin(string(id))
	<-open.started
	if err := s.LoginStep(context.Background(), string(id), network.Cancelled{}); err != nil {
		t.Fatal(err)
	}
	if s.ctx.Err() != nil {
		t.Fatal("successful cleanup stopped the session")
	}
	select {
	case out := <-s.outbox:
		frame, err := protocol.Decode(out.encoded[4:])
		if err != nil {
			t.Fatal(err)
		}
		if _, ok := frame.Body.(protocol.LoginStepFrame); !ok {
			t.Fatalf("expected terminal step, got %T", frame.Body)
		}
	default:
		t.Fatal("terminal step not delivered")
	}
}

type selfDeletingModule struct {
	*fakeModule
	store network.AccountStore
}

func (m *selfDeletingModule) Start(ctx context.Context, sink network.EventSink, store network.AccountStore) error {
	m.store = store
	return m.fakeModule.Start(ctx, sink, store)
}

func (m *selfDeletingModule) Logout(ctx context.Context, accountID string) error {
	return m.store.DeleteAccount(ctx, testNetwork, accountID)
}

func TestLogoutAllowsNetworkToDeleteAccount(t *testing.T) {
	rig := newRig(t)
	module := &selfDeletingModule{fakeModule: rig.module}
	cfg := rig.config(uint32(os.Geteuid()))
	cfg.Networks = []Network{module}
	serveWith(t, cfg)
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	id := newID()
	conn.send(protocol.Frame{ID: id, Body: protocol.Logout{Network: testNetwork, AccountID: "acct"}})
	reply := conn.next()
	state, ok := reply.Body.(protocol.AccountState)
	if !ok || state.State != "logged_out" || reply.ReplyTo == nil || *reply.ReplyTo != id {
		t.Fatalf("expected logged_out confirmation, got %#v", reply)
	}
	if rig.accounts.deletedCount() != 2 {
		t.Fatalf("expected network and server deletes, got %d", rig.accounts.deletedCount())
	}
}

func TestDisconnectWaitsForCloseBudget(t *testing.T) {
	shortCleanupBounds(t)
	rig := newRig(t)
	conn, peer := net.Pipe()
	defer peer.Close()
	closed := make(chan struct{})
	store := delayedAccountStore{AccountStore: rig.accounts, entered: make(chan struct{}), purged: make(chan struct{})}
	s := newSession(context.Background(), &Server{}, conn, Stores{Host: rig.host, Accounts: store, Close: func() error { close(closed); return nil }}, map[string]Network{testNetwork: rig.module})
	s.logout(newID(), protocol.Logout{Network: testNetwork, AccountID: "acct"})
	<-store.entered
	s.cleanup()
	select {
	case <-store.purged:
	default:
		t.Fatal("stores closed before logout purge completed")
	}
	select {
	case <-closed:
	default:
		t.Fatal("stores were not closed")
	}
}
