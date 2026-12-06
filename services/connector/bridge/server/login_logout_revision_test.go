package server

import (
	"context"
	"errors"
	"net"
	"os"
	"sync"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

type gatedPromotionStore struct {
	*trackingPendingStore
	once    sync.Once
	entered chan struct{}
	release chan struct{}
}

func (s *gatedPromotionStore) PromotePending(context.Context, string, string, string) error {
	s.once.Do(func() {
		close(s.entered)
		<-s.release
	})
	return nil
}

func TestPromotionDrainsBeforePurgeAndRejectsStaleRelink(t *testing.T) {
	rig := newRig(t)
	store := &gatedPromotionStore{
		trackingPendingStore: &trackingPendingStore{AccountStore: rig.accounts, deleted: make(chan string, 2)},
		entered:              make(chan struct{}), release: make(chan struct{}),
	}
	conn, peer := net.Pipe()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Host: rig.host, Accounts: store}, map[string]Network{testNetwork: rig.module})
	defer s.cleanup()
	start := func() string {
		id := newID()
		s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
		open, _ := s.openLogin(string(id))
		<-open.started
		return string(id)
	}
	old := start()
	older := start()
	wrapped := loginAccountStore{AccountStore: store, session: s}
	promoted := make(chan error, 1)
	go func() { promoted <- wrapped.PromotePending(context.Background(), testNetwork, old, "acct-1") }()
	select {
	case <-store.entered:
	case <-time.After(5 * time.Second):
		t.Fatal("promotion did not enter store")
	}
	s.logout(newID(), protocol.Logout{Network: testNetwork, AccountID: "acct-1"})
	if rig.host.purgedCount() != 0 || rig.module.logoutCount() != 0 {
		t.Fatal("logout overtook promotion")
	}
	close(store.release)
	if err := <-promoted; err != nil {
		t.Fatal(err)
	}
	s.logouts.Wait()
	if err := wrapped.PromotePending(context.Background(), testNetwork, old, "acct-1"); !errors.Is(err, errAccountFenced) {
		t.Fatalf("stale promotion returned %v", err)
	}
	if _, err := wrapped.OpenAccount(context.Background(), testNetwork, "acct-1"); !errors.Is(err, errAccountFenced) {
		t.Fatalf("fenced account open returned %v", err)
	}
	if err := s.LoginStep(context.Background(), old, network.Complete{AccountID: "acct-1", DisplayName: "Ann"}); err != nil {
		t.Fatal(err)
	}
	<-s.outbox // logout confirmation
	out := <-s.outbox
	frame, err := protocol.Decode(out.encoded[4:])
	if err != nil {
		t.Fatal(err)
	}
	step, ok := frame.Body.(protocol.LoginStepFrame)
	if !ok {
		t.Fatalf("expected login failure, got %#v", frame.Body)
	}
	if _, ok := step.Step.(protocol.Failed); !ok {
		t.Fatalf("stale completion was not failed: %#v", step.Step)
	}
	fresh := start()
	if err := wrapped.PromotePending(context.Background(), testNetwork, fresh, "acct-1"); err != nil {
		t.Fatalf("fresh promotion refused: %v", err)
	}
	if _, err := wrapped.OpenAccount(context.Background(), testNetwork, "acct-1"); !errors.Is(err, errAccountFenced) {
		t.Fatalf("promotion alone reopened account: %v", err)
	}
	if err := s.LoginStep(context.Background(), fresh, network.Complete{AccountID: "acct-1", DisplayName: "Ann"}); err != nil {
		t.Fatal(err)
	}
	if _, err := wrapped.OpenAccount(context.Background(), testNetwork, "acct-1"); errors.Is(err, errAccountFenced) {
		t.Fatal("fresh completion did not reopen account")
	}
	if err := wrapped.PromotePending(context.Background(), testNetwork, older, "acct-1"); !errors.Is(err, errAccountFenced) {
		t.Fatalf("old login promoted after another login reopened the account: %v", err)
	}
}

func TestPreLogoutLoginCompletionDoesNotReopenAccount(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	sink := awaitSink(t, rig.module)
	started := make(chan string, 2)
	rig.module.setHooks(func(_ context.Context, loginID string, _ network.EventSink) error {
		started <- loginID
		return nil
	}, nil, nil)
	startLogin := func() string {
		id := newID()
		conn.send(protocol.Frame{ID: newID(), Body: protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"}})
		return <-started
	}
	complete := func(id string, stale bool) {
		if err := sink.LoginStep(context.Background(), id, network.Complete{AccountID: "acct-1", DisplayName: "Ann"}); err != nil {
			t.Fatal(err)
		}
		frame, ok := conn.next().Body.(protocol.LoginStepFrame)
		if !ok {
			t.Fatal("login completion not delivered")
		}
		if _, failed := frame.Step.(protocol.Failed); failed != stale {
			t.Fatalf("unexpected login result: %#v", frame.Step)
		}
	}
	send := func() protocol.SendResult {
		id := newID()
		conn.send(protocol.Frame{ID: newID(), Body: protocol.Send{RequestID: id, Network: testNetwork, AccountID: "acct-1", ConversationRef: "conv-1", Text: "hello"}})
		frame := conn.next()
		result, ok := frame.Body.(protocol.SendResult)
		if !ok || result.RequestID != id {
			t.Fatalf("expected send result, got %#v", frame.Body)
		}
		return result
	}
	old := startLogin()
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	if state, ok := conn.next().Body.(protocol.AccountState); !ok || state.State != "logged_out" {
		t.Fatal("logout was not confirmed")
	}
	complete(old, true)
	if result := send(); result.Outcome != "failed" || rig.module.sendCallCount() != 0 {
		t.Fatal("pre-logout login reopened the fence")
	}
	fresh := startLogin()
	complete(fresh, false)
	if result := send(); result.Outcome != "sent" || rig.module.sendCallCount() != 1 {
		t.Fatal("new login did not reopen the fence")
	}
}

func TestFreshLoginDuringConfirmationReopensOnlyAfterLogoutFinishes(t *testing.T) {
	var work accountWork
	key := accountKey{network: testNetwork, id: "acct-1"}
	if _, ok := work.beginLogout(key); !ok {
		t.Fatal("logout not admitted")
	}
	work.markLogoutSuccess(key)
	revision, _ := work.snapshot()
	wait := work.loginCompletionWait(key, revision)
	if wait == nil {
		t.Fatal("fresh login did not wait for confirmation")
	}
	if work.admit(key) {
		work.finish(key)
		t.Fatal("fresh login reopened before confirmation enqueue finished")
	}
	if _, ok := work.beginLogout(key); ok {
		t.Fatal("duplicate logout admitted during confirmation")
	}
	work.finishLogout(key, true)
	select {
	case <-wait:
	default:
		t.Fatal("logout completion did not wake login")
	}
	work.completeLogin(key, revision)
	if !work.admit(key) {
		t.Fatal("fresh completed login did not reopen after confirmation")
	}
	work.finish(key)
}
