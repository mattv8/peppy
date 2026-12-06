package server

import (
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

type promotionStore struct {
	AccountStore
	accounts       map[string]bool
	owners         map[string]string
	pendingDeleted int
	failPromotion  bool
}

type ownedTestAccounts struct {
	AccountStore
	owners map[string]string
}

func (s *ownedTestAccounts) PromotePending(ctx context.Context, networkID, loginID, accountID string) error {
	if err := s.AccountStore.PromotePending(ctx, networkID, loginID, accountID); err != nil {
		return err
	}
	s.owners[accountID] = loginID
	return nil
}

func (s *ownedTestAccounts) RollbackPromotion(ctx context.Context, networkID, loginID, accountID string) error {
	if s.owners[accountID] != loginID {
		return nil
	}
	delete(s.owners, accountID)
	return s.AccountStore.DeleteAccount(ctx, networkID, accountID)
}

func TestPromotionRenameLostReplyRollsBackDatabase(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "accounts")
	keyring := store.NewKeyring(make([]byte, 32))
	defer keyring.Close()
	accounts, err := store.OpenAccounts(dir, keyring)
	if err != nil {
		t.Fatal(err)
	}
	defer accounts.(io.Closer).Close()
	owned := &ownedTestAccounts{AccountStore: accounts, owners: make(map[string]string)}
	conn, peer := net.Pipe()
	defer peer.Close()
	module := newFakeModule()
	s := newSession(context.Background(), &Server{}, conn, Stores{Accounts: owned}, map[string]Network{testNetwork: module})
	defer s.cleanup()
	wrapped := loginAccountStore{AccountStore: owned, session: s}
	promote := func() string {
		id := newID()
		s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
		open, _ := s.openLogin(string(id))
		<-open.started
		if _, err := wrapped.OpenPending(context.Background(), testNetwork, string(id)); err != nil {
			t.Fatal(err)
		}
		if err := wrapped.PromotePending(context.Background(), testNetwork, string(id), "acct"); err != nil {
			t.Fatal(err)
		}
		return string(id)
	}
	digest := sha256.Sum256([]byte("account\x00" + testNetwork + "\x00acct"))
	path := filepath.Join(dir, fmt.Sprintf("account-%x.db", digest))
	first := promote()
	if _, err := os.Stat(path); err != nil {
		t.Fatalf("promotion did not rename account: %v", err)
	}
	if err := s.LoginStep(context.Background(), first, network.Failed{Code: "failed"}); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("unconfirmed account still exists: %v", err)
	}
	second := promote()
	if err := s.LoginStep(context.Background(), second, network.Complete{AccountID: "acct", DisplayName: "Account"}); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(path); err != nil {
		t.Fatalf("completed account missing: %v", err)
	}
}

func (s *promotionStore) PromotePending(_ context.Context, _, login, account string) error {
	if s.accounts[account] {
		return errors.New("account exists")
	}
	s.accounts[account] = true
	s.owners[account] = login
	if s.failPromotion {
		return errors.New("failure after rename")
	}
	return nil
}

func (s *promotionStore) DeletePending(context.Context, string, string) error {
	s.pendingDeleted++
	return nil
}

func (s *promotionStore) DeleteAccount(_ context.Context, _, account string) error {
	delete(s.accounts, account)
	delete(s.owners, account)
	return nil
}

func (s *promotionStore) RollbackPromotion(_ context.Context, _, login, account string) error {
	if s.owners[account] == login {
		delete(s.accounts, account)
		delete(s.owners, account)
	}
	return nil
}

func newPromotionSession(t *testing.T) (*session, *promotionStore) {
	t.Helper()
	rig := newRig(t)
	store := &promotionStore{AccountStore: rig.accounts, accounts: make(map[string]bool), owners: make(map[string]string)}
	conn, peer := net.Pipe()
	t.Cleanup(func() { peer.Close() })
	s := newSession(context.Background(), &Server{}, conn, Stores{Accounts: store}, map[string]Network{testNetwork: rig.module})
	t.Cleanup(s.cleanup)
	return s, store
}

func promoteLogin(t *testing.T, s *session, store *promotionStore) string {
	t.Helper()
	id := newID()
	s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
	open, _ := s.openLogin(string(id))
	<-open.started
	wrapped := loginAccountStore{AccountStore: store, session: s}
	if err := wrapped.PromotePending(context.Background(), testNetwork, string(id), "acct"); err != nil {
		t.Fatal(err)
	}
	return string(id)
}

func TestFailedPromotionRollsBackAndCanRelink(t *testing.T) {
	s, store := newPromotionSession(t)
	id := promoteLogin(t, s, store)
	if err := s.LoginStep(context.Background(), id, network.Failed{Code: "failed"}); err != nil {
		t.Fatal(err)
	}
	if store.accounts["acct"] {
		t.Fatal("unconfirmed account remains")
	}
	id = promoteLogin(t, s, store)
	if err := s.LoginStep(context.Background(), id, network.Complete{AccountID: "acct", DisplayName: "Account"}); err != nil {
		t.Fatal(err)
	}
	if !store.accounts["acct"] {
		t.Fatal("completed account was deleted")
	}
}

func TestDisconnectRollsBackOpenPromotion(t *testing.T) {
	s, store := newPromotionSession(t)
	promoteLogin(t, s, store)
	s.cleanup()
	if store.accounts["acct"] {
		t.Fatal("open promotion survives disconnect")
	}
}

func TestSaturatedOutboxRetiresTerminalLogin(t *testing.T) {
	shortCleanupBounds(t)
	s, store := newPromotionSession(t)
	id := promoteLogin(t, s, store)
	for len(s.outbox) < cap(s.outbox) {
		s.outbox <- outbound{}
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Millisecond)
	defer cancel()
	if err := s.LoginStep(ctx, id, network.Failed{Code: "failed"}); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("expected publish deadline, got %v", err)
	}
	if open, _ := s.openLogin(id); open != nil || store.accounts["acct"] || store.pendingDeleted != 1 {
		t.Fatal("terminal cleanup did not retire and roll back login")
	}
}

func TestStalePromotionDoesNotDeleteCompletedReplacement(t *testing.T) {
	for _, ending := range []string{"stale", "failed", "disconnect"} {
		t.Run(ending, func(t *testing.T) {
			s, accounts := newPromotionSession(t)
			old := promoteLogin(t, s, accounts)
			key := accountKey{network: testNetwork, id: "acct"}
			drained, ok := s.accountWork.beginLogout(key)
			if !ok {
				t.Fatal("logout not admitted")
			}
			<-drained
			if err := accounts.DeleteAccount(context.Background(), testNetwork, "acct"); err != nil {
				t.Fatal(err)
			}
			s.accountWork.markLogoutSuccess(key)
			s.accountWork.finishLogout(key, true)
			fresh := promoteLogin(t, s, accounts)
			if err := s.LoginStep(context.Background(), fresh, network.Complete{AccountID: "acct", DisplayName: "Replacement"}); err != nil {
				t.Fatal(err)
			}
			switch ending {
			case "stale":
				if err := s.LoginStep(context.Background(), old, network.Complete{AccountID: "acct", DisplayName: "Stale"}); err != nil {
					t.Fatal(err)
				}
			case "failed":
				if err := s.LoginStep(context.Background(), old, network.Failed{Code: "failed"}); err != nil {
					t.Fatal(err)
				}
			case "disconnect":
				s.cleanup()
			}
			if !accounts.accounts["acct"] {
				t.Fatal("old login rollback deleted completed replacement")
			}
		})
	}
}

func TestPromotionErrorAfterRenameRollsBack(t *testing.T) {
	s, accounts := newPromotionSession(t)
	accounts.failPromotion = true
	id := newID()
	s.startLogin(newID(), protocol.LoginStart{LoginID: id, Network: testNetwork, Flow: "qr_login"})
	open, _ := s.openLogin(string(id))
	<-open.started
	wrapped := loginAccountStore{AccountStore: accounts, session: s}
	if err := wrapped.PromotePending(context.Background(), testNetwork, string(id), "acct"); err == nil {
		t.Fatal("expected post-rename error")
	}
	if err := s.LoginStep(context.Background(), string(id), network.Failed{Code: "failed"}); err != nil {
		t.Fatal(err)
	}
	if accounts.accounts["acct"] {
		t.Fatal("failed promotion remains")
	}
}

func TestUnpublishedCompleteClearsFence(t *testing.T) {
	shortCleanupBounds(t)
	s, accounts := newPromotionSession(t)
	key := accountKey{network: testNetwork, id: "acct"}
	s.accountWork.beginLogout(key)
	s.accountWork.markLogoutSuccess(key)
	s.accountWork.finishLogout(key, true)
	id := promoteLogin(t, s, accounts)
	for len(s.outbox) < cap(s.outbox) {
		s.outbox <- outbound{}
	}
	err := s.LoginStep(context.Background(), id, network.Complete{AccountID: "acct", DisplayName: "Account"})
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("expected publish deadline, got %v", err)
	}
	if !accounts.accounts["acct"] || !s.accountWork.admit(key) {
		t.Fatal("unpublished completion lost account or left fence set")
	}
	s.accountWork.finish(key)
}
