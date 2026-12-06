package server

import (
	"context"
	"errors"
	"testing"

	"github.com/mattv8/peppy/services/connector/bridge/network"
)

type leaseTestStore struct{ AccountStore }

func (leaseTestStore) LeaseAccount(context.Context, string, string) (network.DatabaseLease, error) {
	return network.DatabaseLease{Path: "account"}, nil
}

func (leaseTestStore) LeasePending(context.Context, string, string) (network.DatabaseLease, error) {
	return network.DatabaseLease{Path: "pending"}, nil
}

func TestLeaseAdmissionReleases(t *testing.T) {
	open := &login{network: "net"}
	s := &session{ctx: context.Background(), logins: map[string]*login{"login": open}}
	store := loginAccountStore{AccountStore: leaseTestStore{}, session: s}
	if _, err := store.LeaseAccount(context.Background(), "net", "account"); err != nil {
		t.Fatal(err)
	}
	done, ok := s.accountWork.beginLogout(accountKey{network: "net", id: "account"})
	if !ok {
		t.Fatal("logout was not admitted")
	}
	select {
	case <-done:
	default:
		t.Fatal("account admission held after lease")
	}
	if _, err := store.LeasePending(context.Background(), "net", "login"); err != nil {
		t.Fatal(err)
	}
	if !open.pendingMu.TryLock() {
		t.Fatal("pending lock held after lease")
	}
	open.pendingClosed = true
	open.pendingMu.Unlock()
	for _, tc := range []struct{ network, id string }{{"net", "login"}, {"other", "login"}, {"net", "missing"}} {
		if _, err := store.LeasePending(context.Background(), tc.network, tc.id); !errors.Is(err, errUnknownLogin) {
			t.Errorf("lease %v: %v", tc, err)
		}
	}
}

func TestNetworkErrorAliases(t *testing.T) {
	for _, pair := range []struct{ private, exported error }{
		{errAccountFenced, network.ErrAccountFenced},
		{errUnknownLogin, network.ErrUnknownLogin},
		{errForeignLogin, network.ErrWrongNetwork},
		{errMediaTooLarge, network.ErrMediaTooLarge},
		{errSessionClosed, network.ErrSessionClosed},
	} {
		if !errors.Is(pair.private, pair.exported) {
			t.Errorf("%v does not match %v", pair.private, pair.exported)
		}
	}
}
