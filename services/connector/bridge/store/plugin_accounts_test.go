package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"testing"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	sqlcipher "github.com/mutecomm/go-sqlcipher/v4"
)

func TestPluginLeasesAndPromotion(t *testing.T) {
	ctx := context.Background()
	k := NewKeyring(make([]byte, 32))
	defer k.Close()
	s, err := OpenPluginAccounts(t.TempDir(), "", k)
	if err != nil {
		t.Fatal(err)
	}
	defer s.Close()
	if _, err := s.OpenPending(ctx, "test", "login"); !errors.Is(err, network.ErrHeldByPlugin) {
		t.Fatalf("OpenPending: %v", err)
	}
	lease, err := s.LeasePending(ctx, "test", "login")
	if err != nil {
		t.Fatal(err)
	}
	db, err := OpenDatabase(lease.Path, lease.Key)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := db.DB.Exec("CREATE TABLE example (id INTEGER)"); err != nil {
		t.Fatal(err)
	}
	if err := db.Close(); err != nil {
		t.Fatal(err)
	}
	for _, b := range lease.Key {
		if b != 0 {
			t.Fatal("key was not cleared")
		}
	}
	if err := db.Close(); err != nil {
		t.Fatal(err)
	}
	if err := s.PromotePending(ctx, "test", "login", "account"); err != nil {
		t.Fatal(err)
	}
	account, err := s.LeaseAccount(ctx, "test", "account")
	if err != nil {
		t.Fatal(err)
	}
	db, err = OpenDatabase(account.Path, account.Key)
	if err != nil {
		t.Fatal(err)
	}
	db.Close()
	if err := s.DeleteAccount(ctx, "test", "account"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(account.Path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("account remains: %v", err)
	}
}

func TestOpenDatabaseDoesNotCreate(t *testing.T) {
	path := filepath.Join(t.TempDir(), "missing.db")
	key := make([]byte, 32)
	if db, err := OpenDatabase(path, key); err == nil {
		db.Close()
		t.Fatal("opened missing database")
	}
	if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("created missing database: %v", err)
	}
}

func TestPluginMigrationResumes(t *testing.T) {
	ctx := context.Background()
	legacy, dest := t.TempDir(), t.TempDir()
	k := NewKeyring(make([]byte, 32))
	defer k.Close()
	old, err := OpenAccounts(legacy, k)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := old.OpenAccount(ctx, "test", "account"); err != nil {
		t.Fatal(err)
	}
	if _, err := old.OpenPending(ctx, "test", "login"); err != nil {
		t.Fatal(err)
	}
	old.(interface{ Close() error }).Close()
	s, err := OpenPluginAccounts(dest, legacy, k)
	if err != nil {
		t.Fatal(err)
	}
	defer s.Close()
	concrete := s.(*pluginAccounts)
	path := concrete.dbPath(accountKind, "test", "account")
	oldPath := filepath.Join(legacy, filepath.Base(path))
	oldPending := concrete.dbPath(pendingKind, "test", "login")
	oldPending = filepath.Join(legacy, filepath.Base(oldPending))
	if err := os.WriteFile(path+"-journal", []byte("already moved"), 0600); err != nil {
		t.Fatal(err)
	}
	lease, err := s.LeaseAccount(ctx, "test", "account")
	if err != nil {
		t.Fatal(err)
	}
	clear(lease.Key)
	if _, err := os.Stat(oldPath); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("legacy account remains: %v", err)
	}
	if _, err := os.Stat(path + "-journal"); err != nil {
		t.Fatalf("moved sidecar lost: %v", err)
	}
	pending, err := s.LeasePending(ctx, "test", "login")
	if err != nil {
		t.Fatal(err)
	}
	clear(pending.Key)
	if _, err := os.Stat(oldPending); err != nil {
		t.Fatalf("legacy pending migrated: %v", err)
	}
}

func TestPluginDeleteLegacyAndPartialMigration(t *testing.T) {
	for _, partial := range []bool{false, true} {
		t.Run(fmt.Sprint(partial), func(t *testing.T) {
			ctx := context.Background()
			legacy, dir := t.TempDir(), t.TempDir()
			k := NewKeyring(make([]byte, 32))
			defer k.Close()
			old, err := OpenAccounts(legacy, k)
			if err != nil {
				t.Fatal(err)
			}
			db, err := old.OpenAccount(ctx, "test", "account")
			if err != nil {
				t.Fatal(err)
			}
			if _, err := db.Exec("CREATE TABLE credentials (id INTEGER)"); err != nil {
				t.Fatal(err)
			}
			old.(interface{ Close() error }).Close()
			store, err := OpenPluginAccounts(dir, legacy, k)
			if err != nil {
				t.Fatal(err)
			}
			defer store.Close()
			s := store.(*pluginAccounts)
			path := s.dbPath(accountKind, "test", "account")
			oldPath := filepath.Join(legacy, filepath.Base(path))
			for _, suffix := range []string{"-wal", "-shm", "-journal"} {
				target := oldPath + suffix
				if partial {
					target = path + suffix
				}
				if err := os.WriteFile(target, []byte("sidecar"), 0600); err != nil {
					t.Fatal(err)
				}
			}
			if err := store.DeleteAccount(ctx, "test", "account"); err != nil {
				t.Fatal(err)
			}
			for _, base := range []string{path, oldPath} {
				for _, suffix := range []string{"", "-wal", "-shm", "-journal"} {
					if _, err := os.Stat(base + suffix); !errors.Is(err, os.ErrNotExist) {
						t.Fatalf("file remains: %s: %v", base+suffix, err)
					}
				}
			}
			lease, err := store.LeaseAccount(ctx, "test", "account")
			if err != nil {
				t.Fatal(err)
			}
			fresh, err := OpenDatabase(lease.Path, lease.Key)
			if err != nil {
				t.Fatal(err)
			}
			defer fresh.Close()
			var count int
			if err := fresh.DB.QueryRow("SELECT count(*) FROM sqlite_master WHERE name='credentials'").Scan(&count); err != nil || count != 0 {
				t.Fatalf("credentials restored: %d %v", count, err)
			}
		})
	}
}

func TestPluginPromotionRejectsLegacyAccount(t *testing.T) {
	ctx := context.Background()
	legacy, dir := t.TempDir(), t.TempDir()
	k := NewKeyring(make([]byte, 32))
	defer k.Close()
	old, err := OpenAccounts(legacy, k)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := old.OpenAccount(ctx, "test", "account"); err != nil {
		t.Fatal(err)
	}
	old.(interface{ Close() error }).Close()
	s, err := OpenPluginAccounts(dir, legacy, k)
	if err != nil {
		t.Fatal(err)
	}
	defer s.Close()
	pending, err := s.LeasePending(ctx, "test", "login")
	if err != nil {
		t.Fatal(err)
	}
	clear(pending.Key)
	if err := s.PromotePending(ctx, "test", "login", "account"); !errors.Is(err, ErrAccountExists) {
		t.Fatalf("promotion: %v", err)
	}
}

func TestPluginAccountAllocationLimit(t *testing.T) {
	ctx := context.Background()
	k := NewKeyring(make([]byte, 32))
	defer k.Close()
	legacy := t.TempDir()
	s, err := OpenPluginAccounts(t.TempDir(), legacy, k)
	if err != nil {
		t.Fatal(err)
	}
	defer s.Close()
	p := s.(*pluginAccounts)
	for i := range maxPluginAccounts {
		path := p.dbPath(accountKind, "test", fmt.Sprintf("account-%d", i))
		if err := os.WriteFile(path, nil, 0600); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := s.LeaseAccount(ctx, "test", "overflow"); !errors.Is(err, ErrFull) {
		t.Fatalf("overflow: %v", err)
	}
	if _, err := os.Stat(p.dbPath(accountKind, "test", "overflow")); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("overflow file: %v", err)
	}
	pending, err := s.LeasePending(ctx, "test", "login")
	if err != nil {
		t.Fatal(err)
	}
	clear(pending.Key)
	if err := s.PromotePending(ctx, "test", "login", "overflow"); !errors.Is(err, ErrFull) {
		t.Fatalf("promotion at capacity: %v", err)
	}
	lease, err := s.LeaseAccount(ctx, "test", "account-0")
	if err != nil {
		t.Fatal(err)
	}
	clear(lease.Key)
	migratedPath := p.dbPath(accountKind, "test", "migrated")
	if err := os.WriteFile(filepath.Join(legacy, filepath.Base(migratedPath)), nil, 0600); err != nil {
		t.Fatal(err)
	}
	migrated, err := s.LeaseAccount(ctx, "test", "migrated")
	if err != nil {
		t.Fatalf("migration at capacity: %v", err)
	}
	clear(migrated.Key)
}

func TestPluginAccountLimitWithUnrelatedFiles(t *testing.T) {
	ctx := context.Background()
	k := NewKeyring(make([]byte, 32))
	defer k.Close()
	store, err := OpenPluginAccounts(t.TempDir(), "", k)
	if err != nil {
		t.Fatal(err)
	}
	defer store.Close()
	s := store.(*pluginAccounts)
	for i := range 5000 {
		if err := os.WriteFile(filepath.Join(s.dir, fmt.Sprintf("unrelated-%04d", i)), nil, 0600); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.Mkdir(s.dbPath(accountKind, "test", "not-a-file"), 0700); err != nil {
		t.Fatal(err)
	}
	for i := range maxPluginAccounts - 1 {
		if err := os.WriteFile(s.dbPath(accountKind, "test", fmt.Sprintf("account-%d", i)), nil, 0600); err != nil {
			t.Fatal(err)
		}
	}
	lease, err := store.LeaseAccount(ctx, "test", "last")
	if err != nil {
		t.Fatalf("64th account: %v", err)
	}
	clear(lease.Key)
	if _, err := store.LeaseAccount(ctx, "test", "overflow"); !errors.Is(err, ErrFull) {
		t.Fatalf("65th account: %v", err)
	}
	if _, err := os.Stat(s.dbPath(accountKind, "test", "overflow")); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("overflow file: %v", err)
	}
}

func TestPluginAccountOperationsAfterClose(t *testing.T) {
	ctx := context.Background()
	k := NewKeyring(make([]byte, 32))
	defer k.Close()
	s, err := OpenPluginAccounts(t.TempDir(), "", k)
	if err != nil {
		t.Fatal(err)
	}
	account, err := s.LeaseAccount(ctx, "test", "account")
	if err != nil {
		t.Fatal(err)
	}
	clear(account.Key)
	pending, err := s.LeasePending(ctx, "test", "login")
	if err != nil {
		t.Fatal(err)
	}
	clear(pending.Key)
	if err := s.Close(); err != nil {
		t.Fatal(err)
	}
	for name, call := range map[string]func() error{
		"delete account": func() error { return s.DeleteAccount(ctx, "test", "account") },
		"delete pending": func() error { return s.DeletePending(ctx, "test", "login") },
		"promote":        func() error { return s.PromotePending(ctx, "test", "login", "other") },
		"lease account":  func() error { _, err := s.LeaseAccount(ctx, "test", "account"); return err },
		"lease pending":  func() error { _, err := s.LeasePending(ctx, "test", "login"); return err },
	} {
		if err := call(); !errors.Is(err, network.ErrSessionClosed) {
			t.Errorf("%s: %v", name, err)
		}
	}
	for _, path := range []string{account.Path, pending.Path} {
		if _, err := os.Stat(path); err != nil {
			t.Errorf("file lost after close: %v", err)
		}
	}
}

func TestPluginPromotionRollbackOwnership(t *testing.T) {
	ctx := context.Background()
	k := NewKeyring(make([]byte, 32))
	defer k.Close()
	s, err := OpenPluginAccounts(t.TempDir(), "", k)
	if err != nil {
		t.Fatal(err)
	}
	defer s.Close()
	promote := func(login string) string {
		t.Helper()
		p, err := s.LeasePending(ctx, "test", login)
		if err != nil {
			t.Fatal(err)
		}
		clear(p.Key)
		if err := s.PromotePending(ctx, "test", login, "account"); err != nil {
			t.Fatal(err)
		}
		return s.(*pluginAccounts).dbPath(accountKind, "test", "account")
	}
	path := promote("first")
	if err := s.RollbackPromotion(ctx, "test", "other", "account"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(path); err != nil {
		t.Fatalf("wrong owner removed account: %v", err)
	}
	if err := s.DeleteAccount(ctx, "test", "account"); err != nil {
		t.Fatal(err)
	}
	path = promote("second")
	if err := s.RollbackPromotion(ctx, "test", "first", "account"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(path); err != nil {
		t.Fatalf("old owner removed replacement: %v", err)
	}
	if err := s.RollbackPromotion(ctx, "test", "second", "account"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("owner rollback did not delete: %v", err)
	}
	path = promote("third")
	if err := s.DeleteAccount(ctx, "test", "account"); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte("replacement"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := s.RollbackPromotion(ctx, "test", "third", "account"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(path); err != nil {
		t.Fatalf("deleted owner removed replacement: %v", err)
	}
	if err := s.Close(); err != nil {
		t.Fatal(err)
	}
	if err := s.RollbackPromotion(ctx, "test", "third", "account"); !errors.Is(err, network.ErrSessionClosed) {
		t.Fatalf("rollback after close: %v", err)
	}
}

func TestPluginPromotionRollbackAfterRenameFailure(t *testing.T) {
	ctx := context.Background()
	k := NewKeyring(make([]byte, 32))
	defer k.Close()
	accounts, err := OpenPluginAccounts(t.TempDir(), "", k)
	if err != nil {
		t.Fatal(err)
	}
	defer accounts.Close()
	s := accounts.(*pluginAccounts)
	pending, err := s.LeasePending(ctx, "test", "login")
	if err != nil {
		t.Fatal(err)
	}
	clear(pending.Key)
	injected := errors.New("post-rename failure")
	s.afterPromotion = func() error { return injected }
	if err := s.PromotePending(ctx, "test", "login", "account"); !errors.Is(err, injected) {
		t.Fatalf("promotion error: %v", err)
	}
	path := s.dbPath(accountKind, "test", "account")
	if _, err := os.Stat(path); err != nil {
		t.Fatalf("rename did not occur: %v", err)
	}
	if err := s.RollbackPromotion(ctx, "test", "login", "account"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("rollback did not delete: %v", err)
	}
}

func TestDatabaseCloseWaitsForConnector(t *testing.T) {
	key := make([]byte, 32)
	for i := range key {
		key[i] = 1
	}
	entered, release, closing := make(chan struct{}), make(chan struct{}), make(chan struct{})
	conn := &keyedConnector{drv: &sqlcipher.SQLiteDriver{}, path: filepath.Join(t.TempDir(), "db"), key: key,
		connectHook: func() { close(entered); <-release }, closeHook: func() { close(closing) }}
	db := &Database{DB: sql.OpenDB(conn), conn: conn}
	connected := make(chan error, 1)
	go func() {
		c, err := conn.Connect(context.Background())
		if err == nil {
			err = c.Close()
		}
		connected <- err
	}()
	<-entered
	done := make(chan error, 1)
	go func() { done <- db.Close() }()
	<-closing
	select {
	case err := <-done:
		t.Fatalf("closed during connect: %v", err)
	default:
	}
	for _, b := range key {
		if b != 1 {
			t.Fatal("key cleared during connect")
		}
	}
	close(release)
	if err := <-connected; err != nil {
		t.Fatal(err)
	}
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	for _, b := range key {
		if b != 0 {
			t.Fatal("key not cleared")
		}
	}
	if _, err := conn.Connect(context.Background()); err == nil {
		t.Fatal("connect after close succeeded")
	}
}
