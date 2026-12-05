package network

import (
	"context"
	"database/sql"
	"errors"
	"testing"
)

// recordingInner records every call it receives, so a test can prove a rejected call never
// reached it.
type recordingInner struct {
	events []Event
	states []AccountState
	steps  []string
	calls  []string
}

func (r *recordingInner) LoginStep(_ context.Context, loginID string, _ LoginStep) error {
	r.steps = append(r.steps, loginID)
	return nil
}

func (r *recordingInner) AccountState(_ context.Context, s AccountState) error {
	r.states = append(r.states, s)
	return nil
}

func (r *recordingInner) Event(_ context.Context, ev Event) error {
	r.events = append(r.events, ev)
	return nil
}

func (r *recordingInner) OpenAccount(_ context.Context, network, accountID string) (*sql.DB, error) {
	r.calls = append(r.calls, "OpenAccount:"+network+":"+accountID)
	return nil, nil
}

func (r *recordingInner) OpenPending(_ context.Context, network, loginID string) (*sql.DB, error) {
	r.calls = append(r.calls, "OpenPending:"+network+":"+loginID)
	return nil, nil
}

func (r *recordingInner) PromotePending(_ context.Context, network, loginID, accountID string) error {
	r.calls = append(r.calls, "PromotePending:"+network+":"+loginID+":"+accountID)
	return nil
}

func (r *recordingInner) DeleteAccount(_ context.Context, network, accountID string) error {
	r.calls = append(r.calls, "DeleteAccount:"+network+":"+accountID)
	return nil
}

func (r *recordingInner) DeletePending(_ context.Context, network, loginID string) error {
	r.calls = append(r.calls, "DeletePending:"+network+":"+loginID)
	return nil
}

func mustEvent(t *testing.T, network, accountID string) Event {
	t.Helper()
	ev, err := NewEvent(network, accountID, EventMessage, []byte(`{"text":"hi"}`))
	if err != nil {
		t.Fatalf("NewEvent: %v", err)
	}
	return ev
}

func mustState(t *testing.T, network, accountID string) AccountState {
	t.Helper()
	s, err := NewAccountState(network, accountID, AccountConnected, "Name")
	if err != nil {
		t.Fatalf("NewAccountState: %v", err)
	}
	return s
}

func TestScopeAcceptsOwnNetwork(t *testing.T) {
	inner := &recordingInner{}
	sink, store := Scope("a", inner, inner)
	ctx := context.Background()

	if err := sink.Event(ctx, mustEvent(t, "a", "acc")); err != nil {
		t.Fatalf("own event rejected: %v", err)
	}
	if err := sink.AccountState(ctx, mustState(t, "a", "acc")); err != nil {
		t.Fatalf("own state rejected: %v", err)
	}
	if _, err := store.OpenAccount(ctx, "a", "acc"); err != nil {
		t.Fatalf("own OpenAccount rejected: %v", err)
	}
	if err := store.DeletePending(ctx, "a", "login"); err != nil {
		t.Fatalf("own DeletePending rejected: %v", err)
	}
	if len(inner.events) != 1 || len(inner.states) != 1 || len(inner.calls) != 2 {
		t.Fatalf("own calls not forwarded: events=%d states=%d calls=%v", len(inner.events), len(inner.states), inner.calls)
	}
}

func TestScopeRejectsForeignSinkData(t *testing.T) {
	inner := &recordingInner{}
	sink, _ := Scope("a", inner, inner)
	ctx := context.Background()

	err := sink.Event(ctx, mustEvent(t, "b", "acc"))
	if !errors.Is(err, ErrWrongNetwork) {
		t.Fatalf("foreign event: got %v, want ErrWrongNetwork", err)
	}
	err = sink.AccountState(ctx, mustState(t, "b", "acc"))
	if !errors.Is(err, ErrWrongNetwork) {
		t.Fatalf("foreign state: got %v, want ErrWrongNetwork", err)
	}
	if len(inner.events) != 0 || len(inner.states) != 0 {
		t.Fatalf("inner sink reached: events=%d states=%d", len(inner.events), len(inner.states))
	}
}

func TestScopeRejectsForeignStoreCalls(t *testing.T) {
	inner := &recordingInner{}
	_, store := Scope("a", inner, inner)
	ctx := context.Background()

	checks := map[string]error{}
	_, checks["OpenAccount"] = store.OpenAccount(ctx, "b", "acc")
	_, checks["OpenPending"] = store.OpenPending(ctx, "b", "login")
	checks["PromotePending"] = store.PromotePending(ctx, "b", "login", "acc")
	checks["DeleteAccount"] = store.DeleteAccount(ctx, "b", "acc")
	checks["DeletePending"] = store.DeletePending(ctx, "b", "login")
	for name, err := range checks {
		if !errors.Is(err, ErrWrongNetwork) {
			t.Errorf("%s: got %v, want ErrWrongNetwork", name, err)
		}
	}
	if len(inner.calls) != 0 {
		t.Fatalf("inner store reached: %v", inner.calls)
	}
}

func TestScopesDoNotLeakAcrossModules(t *testing.T) {
	// B and A share one inner sink and store. A's scoped wrappers must not reach or change B's data.
	shared := &recordingInner{}
	bSink, bStore := Scope("b", shared, shared)
	aSink, aStore := Scope("a", shared, shared)
	ctx := context.Background()

	if err := bSink.Event(ctx, mustEvent(t, "b", "bacc")); err != nil {
		t.Fatalf("B's own event: %v", err)
	}
	if _, err := bStore.OpenAccount(ctx, "b", "bacc"); err != nil {
		t.Fatalf("B's own open: %v", err)
	}

	if err := aSink.Event(ctx, mustEvent(t, "b", "bacc")); !errors.Is(err, ErrWrongNetwork) {
		t.Fatalf("A emitting as B: got %v", err)
	}
	if err := aSink.AccountState(ctx, mustState(t, "b", "bacc")); !errors.Is(err, ErrWrongNetwork) {
		t.Fatalf("A state as B: got %v", err)
	}
	if _, err := aStore.OpenAccount(ctx, "b", "bacc"); !errors.Is(err, ErrWrongNetwork) {
		t.Fatalf("A opening B's account: got %v", err)
	}
	if err := aStore.DeleteAccount(ctx, "b", "bacc"); !errors.Is(err, ErrWrongNetwork) {
		t.Fatalf("A deleting B's account: got %v", err)
	}
	if err := aStore.DeletePending(ctx, "b", "login"); !errors.Is(err, ErrWrongNetwork) {
		t.Fatalf("A deleting B's pending: got %v", err)
	}

	// B's data stays intact: exactly B's own event and open reached the shared sink and store.
	if len(shared.events) != 1 || shared.events[0].AccountID != "bacc" {
		t.Fatalf("B's events changed: %+v", shared.events)
	}
	if len(shared.calls) != 1 || shared.calls[0] != "OpenAccount:b:bacc" {
		t.Fatalf("B's store calls changed: %v", shared.calls)
	}
}
