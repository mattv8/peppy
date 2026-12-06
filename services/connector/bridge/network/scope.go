package network

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
)

// ErrWrongNetwork reports a call or DTO that names a network other than the one the scope
// belongs to. The wrapped text names the network that was refused.
var ErrWrongNetwork = errors.New("network scope mismatch")

// Scope returns an EventSink and AccountStore that only accept data for networkID. A call for
// any other network fails with ErrWrongNetwork before the inner sink or store is reached.
//
// LoginStep is not checked: the sink receives only a login id, and the interface gives no
// hook to learn which logins a network started. The host owns login ids and must check them.
func Scope(networkID string, sink EventSink, store AccountStore) (EventSink, AccountStore) {
	return scopedSink{networkID: networkID, inner: sink}, scopedStore{networkID: networkID, inner: store}
}

type scopedSink struct {
	networkID string
	inner     EventSink
}

func (s scopedSink) LoginStep(ctx context.Context, loginID string, step LoginStep) error {
	return s.inner.LoginStep(ctx, loginID, step)
}

func (s scopedSink) AccountState(ctx context.Context, state AccountState) error {
	if err := s.check(state.Network); err != nil {
		return err
	}
	return s.inner.AccountState(ctx, state)
}

func (s scopedSink) Event(ctx context.Context, ev Event) error {
	if err := s.check(ev.Network); err != nil {
		return err
	}
	return s.inner.Event(ctx, ev)
}

func (s scopedSink) check(network string) error {
	return checkScope(s.networkID, network)
}

type scopedStore struct {
	networkID string
	inner     AccountStore
}

func (s scopedStore) LeaseAccount(ctx context.Context, network, accountID string) (DatabaseLease, error) {
	if err := checkScope(s.networkID, network); err != nil {
		return DatabaseLease{}, err
	}
	inner, ok := s.inner.(KeyedAccountStore)
	if !ok {
		return DatabaseLease{}, errors.New("store does not support database leases")
	}
	return inner.LeaseAccount(ctx, network, accountID)
}

func (s scopedStore) LeasePending(ctx context.Context, network, loginID string) (DatabaseLease, error) {
	if err := checkScope(s.networkID, network); err != nil {
		return DatabaseLease{}, err
	}
	inner, ok := s.inner.(KeyedAccountStore)
	if !ok {
		return DatabaseLease{}, errors.New("store does not support database leases")
	}
	return inner.LeasePending(ctx, network, loginID)
}

func (s scopedStore) OpenAccount(ctx context.Context, network, accountID string) (*sql.DB, error) {
	if err := checkScope(s.networkID, network); err != nil {
		return nil, err
	}
	return s.inner.OpenAccount(ctx, network, accountID)
}

func (s scopedStore) OpenPending(ctx context.Context, network, loginID string) (*sql.DB, error) {
	if err := checkScope(s.networkID, network); err != nil {
		return nil, err
	}
	return s.inner.OpenPending(ctx, network, loginID)
}

func (s scopedStore) PromotePending(ctx context.Context, network, loginID, accountID string) error {
	if err := checkScope(s.networkID, network); err != nil {
		return err
	}
	return s.inner.PromotePending(ctx, network, loginID, accountID)
}

func (s scopedStore) DeleteAccount(ctx context.Context, network, accountID string) error {
	if err := checkScope(s.networkID, network); err != nil {
		return err
	}
	return s.inner.DeleteAccount(ctx, network, accountID)
}

func (s scopedStore) DeletePending(ctx context.Context, network, loginID string) error {
	if err := checkScope(s.networkID, network); err != nil {
		return err
	}
	return s.inner.DeletePending(ctx, network, loginID)
}

func checkScope(want, got string) error {
	if got != want {
		return fmt.Errorf("%w: %q is not %q", ErrWrongNetwork, got, want)
	}
	return nil
}
