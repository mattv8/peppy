package server

import (
	"context"
	"errors"
	"io"
	"net"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

type promotionWaitContext struct {
	context.Context
	waiting chan struct{}
	once    sync.Once
}

func (c *promotionWaitContext) Done() <-chan struct{} {
	c.once.Do(func() { close(c.waiting) })
	return c.Context.Done()
}

func TestFreshPromotionWaitsForConfirmationRelease(t *testing.T) {
	keyring := store.NewKeyring(make([]byte, 32))
	defer keyring.Close()
	accounts, err := store.OpenAccounts(filepath.Join(t.TempDir(), "accounts"), keyring)
	if err != nil {
		t.Fatal(err)
	}
	defer accounts.(io.Closer).Close()
	module := newFakeModule()
	conn, peer := net.Pipe()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Accounts: accounts}, map[string]Network{testNetwork: module})
	defer s.cleanup()
	start := func() string {
		id := newID()
		s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
		open, _ := s.openLogin(string(id))
		<-open.started
		return string(id)
	}
	old := start()
	key := accountKey{network: testNetwork, id: "acct-1"}
	if _, ok := s.accountWork.beginLogout(key); !ok {
		t.Fatal("logout not admitted")
	}
	s.accountWork.markLogoutSuccess(key)
	fresh := start()
	wrapped := loginAccountStore{AccountStore: accounts, session: s}
	if err := wrapped.PromotePending(context.Background(), testNetwork, old, key.id); !errors.Is(err, errAccountFenced) {
		t.Fatalf("stale promotion returned %v", err)
	}
	db, err := wrapped.OpenPending(context.Background(), testNetwork, fresh)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := db.Exec(`CREATE TABLE sample (value TEXT); INSERT INTO sample VALUES ('ready')`); err != nil {
		t.Fatal(err)
	}
	result := make(chan error, 1)
	waitCtx := &promotionWaitContext{Context: context.Background(), waiting: make(chan struct{})}
	var workers sync.WaitGroup
	var finishOnce sync.Once
	defer func() {
		finishOnce.Do(func() { s.accountWork.finishLogout(key, true) })
		workers.Wait()
	}()
	workers.Add(1)
	go func() {
		defer workers.Done()
		result <- wrapped.PromotePending(waitCtx, testNetwork, fresh, key.id)
	}()
	select {
	case <-waitCtx.waiting:
	case err := <-result:
		t.Fatalf("promotion returned before waiting: %v", err)
	case <-time.After(5 * time.Second):
		t.Fatal("promotion did not reach confirmation wait")
	}
	select {
	case err := <-result:
		t.Fatalf("promotion returned before confirmation release: %v", err)
	case <-time.After(100 * time.Millisecond):
	}
	open, _ := s.openLogin(fresh)
	if !open.pendingMu.TryLock() {
		t.Fatal("promotion held pending mutex while waiting for confirmation")
	}
	open.pendingMu.Unlock()
	finishOnce.Do(func() { s.accountWork.finishLogout(key, true) })
	select {
	case err := <-result:
		if err != nil {
			t.Fatalf("promotion failed after confirmation: %v", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("promotion did not resume")
	}
	account, err := accounts.OpenAccount(context.Background(), testNetwork, key.id)
	if err != nil {
		t.Fatal(err)
	}
	var value string
	if err := account.QueryRow(`SELECT value FROM sample`).Scan(&value); err != nil || value != "ready" {
		t.Fatalf("promoted data: %q, %v", value, err)
	}
}

func TestWaitingPromotionRefusesRetiredLogin(t *testing.T) {
	rig := newRig(t)
	accounts := &trackingPendingStore{AccountStore: rig.accounts, deleted: make(chan string, 1)}
	conn, peer := net.Pipe()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Accounts: accounts}, map[string]Network{testNetwork: rig.module})
	defer s.cleanup()
	key := accountKey{network: testNetwork, id: "acct-1"}
	s.accountWork.beginLogout(key)
	s.accountWork.markLogoutSuccess(key)
	id := newID()
	s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
	open, _ := s.openLogin(string(id))
	<-open.started
	wrapped := loginAccountStore{AccountStore: accounts, session: s}
	result := make(chan error, 1)
	waitCtx := &promotionWaitContext{Context: context.Background(), waiting: make(chan struct{})}
	var workers sync.WaitGroup
	var finishOnce sync.Once
	defer func() {
		finishOnce.Do(func() { s.accountWork.finishLogout(key, true) })
		workers.Wait()
	}()
	workers.Add(1)
	go func() {
		defer workers.Done()
		result <- wrapped.PromotePending(waitCtx, testNetwork, string(id), key.id)
	}()
	select {
	case <-waitCtx.waiting:
	case err := <-result:
		t.Fatalf("promotion returned before waiting: %v", err)
	case <-time.After(5 * time.Second):
		t.Fatal("promotion did not reach confirmation wait")
	}
	select {
	case err := <-result:
		t.Fatalf("promotion returned before confirmation release: %v", err)
	case <-time.After(100 * time.Millisecond):
	}
	stepDone := make(chan error, 1)
	workers.Add(1)
	go func() {
		defer workers.Done()
		stepDone <- s.LoginStep(context.Background(), string(id), network.Cancelled{})
	}()
	select {
	case err := <-stepDone:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("LoginStep blocked while promotion waited for confirmation release")
	}
	finishOnce.Do(func() { s.accountWork.finishLogout(key, true) })
	select {
	case err := <-result:
		if !errors.Is(err, errUnknownLogin) {
			t.Fatalf("retired promotion returned %v", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("retired promotion did not stop")
	}
}
