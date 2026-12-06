package network

import (
	"context"
	"errors"
	"testing"
)

func TestScopedLeaseRejectsWrongNetwork(t *testing.T) {
	store := scopedStore{networkID: "right"}
	if _, err := store.LeaseAccount(context.Background(), "wrong", "account"); !errors.Is(err, ErrWrongNetwork) {
		t.Fatalf("account lease: %v", err)
	}
	if _, err := store.LeasePending(context.Background(), "wrong", "login"); !errors.Is(err, ErrWrongNetwork) {
		t.Fatalf("pending lease: %v", err)
	}
}
