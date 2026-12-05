package store

import (
	"context"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestOpenAccountsSweepsAbandonedPendingAndPreservesAccounts(t *testing.T) {
	ctx := context.Background()
	dir := t.TempDir()
	keyring := newKeyring(t, 9)
	accounts := openTestAccounts(t, dir, keyring)
	promoted, err := accounts.OpenPending(ctx, "fake", "promoted")
	if err != nil {
		t.Fatal(err)
	}
	writeMarker(t, promoted, "promoted marker")
	if err := accounts.PromotePending(ctx, "fake", "promoted", "account"); err != nil {
		t.Fatal(err)
	}
	if _, err := accounts.OpenPending(ctx, "fake", "abandoned"); err != nil {
		t.Fatal(err)
	}
	pendingPath := accountPath(t, accounts, pendingKind, "fake", "abandoned")
	if err := accounts.(io.Closer).Close(); err != nil {
		t.Fatal(err)
	}
	for _, suffix := range []string{"-wal", "-shm", "-journal"} {
		if err := os.WriteFile(pendingPath+suffix, []byte("fixture"), 0600); err != nil {
			t.Fatal(err)
		}
	}
	orphan := filepath.Join(dir, "pending-"+strings.Repeat("a", 64)+".db-wal")
	unknown := filepath.Join(dir, "pending-"+strings.Repeat("A", 64)+".db")
	target := filepath.Join(dir, "unrelated")
	link := filepath.Join(dir, "pending-"+strings.Repeat("b", 64)+".db")
	for _, path := range []string{orphan, unknown, target} {
		if err := os.WriteFile(path, []byte("fixture"), 0600); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.Symlink(target, link); err != nil {
		t.Fatal(err)
	}
	reopened := openTestAccounts(t, dir, keyring)
	for _, path := range []string{pendingPath, pendingPath + "-wal", pendingPath + "-shm", pendingPath + "-journal", orphan, link} {
		if _, err := os.Lstat(path); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("%s was not removed: %v", path, err)
		}
	}
	for _, path := range []string{unknown, target} {
		if _, err := os.Stat(path); err != nil {
			t.Fatalf("unrelated file %s: %v", path, err)
		}
	}
	account, err := reopened.OpenAccount(ctx, "fake", "account")
	if err != nil {
		t.Fatal(err)
	}
	markers := readMarkers(t, account)
	if len(markers) != 1 || markers[0] != "promoted marker" {
		t.Fatalf("promoted account markers = %v", markers)
	}
	if _, err := accounts.OpenPending(ctx, "fake", "late"); !errors.Is(err, errAccountsClosed) {
		t.Fatalf("closed store OpenPending error = %v", err)
	}
	if _, err := reopened.OpenPending(ctx, "fake", "late"); err != nil {
		t.Fatal(err)
	}
	if err := accounts.PromotePending(ctx, "fake", "late", "late-account"); !errors.Is(err, errAccountsClosed) {
		t.Fatalf("closed store PromotePending error = %v", err)
	}
}

func TestOpenAccountsRetriesFailedSweep(t *testing.T) {
	dir := t.TempDir()
	blocked := filepath.Join(dir, "pending-"+strings.Repeat("c", 64)+".db")
	if err := os.Mkdir(blocked, 0700); err != nil {
		t.Fatal(err)
	}
	keyring := newKeyring(t, 10)
	if _, err := OpenAccounts(dir, keyring); err == nil {
		t.Fatal("expected sweep failure for a directory")
	}
	if err := os.Remove(blocked); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(blocked, []byte("fixture"), 0600); err != nil {
		t.Fatal(err)
	}
	openTestAccounts(t, dir, keyring)
	if _, err := os.Lstat(blocked); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("retry did not remove pending file: %v", err)
	}
}
