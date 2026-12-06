package store

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"sync"
)

const (
	accountKind = "account"
	pendingKind = "pending"
)

var errAccountsClosed = errors.New("store: accounts closed")

// Accounts gives network code one encrypted database per account and per pending login.
// The value returned by OpenAccounts also implements io.Closer; Close releases every open handle.
type Accounts interface {
	OpenAccount(ctx context.Context, network, accountID string) (*sql.DB, error)
	OpenPending(ctx context.Context, network, loginID string) (*sql.DB, error)
	PromotePending(ctx context.Context, network, loginID, accountID string) error
	DeleteAccount(ctx context.Context, network, accountID string) error
	DeletePending(ctx context.Context, network, loginID string) error
}

type accountStore struct {
	dir     string
	keyring *Keyring

	mu      sync.Mutex
	handles map[string]*handle
	closed  bool
}

// OpenAccounts prepares dir (mode 0700) for account stores.
func OpenAccounts(dir string, k *Keyring) (Accounts, error) {
	if k == nil {
		return nil, errNilKeyring
	}
	if err := ensureDir(dir); err != nil {
		return nil, err
	}
	if err := sweepPending(dir); err != nil {
		return nil, err
	}
	return &accountStore{dir: dir, keyring: k, handles: make(map[string]*handle)}, nil
}

// Pending files belong to the previous, now-ended session.
func sweepPending(dir string) error {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return err
	}
	var errs []error
	for _, entry := range entries {
		name := entry.Name()
		base := name
		for _, suffix := range []string{"-wal", "-shm", "-journal"} {
			if strings.HasSuffix(base, suffix) {
				base = strings.TrimSuffix(base, suffix)
				break
			}
		}
		if len(base) != len("pending-")+64+len(".db") || !strings.HasPrefix(base, "pending-") || !strings.HasSuffix(base, ".db") {
			continue
		}
		hash := base[len("pending-") : len("pending-")+64]
		if strings.Trim(hash, "0123456789abcdef") != "" {
			continue
		}
		info, err := entry.Info()
		if err != nil {
			errs = append(errs, err)
			continue
		}
		if !info.Mode().IsRegular() && info.Mode()&os.ModeSymlink == 0 {
			errs = append(errs, fmt.Errorf("store: invalid pending file %q", name))
			continue
		}
		if err := os.Remove(filepath.Join(dir, name)); err != nil && !errors.Is(err, fs.ErrNotExist) {
			errs = append(errs, err)
		}
	}
	return errors.Join(append(errs, syncDir(dir))...)
}

func (s *accountStore) OpenAccount(ctx context.Context, network, accountID string) (*sql.DB, error) {
	if err := checkIDs(network, accountID); err != nil {
		return nil, err
	}
	return s.handleFor(ctx, s.dbPath(accountKind, network, accountID), func() ([]byte, error) {
		return s.keyring.accountKey(network, accountID)
	})
}

func (s *accountStore) OpenPending(ctx context.Context, network, loginID string) (*sql.DB, error) {
	if err := checkIDs(network, loginID); err != nil {
		return nil, err
	}
	return s.handleFor(ctx, s.dbPath(pendingKind, network, loginID), func() ([]byte, error) {
		return s.keyring.pendingKey(network, loginID)
	})
}

// PromotePending re-keys the pending database to the account key and renames it into
// place. It refuses to replace an existing account store; delete the account first.
func (s *accountStore) PromotePending(ctx context.Context, network, loginID, accountID string) error {
	return s.promotePending(ctx, network, loginID, accountID, nil)
}

func (s *accountStore) promotePending(ctx context.Context, network, loginID, accountID string, renamed func() error) error {
	if err := checkIDs(network, loginID, accountID); err != nil {
		return err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.closed {
		return errAccountsClosed
	}

	pendingPath := s.dbPath(pendingKind, network, loginID)
	accountPath := s.dbPath(accountKind, network, accountID)
	if _, err := os.Stat(pendingPath); errors.Is(err, fs.ErrNotExist) {
		return ErrNoPending
	} else if err != nil {
		return err
	}
	if _, err := os.Stat(accountPath); err == nil {
		return ErrAccountExists
	} else if !errors.Is(err, fs.ErrNotExist) {
		return err
	}

	if err := s.closeHandleLocked(pendingPath); err != nil {
		return err
	}
	pendingKey, err := s.keyring.pendingKey(network, loginID)
	if err != nil {
		return err
	}
	defer clear(pendingKey)
	accountKey, err := s.keyring.accountKey(network, accountID)
	if err != nil {
		return err
	}
	defer clear(accountKey)

	if err := rekeyPending(ctx, pendingPath, pendingKey, accountKey); err != nil {
		return err
	}
	// Stale sidecars must not follow the file to its new name.
	if err := removeFiles(accountPath, "-wal", "-shm", "-journal"); err != nil {
		return err
	}
	if err := os.Rename(pendingPath, accountPath); err != nil {
		return err
	}
	if renamed != nil {
		if err := renamed(); err != nil {
			return err
		}
	}
	if err := removeFiles(pendingPath, "-wal", "-shm", "-journal"); err != nil {
		return err
	}
	return syncDir(s.dir)
}

func (s *accountStore) DeleteAccount(_ context.Context, network, accountID string) error {
	if err := checkIDs(network, accountID); err != nil {
		return err
	}
	return s.remove(s.dbPath(accountKind, network, accountID))
}

func (s *accountStore) DeletePending(_ context.Context, network, loginID string) error {
	if err := checkIDs(network, loginID); err != nil {
		return err
	}
	return s.remove(s.dbPath(pendingKind, network, loginID))
}

// Close closes every open handle and zeroizes their keys.
func (s *accountStore) Close() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.closed = true
	var errs []error
	for path := range s.handles {
		errs = append(errs, s.closeHandleLocked(path))
	}
	return errors.Join(errs...)
}

func (s *accountStore) handleFor(ctx context.Context, path string, derive func() ([]byte, error)) (*sql.DB, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.closed {
		return nil, errAccountsClosed
	}
	if h, ok := s.handles[path]; ok {
		return h.db, nil
	}
	key, err := derive()
	if err != nil {
		return nil, err
	}
	defer clear(key)
	h, err := openKeyed(ctx, path, key)
	if err != nil {
		return nil, err
	}
	s.handles[path] = h
	return h.db, nil
}

func (s *accountStore) remove(path string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	closeErr := s.closeHandleLocked(path)
	removeErr := removeDB(path)
	if removeErr != nil {
		return errors.Join(closeErr, removeErr)
	}
	return errors.Join(closeErr, syncDir(s.dir))
}

func (s *accountStore) closeHandleLocked(path string) error {
	h, ok := s.handles[path]
	if !ok {
		return nil
	}
	delete(s.handles, path)
	return h.close()
}

// dbPath hashes the identifiers, so account IDs never reach the file system unescaped.
func (s *accountStore) dbPath(kind, network, id string) string {
	sum := sha256.Sum256([]byte(kind + "\x00" + network + "\x00" + id))
	return filepath.Join(s.dir, kind+"-"+hex.EncodeToString(sum[:])+".db")
}

// rekeyPending moves the pending database from the pending key to the account key.
// If an earlier attempt already re-keyed it, the account key opens it and no rekey runs.
// Either way the file must open under the account key before the caller renames it.
func rekeyPending(ctx context.Context, path string, from, to []byte) error {
	if h, err := openKeyed(ctx, path, from); err == nil {
		err = rekey(ctx, h, to)
		if closeErr := h.close(); err == nil {
			err = closeErr
		}
		if err != nil {
			return err
		}
	}
	h, err := openKeyed(ctx, path, to)
	if err != nil {
		return err
	}
	return h.close()
}

func rekey(ctx context.Context, h *handle, key []byte) error {
	conn, err := h.db.Conn(ctx)
	if err != nil {
		return err
	}
	defer conn.Close()
	_, err = conn.ExecContext(ctx, keyPragma("rekey", key))
	return err
}

// checkIDs validates a network identifier followed by one or more store identifiers.
func checkIDs(network string, ids ...string) error {
	if err := checkName("network", network); err != nil {
		return err
	}
	for _, id := range ids {
		if err := checkName("identifier", id); err != nil {
			return err
		}
	}
	return nil
}
