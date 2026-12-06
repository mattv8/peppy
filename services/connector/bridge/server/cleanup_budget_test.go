package server

import (
	"context"
	"errors"
	"fmt"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

type deadlineStore struct {
	*promotionStore
	first     chan struct{}
	second    chan struct{}
	deadlines chan time.Time
}

func (s *deadlineStore) waitClose(ctx context.Context, gate <-chan struct{}) {
	deadline, ok := network.CloseDeadline(ctx)
	if ok {
		s.deadlines <- deadline
	} else {
		s.deadlines <- time.Time{}
		deadline = time.Now().Add(databaseCloseBudget)
	}
	timer := time.NewTimer(time.Until(deadline))
	defer timer.Stop()
	select {
	case <-gate:
	case <-timer.C:
	}
}

func (s *deadlineStore) DeletePending(ctx context.Context, _, _ string) error {
	s.waitClose(ctx, s.first)
	return nil
}

func (s *deadlineStore) RollbackPromotion(ctx context.Context, _, _, _ string) error {
	s.waitClose(ctx, s.second)
	return nil
}

func TestTerminalCleanupSharesCloseDeadlineAndPublicationWindow(t *testing.T) {
	shortCleanupBounds(t)
	s, base := newPromotionSession(t)
	store := &deadlineStore{promotionStore: base, first: make(chan struct{}), second: make(chan struct{}), deadlines: make(chan time.Time, 2)}
	s.stores.Accounts = store
	id := promoteLogin(t, s, base)
	for len(s.outbox) < cap(s.outbox) {
		s.outbox <- outbound{}
	}
	result := make(chan error, 1)
	go func() { result <- s.LoginStep(context.Background(), id, network.Failed{Code: "failed"}) }()
	first := <-store.deadlines
	time.Sleep(cleanupTimeout)
	close(store.first)
	second := <-store.deadlines
	if first.IsZero() || !first.Equal(second) {
		close(store.second)
		t.Fatalf("cleanup deadlines differ: %v and %v", first, second)
	}
	// Wait for the aggregate deadline while both holders have been visited; only then make
	// space for publication, which must have a fresh window.
	<-time.After(time.Until(first) + 5*time.Millisecond)
	<-s.outbox
	select {
	case err := <-result:
		if err != nil {
			t.Fatalf("terminal publication failed: %v", err)
		}
	case <-time.After(time.Second):
		t.Fatal("terminal step exceeded aggregate and publication budgets")
	}
	if open, _ := s.openLogin(id); open != nil {
		t.Fatal("terminal login remains open")
	}
}

func TestPromotionAttemptsAreBounded(t *testing.T) {
	s, accounts := newPromotionSession(t)
	id := newID()
	s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
	open, _ := s.openLogin(string(id))
	<-open.started
	wrapped := loginAccountStore{AccountStore: accounts, session: s}
	for i := 0; i < 4; i++ {
		if err := wrapped.PromotePending(context.Background(), testNetwork, string(id), fmt.Sprintf("acct-%d", i)); err != nil {
			t.Fatal(err)
		}
	}
	err := wrapped.PromotePending(context.Background(), testNetwork, string(id), "acct-4")
	if !errors.Is(err, errPromotionLimit) || accounts.accounts["acct-4"] {
		t.Fatalf("fifth destination reached the store: %v", err)
	}
	if err := wrapped.PromotePending(context.Background(), testNetwork, string(id), "acct-0"); errors.Is(err, errPromotionLimit) {
		t.Fatal("retry of a recorded destination was refused by the limit")
	}
	if err := s.LoginStep(context.Background(), string(id), network.Cancelled{}); err != nil && !errors.Is(err, context.Canceled) {
		t.Fatal(err)
	}
	if len(accounts.accounts) != 0 {
		t.Fatal("not all attempted destinations were rolled back")
	}
}
