package host

import (
	"bytes"
	"context"
	"crypto/rand"
	"errors"
	"io"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

type recordCloser struct {
	mu      sync.Mutex
	calls   []string
	err     error
	onClose func() // runs before the call returns, to observe the file state at call time
}

type fenceWaitContext struct {
	context.Context
	waiting chan struct{}
	once    sync.Once
}

func (c *fenceWaitContext) Done() <-chan struct{} {
	c.once.Do(func() { close(c.waiting) })
	return c.Context.Done()
}

func (c *recordCloser) CloseDatabase(_ context.Context, kind, id string) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.calls = append(c.calls, kind+":"+id)
	if c.onClose != nil {
		c.onClose()
	}
	return c.err
}

type routingFixture struct {
	t         *testing.T
	keyring   *store.Keyring
	host      network.AccountStore
	hostDir   string
	accountsA string
	accountsB string
	routing   *RoutingStore
	closerA   *recordCloser
	closerB   *recordCloser
}

func newRoutingFixture(t *testing.T) *routingFixture {
	t.Helper()
	key := make([]byte, 32)
	if _, err := rand.Read(key); err != nil {
		t.Fatal(err)
	}
	f := &routingFixture{
		t:         t,
		keyring:   store.NewKeyring(key),
		hostDir:   t.TempDir(),
		accountsA: filepath.Join(t.TempDir(), "accounts"),
		accountsB: filepath.Join(t.TempDir(), "accounts"),
		closerA:   &recordCloser{},
		closerB:   &recordCloser{},
	}
	host, err := store.OpenAccounts(f.hostDir, f.keyring)
	if err != nil {
		t.Fatal(err)
	}
	f.host = host
	t.Cleanup(func() {
		if c, ok := host.(io.Closer); ok {
			_ = c.Close()
		}
		_ = f.keyring.Close()
	})
	f.routing = NewRoutingStore(host, f.keyring, []PluginStore{
		{Network: "plug-a", AccountsDir: f.accountsA, Closer: f.closerA},
		{Network: "plug-b", AccountsDir: f.accountsB, Closer: f.closerB},
	})
	t.Cleanup(func() { _ = f.routing.Close() })
	return f
}

func dirEntries(t *testing.T, dir string) []string {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		t.Fatal(err)
	}
	names := make([]string, 0, len(entries))
	for _, e := range entries {
		names = append(names, e.Name())
	}
	return names
}

func TestRoutingHostNetworkUsesHostStore(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()

	db, err := f.routing.OpenAccount(ctx, "host-net", "acct1")
	if err != nil {
		t.Fatal(err)
	}
	if db == nil {
		t.Fatal("OpenAccount returned nil database")
	}
	if len(dirEntries(t, f.hostDir)) == 0 {
		t.Fatal("host store did not create its account file")
	}
	if _, err := f.routing.LeaseAccount(ctx, "host-net", "acct1"); !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("host lease error = %v, want ErrInvalid", err)
	}
	if _, err := f.routing.LeasePending(ctx, "host-net", "login1"); !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("host pending lease error = %v, want ErrInvalid", err)
	}
	if len(dirEntries(t, f.accountsA)) != 0 || len(dirEntries(t, f.accountsB)) != 0 {
		t.Fatal("host network touched a plugin accounts dir")
	}
}

func TestRoutingPluginOpenIsHeldByPlugin(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()

	if _, err := f.routing.OpenAccount(ctx, "plug-a", "acct1"); !errors.Is(err, network.ErrHeldByPlugin) {
		t.Fatalf("OpenAccount error = %v, want ErrHeldByPlugin", err)
	}
	if _, err := f.routing.OpenPending(ctx, "plug-a", "login1"); !errors.Is(err, network.ErrHeldByPlugin) {
		t.Fatalf("OpenPending error = %v, want ErrHeldByPlugin", err)
	}
}

func TestRoutingPluginLeaseOpensStoreOnce(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()

	lease, err := f.routing.LeaseAccount(ctx, "plug-a", "acct1")
	if err != nil {
		t.Fatal(err)
	}
	if len(lease.Key) != 32 {
		t.Fatalf("lease key length = %d, want 32", len(lease.Key))
	}
	if filepath.Dir(lease.Path) != f.accountsA {
		t.Fatalf("lease path %q is not under %q", lease.Path, f.accountsA)
	}
	if _, err := os.Stat(lease.Path); err != nil {
		t.Fatalf("lease file missing: %v", err)
	}
	second, err := f.routing.LeaseAccount(ctx, "plug-a", "acct2")
	if err != nil {
		t.Fatal(err)
	}
	if len(second.Key) != 32 {
		t.Fatalf("second lease key length = %d, want 32", len(second.Key))
	}
	if _, err := f.routing.LeasePending(ctx, "plug-a", "login1"); err != nil {
		t.Fatal(err)
	}
	if got := f.routing.plugins["plug-a"].opens; got != 1 {
		t.Fatalf("store opened %d times, want 1", got)
	}
}

func TestRoutingPluginLeavesOldHostAccountUntouched(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()

	db, err := f.host.OpenAccount(ctx, "plug-a", "acct1")
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Close(); err != nil {
		t.Fatal(err)
	}
	if len(dirEntries(t, f.hostDir)) == 0 {
		t.Fatal("legacy account file was not created")
	}
	entries := dirEntries(t, f.hostDir)
	oldPath := filepath.Join(f.hostDir, entries[0])
	oldBytes, err := os.ReadFile(oldPath)
	if err != nil {
		t.Fatal(err)
	}

	lease, err := f.routing.LeaseAccount(ctx, "plug-a", "acct1")
	if err != nil {
		t.Fatal(err)
	}
	if filepath.Dir(lease.Path) != f.accountsA {
		t.Fatalf("lease path %q is not under %q", lease.Path, f.accountsA)
	}
	if _, err := os.Stat(lease.Path); err != nil {
		t.Fatalf("plugin file missing: %v", err)
	}
	if got := dirEntries(t, f.hostDir); len(got) == 0 {
		t.Fatal("plugin lease removed the old host account")
	}
	clear(lease.Key)
	if err := f.routing.DeleteAccount(ctx, "plug-a", "acct1"); err != nil {
		t.Fatal(err)
	}
	if got := dirEntries(t, f.hostDir); len(got) == 0 {
		t.Fatal("plugin deletion removed the old host account")
	}
	pending, err := f.routing.LeasePending(ctx, "plug-a", "login1")
	if err != nil {
		t.Fatal(err)
	}
	clear(pending.Key)
	if err := f.routing.PromotePending(ctx, "plug-a", "login1", "acct1"); err != nil {
		t.Fatal(err)
	}
	got, err := os.ReadFile(oldPath)
	if err != nil || !bytes.Equal(got, oldBytes) {
		t.Fatalf("old host account changed: %v", err)
	}
}

func TestRoutingDeleteAccountClosesFirst(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()

	lease, err := f.routing.LeaseAccount(ctx, "plug-a", "acct1")
	if err != nil {
		t.Fatal(err)
	}
	f.closerA.onClose = func() {
		if _, err := os.Stat(lease.Path); err != nil {
			t.Errorf("file gone before CloseDatabase: %v", err)
		}
	}
	if err := f.routing.DeleteAccount(ctx, "plug-a", "acct1"); err != nil {
		t.Fatal(err)
	}
	if got := f.closerA.calls; len(got) != 1 || got[0] != "account:acct1" {
		t.Fatalf("closer calls = %v, want [account:acct1]", got)
	}
	if _, err := os.Stat(lease.Path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("account file still present after delete: %v", err)
	}
}

func TestRoutingDeletePendingClosesFirst(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()

	lease, err := f.routing.LeasePending(ctx, "plug-a", "login1")
	if err != nil {
		t.Fatal(err)
	}
	f.closerA.onClose = func() {
		if _, err := os.Stat(lease.Path); err != nil {
			t.Errorf("file gone before CloseDatabase: %v", err)
		}
	}
	if err := f.routing.DeletePending(ctx, "plug-a", "login1"); err != nil {
		t.Fatal(err)
	}
	if got := f.closerA.calls; len(got) != 1 || got[0] != "pending:login1" {
		t.Fatalf("closer calls = %v, want [pending:login1]", got)
	}
	if _, err := os.Stat(lease.Path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("pending file still present after delete: %v", err)
	}
}

func TestRoutingPromotePendingClosesFirst(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()

	lease, err := f.routing.LeasePending(ctx, "plug-a", "login1")
	if err != nil {
		t.Fatal(err)
	}
	f.closerA.onClose = func() {
		if _, err := os.Stat(lease.Path); err != nil {
			t.Errorf("pending file gone before CloseDatabase: %v", err)
		}
	}
	if err := f.routing.PromotePending(ctx, "plug-a", "login1", "acct1"); err != nil {
		t.Fatal(err)
	}
	if got := f.closerA.calls; len(got) != 1 || got[0] != "pending:login1" {
		t.Fatalf("closer calls = %v, want [pending:login1]", got)
	}
	if got := dirEntries(t, f.accountsA); len(got) != 1 {
		t.Fatalf("accounts dir holds %v after promote, want one account file", got)
	}
}

func TestRoutingCloserErrorBlocksDelete(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()

	lease, err := f.routing.LeaseAccount(ctx, "plug-a", "acct1")
	if err != nil {
		t.Fatal(err)
	}
	pending, err := f.routing.LeasePending(ctx, "plug-a", "login1")
	if err != nil {
		t.Fatal(err)
	}
	f.closerA.err = errors.New("adapter busy")

	if err := f.routing.DeleteAccount(ctx, "plug-a", "acct1"); err == nil {
		t.Fatal("DeleteAccount succeeded despite closer error")
	}
	if err := f.routing.DeletePending(ctx, "plug-a", "login1"); err == nil {
		t.Fatal("DeletePending succeeded despite closer error")
	}
	if err := f.routing.PromotePending(ctx, "plug-a", "login1", "acct2"); err == nil {
		t.Fatal("PromotePending succeeded despite closer error")
	}
	if _, err := os.Stat(lease.Path); err != nil {
		t.Fatalf("account file removed despite closer error: %v", err)
	}
	if _, err := os.Stat(pending.Path); err != nil {
		t.Fatalf("pending file removed despite closer error: %v", err)
	}
	if got := dirEntries(t, f.accountsA); len(got) != 2 {
		t.Fatalf("accounts dir holds %v, want the two original files", got)
	}
}

func TestRoutingNilCloserSkipsClose(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()
	routing := NewRoutingStore(f.host, f.keyring, []PluginStore{
		{Network: "plug-c", AccountsDir: filepath.Join(t.TempDir(), "accounts")},
	})
	t.Cleanup(func() { _ = routing.Close() })

	if _, err := routing.LeasePending(ctx, "plug-c", "login1"); err != nil {
		t.Fatal(err)
	}
	if err := routing.DeletePending(ctx, "plug-c", "login1"); err != nil {
		t.Fatalf("DeletePending with nil closer: %v", err)
	}
}

func TestRoutingStalePurgeAfterClose(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()
	lease, err := f.routing.LeaseAccount(ctx, "plug-a", "account")
	if err != nil {
		t.Fatal(err)
	}
	clear(lease.Key)
	entered, release := make(chan struct{}), make(chan struct{})
	f.closerA.onClose = func() { close(entered); <-release }
	result := make(chan error, 1)
	go func() { result <- f.routing.DeleteAccount(ctx, "plug-a", "account") }()
	<-entered
	if err := f.routing.Close(); err != nil {
		t.Fatal(err)
	}
	next := NewRoutingStore(f.host, f.keyring, []PluginStore{{Network: "plug-a", AccountsDir: f.accountsA}})
	defer next.Close()
	newLease, err := next.LeaseAccount(ctx, "plug-a", "account")
	if err != nil {
		t.Fatal(err)
	}
	clear(newLease.Key)
	close(release)
	if err := <-result; !errors.Is(err, network.ErrSessionClosed) {
		t.Fatalf("stale delete: %v", err)
	}
	if _, err := os.Stat(lease.Path); err != nil {
		t.Fatalf("next session account deleted: %v", err)
	}
}

func TestRoutingPromotionRollback(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()
	pending, err := f.routing.LeasePending(ctx, "plug-a", "login")
	if err != nil {
		t.Fatal(err)
	}
	clear(pending.Key)
	if err := f.routing.PromotePending(ctx, "plug-a", "login", "account"); err != nil {
		t.Fatal(err)
	}
	account, err := f.routing.LeaseAccount(ctx, "plug-a", "account")
	if err != nil {
		t.Fatal(err)
	}
	clear(account.Key)
	if err := f.routing.RollbackPromotion(ctx, "plug-a", "other", "account"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(account.Path); err != nil {
		t.Fatalf("wrong owner removed account: %v", err)
	}
	if err := f.routing.RollbackPromotion(ctx, "plug-a", "login", "account"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(account.Path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("rollback left account: %v", err)
	}
	if err := f.routing.RollbackPromotion(ctx, "host", "login", "account"); err != nil {
		t.Fatalf("host rollback: %v", err)
	}
	if got := f.closerA.calls; len(got) != 2 || got[1] != "account:account" {
		t.Fatalf("closer calls: %v", got)
	}
}

func TestRoutingNonOwnerRollbackKeepsReplacementHandleOpen(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()
	pending, err := f.routing.LeasePending(ctx, "plug-a", "replacement")
	if err != nil {
		t.Fatal(err)
	}
	clear(pending.Key)
	if err := f.routing.PromotePending(ctx, "plug-a", "replacement", "account"); err != nil {
		t.Fatal(err)
	}
	duplicate, err := f.routing.LeasePending(ctx, "plug-a", "duplicate")
	if err != nil {
		t.Fatal(err)
	}
	clear(duplicate.Key)
	if err := f.routing.PromotePending(ctx, "plug-a", "duplicate", "account"); !errors.Is(err, store.ErrAccountExists) {
		t.Fatalf("duplicate promotion: %v", err)
	}
	lease, err := f.routing.LeaseAccount(ctx, "plug-a", "account")
	if err != nil {
		t.Fatal(err)
	}
	db, err := store.OpenDatabase(lease.Path, lease.Key)
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	f.closerA.onClose = func() { _ = db.Close() }
	calls := len(f.closerA.calls)
	for _, login := range []string{"stale", "duplicate"} {
		if err := f.routing.RollbackPromotion(ctx, "plug-a", login, "account"); err != nil {
			t.Fatal(err)
		}
		if len(f.closerA.calls) != calls {
			t.Fatalf("non-owner %q called store_close", login)
		}
		if err := db.DB.PingContext(ctx); err != nil {
			t.Fatalf("non-owner %q closed replacement: %v", login, err)
		}
	}
	if err := f.routing.RollbackPromotion(ctx, "plug-a", "replacement", "account"); err != nil {
		t.Fatal(err)
	}
	if len(f.closerA.calls) != calls+1 {
		t.Fatal("owner rollback did not close account")
	}
	if _, err := os.Stat(lease.Path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("owner rollback did not remove account: %v", err)
	}
}

func TestRoutingMutationFenceAndCancellation(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()
	lease, err := f.routing.LeaseAccount(ctx, "plug-a", "account")
	if err != nil {
		t.Fatal(err)
	}
	clear(lease.Key)
	entered, release := make(chan struct{}), make(chan struct{})
	var releaseOnce sync.Once
	var workers sync.WaitGroup
	defer func() {
		releaseOnce.Do(func() { close(release) })
		workers.Wait()
	}()
	f.closerA.onClose = func() { close(entered); <-release }
	deleted := make(chan error, 1)
	workers.Add(1)
	go func() { defer workers.Done(); deleted <- f.routing.DeleteAccount(ctx, "plug-a", "account") }()
	<-entered
	other, err := f.routing.LeaseAccount(ctx, "plug-a", "other")
	if err != nil {
		t.Fatal(err)
	}
	clear(other.Key)
	waitCtx, cancel := context.WithCancel(ctx)
	defer cancel()
	cancelCtx := &fenceWaitContext{Context: waitCtx, waiting: make(chan struct{})}
	waiting := make(chan error, 1)
	workers.Add(1)
	go func() {
		defer workers.Done()
		_, err := f.routing.LeaseAccount(cancelCtx, "plug-a", "account")
		waiting <- err
	}()
	select {
	case <-cancelCtx.waiting:
	case err := <-waiting:
		t.Fatalf("lease returned before waiting: %v", err)
	case <-time.After(5 * time.Second):
		t.Fatal("lease did not reach fence")
	}
	cancel()
	select {
	case err := <-waiting:
		if !errors.Is(err, context.Canceled) {
			t.Fatalf("cancelled lease: %v", err)
		}
	case <-time.After(time.Second):
		t.Fatal("cancelled lease did not return")
	}
	leased := make(chan error, 1)
	leaseCtx := &fenceWaitContext{Context: ctx, waiting: make(chan struct{})}
	workers.Add(1)
	go func() {
		defer workers.Done()
		l, err := f.routing.LeaseAccount(leaseCtx, "plug-a", "account")
		clear(l.Key)
		leased <- err
	}()
	select {
	case <-leaseCtx.waiting:
	case err := <-leased:
		t.Fatalf("lease returned before waiting: %v", err)
	case <-time.After(5 * time.Second):
		t.Fatal("lease did not reach fence")
	}
	select {
	case err := <-leased:
		t.Fatalf("same-key lease overtook delete: %v", err)
	case <-time.After(100 * time.Millisecond):
	}
	releaseOnce.Do(func() { close(release) })
	if err := <-deleted; err != nil {
		t.Fatal(err)
	}
	if err := <-leased; err != nil {
		t.Fatal(err)
	}
}

func TestRoutingDuplicateNetworkKeepsFirst(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()
	first := filepath.Join(t.TempDir(), "first")
	second := filepath.Join(t.TempDir(), "second")
	routing := NewRoutingStore(f.host, f.keyring, []PluginStore{
		{Network: "plug-c", AccountsDir: first},
		{Network: "plug-c", AccountsDir: second},
	})
	t.Cleanup(func() { _ = routing.Close() })

	lease, err := routing.LeaseAccount(ctx, "plug-c", "acct1")
	if err != nil {
		t.Fatal(err)
	}
	if filepath.Dir(lease.Path) != first {
		t.Fatalf("lease path %q is not under the first entry %q", lease.Path, first)
	}
	if _, err := os.Stat(second); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("duplicate entry dir was created: %v", err)
	}
}

func TestRoutingOpenFailureIsIsolated(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()
	blocked := filepath.Join(t.TempDir(), "blocked")
	if err := os.WriteFile(blocked, []byte("not a dir"), 0o600); err != nil {
		t.Fatal(err)
	}
	routing := NewRoutingStore(f.host, f.keyring, []PluginStore{
		{Network: "bad", AccountsDir: blocked},
		{Network: "plug-b", AccountsDir: f.accountsB},
	})
	t.Cleanup(func() { _ = routing.Close() })

	if _, err := routing.LeaseAccount(ctx, "bad", "acct1"); err == nil {
		t.Fatal("lease on unopenable network succeeded")
	}
	if _, err := routing.LeaseAccount(ctx, "bad", "acct1"); err == nil {
		t.Fatal("second lease on unopenable network succeeded")
	}
	if err := routing.DeleteAccount(ctx, "bad", "acct1"); err == nil {
		t.Fatal("delete on unopenable network succeeded")
	}
	if _, err := routing.LeaseAccount(ctx, "plug-b", "acct1"); err != nil {
		t.Fatalf("healthy plugin network failed: %v", err)
	}
	if got := routing.plugins["bad"].opens; got != 1 {
		t.Fatalf("failed store opened %d times, want 1", got)
	}
}

func TestRoutingCloseEndsPluginCallsAndIsIdempotent(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()

	if _, err := f.routing.LeaseAccount(ctx, "plug-a", "acct1"); err != nil {
		t.Fatal(err)
	}
	if err := f.routing.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}
	if err := f.routing.Close(); err != nil {
		t.Fatalf("second Close: %v", err)
	}
	if _, err := f.routing.LeaseAccount(ctx, "plug-a", "acct2"); !errors.Is(err, network.ErrSessionClosed) {
		t.Fatalf("lease after close = %v, want ErrSessionClosed", err)
	}
	if err := f.routing.DeleteAccount(ctx, "plug-a", "acct1"); !errors.Is(err, network.ErrSessionClosed) {
		t.Fatalf("delete after close = %v, want ErrSessionClosed", err)
	}
	if _, err := f.routing.LeaseAccount(ctx, "plug-b", "acct1"); !errors.Is(err, network.ErrSessionClosed) {
		t.Fatalf("never-opened plugin after close = %v, want ErrSessionClosed", err)
	}
	if _, err := f.host.OpenAccount(ctx, "host-net", "acct1"); err != nil {
		t.Fatalf("host store closed by routing Close: %v", err)
	}
}

func TestRoutingConcurrentLeasesAcrossNetworks(t *testing.T) {
	f := newRoutingFixture(t)
	ctx := context.Background()

	var wg sync.WaitGroup
	errs := make(chan error, 64)
	for _, networkID := range []string{"plug-a", "plug-b"} {
		for i := range 8 {
			wg.Add(1)
			go func() {
				defer wg.Done()
				id := string(rune('a' + i))
				if _, err := f.routing.LeaseAccount(ctx, networkID, "acct-"+id); err != nil {
					errs <- err
				}
			}()
		}
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Fatal(err)
	}
	if got := f.routing.plugins["plug-a"].opens; got != 1 {
		t.Fatalf("plug-a opened %d times, want 1", got)
	}
	if got := f.routing.plugins["plug-b"].opens; got != 1 {
		t.Fatalf("plug-b opened %d times, want 1", got)
	}
}
