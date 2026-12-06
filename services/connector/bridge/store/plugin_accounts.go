package store

import (
	"context"
	"database/sql"
	"errors"
	"io"
	"io/fs"
	"log"
	"os"
	"path/filepath"
	"strings"
	"sync"

	"github.com/mattv8/peppy/services/connector/bridge/network"
)

const maxPluginAccounts = 64

// PluginAccounts issues keys to a plugin and manages its account files.
type PluginAccounts interface {
	network.AccountStore
	network.KeyedAccountStore
	RollbackPromotion(ctx context.Context, network, loginID, accountID string) error
	PromotionOwner(network, accountID string) (string, bool, error)
	Close() error
}

// PromotionOwner reports the login that created this account in the current session.
func (s *pluginAccounts) PromotionOwner(networkID, accountID string) (string, bool, error) {
	s.operations.Lock()
	defer s.operations.Unlock()
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.closed {
		return "", false, network.ErrSessionClosed
	}
	if err := checkIDs(networkID, accountID); err != nil {
		return "", false, err
	}
	owner, ok := s.owners[s.dbPath(accountKind, networkID, accountID)]
	return owner, ok, nil
}

type pluginAccounts struct {
	*accountStore
	legacyDir      string
	operations     sync.Mutex
	owners         map[string]string
	afterPromotion func() error
}

// OpenPluginAccounts prepares a plugin's account directory.
func OpenPluginAccounts(dir, legacyDir string, k *Keyring) (PluginAccounts, error) {
	accounts, err := OpenAccounts(dir, k)
	if err != nil {
		return nil, err
	}
	return &pluginAccounts{accountStore: accounts.(*accountStore), legacyDir: legacyDir, owners: make(map[string]string)}, nil
}

func (s *pluginAccounts) OpenAccount(context.Context, string, string) (*sql.DB, error) {
	return nil, network.ErrHeldByPlugin
}

func (s *pluginAccounts) OpenPending(context.Context, string, string) (*sql.DB, error) {
	return nil, network.ErrHeldByPlugin
}

func (s *pluginAccounts) LeaseAccount(ctx context.Context, networkID, accountID string) (network.DatabaseLease, error) {
	return s.lease(ctx, accountKind, networkID, accountID)
}

func (s *pluginAccounts) LeasePending(ctx context.Context, networkID, loginID string) (network.DatabaseLease, error) {
	return s.lease(ctx, pendingKind, networkID, loginID)
}

func (s *pluginAccounts) lease(ctx context.Context, kind, networkID, id string) (network.DatabaseLease, error) {
	s.operations.Lock()
	defer s.operations.Unlock()
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.closed {
		return network.DatabaseLease{}, network.ErrSessionClosed
	}
	if err := checkIDs(networkID, id); err != nil {
		return network.DatabaseLease{}, err
	}
	if err := ctx.Err(); err != nil {
		return network.DatabaseLease{}, err
	}
	path := s.dbPath(kind, networkID, id)
	if kind == accountKind {
		if err := s.migrate(path); err != nil {
			return network.DatabaseLease{}, err
		}
	}
	var key []byte
	var err error
	if kind == accountKind {
		key, err = s.keyring.accountKey(networkID, id)
	} else {
		key, err = s.keyring.pendingKey(networkID, id)
	}
	if err != nil {
		return network.DatabaseLease{}, err
	}
	if _, err := os.Stat(path); errors.Is(err, fs.ErrNotExist) {
		if kind == accountKind {
			full, countErr := s.accountsFull()
			if countErr != nil {
				clear(key)
				return network.DatabaseLease{}, countErr
			}
			if full {
				clear(key)
				return network.DatabaseLease{}, ErrFull
			}
		}
		h, openErr := openKeyed(ctx, path, key)
		if openErr == nil {
			openErr = h.close()
		}
		if openErr != nil {
			clear(key)
			return network.DatabaseLease{}, openErr
		}
	} else if err != nil {
		clear(key)
		return network.DatabaseLease{}, err
	}
	return network.DatabaseLease{Path: path, Key: key}, nil
}

func (s *pluginAccounts) accountsFull() (bool, error) {
	dir, err := os.Open(s.dir)
	if err != nil {
		return false, err
	}
	defer dir.Close()
	// This bounds host-managed account allocations, not disk bytes or inodes.
	count := 0
	for {
		entries, err := dir.ReadDir(64)
		for _, entry := range entries {
			name := entry.Name()
			if !entry.IsDir() && len(name) == len("account-")+64+len(".db") && strings.HasPrefix(name, "account-") && strings.HasSuffix(name, ".db") && strings.Trim(name[len("account-"):len("account-")+64], "0123456789abcdef") == "" {
				count++
				if count >= maxPluginAccounts {
					return true, nil
				}
			}
		}
		if errors.Is(err, io.EOF) {
			return false, nil
		}
		if err != nil {
			return false, err
		}
	}
}

func (s *pluginAccounts) DeleteAccount(_ context.Context, networkID, accountID string) error {
	s.operations.Lock()
	defer s.operations.Unlock()
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.closed {
		return network.ErrSessionClosed
	}
	if err := checkIDs(networkID, accountID); err != nil {
		return err
	}
	path := s.dbPath(accountKind, networkID, accountID)
	delete(s.owners, path)
	errs := []error{s.closeHandleLocked(path), removeDB(path), syncDir(s.dir)}
	if s.legacyDir != "" && filepath.Clean(s.legacyDir) != filepath.Clean(s.dir) {
		legacy := filepath.Join(s.legacyDir, filepath.Base(path))
		errs = append(errs, removeDB(legacy))
		if err := syncDir(s.legacyDir); err != nil && !errors.Is(err, fs.ErrNotExist) {
			errs = append(errs, err)
		}
	}
	return errors.Join(errs...)
}

func (s *pluginAccounts) PromotePending(ctx context.Context, networkID, loginID, accountID string) error {
	s.operations.Lock()
	defer s.operations.Unlock()
	s.mu.Lock()
	closed := s.closed
	s.mu.Unlock()
	if closed {
		return network.ErrSessionClosed
	}
	if err := checkIDs(networkID, loginID, accountID); err != nil {
		return err
	}
	if s.legacyDir != "" && filepath.Clean(s.legacyDir) != filepath.Clean(s.dir) {
		path := s.dbPath(accountKind, networkID, accountID)
		legacy := filepath.Join(s.legacyDir, filepath.Base(path))
		if _, err := os.Stat(legacy); err == nil {
			return ErrAccountExists
		} else if !errors.Is(err, fs.ErrNotExist) {
			return err
		}
	}
	pendingPath := s.dbPath(pendingKind, networkID, loginID)
	accountPath := s.dbPath(accountKind, networkID, accountID)
	if _, err := os.Stat(pendingPath); err == nil {
		if _, err := os.Stat(accountPath); errors.Is(err, fs.ErrNotExist) {
			full, err := s.accountsFull()
			if err != nil {
				return err
			}
			if full {
				return ErrFull
			}
		} else if err != nil {
			return err
		}
	} else if !errors.Is(err, fs.ErrNotExist) {
		return err
	}
	return s.accountStore.promotePending(ctx, networkID, loginID, accountID, func() error {
		s.owners[accountPath] = loginID
		if s.afterPromotion != nil {
			return s.afterPromotion()
		}
		return nil
	})
}

func (s *pluginAccounts) DeletePending(ctx context.Context, networkID, loginID string) error {
	s.operations.Lock()
	defer s.operations.Unlock()
	s.mu.Lock()
	closed := s.closed
	s.mu.Unlock()
	if closed {
		return network.ErrSessionClosed
	}
	delete(s.owners, s.dbPath(pendingKind, networkID, loginID))
	return s.accountStore.DeletePending(ctx, networkID, loginID)
}

// RollbackPromotion deletes only the account created by this login.
func (s *pluginAccounts) RollbackPromotion(_ context.Context, networkID, loginID, accountID string) error {
	s.operations.Lock()
	defer s.operations.Unlock()
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.closed {
		return network.ErrSessionClosed
	}
	if err := checkIDs(networkID, loginID, accountID); err != nil {
		return err
	}
	path := s.dbPath(accountKind, networkID, accountID)
	if s.owners[path] != loginID {
		return nil
	}
	if err := errors.Join(s.closeHandleLocked(path), removeDB(path), syncDir(s.dir)); err != nil {
		return err
	}
	delete(s.owners, path)
	return nil
}

func (s *pluginAccounts) Close() error {
	s.operations.Lock()
	defer s.operations.Unlock()
	return s.accountStore.Close()
}

func (s *pluginAccounts) migrate(path string) error {
	if _, err := os.Stat(path); err == nil {
		return nil
	} else if !errors.Is(err, fs.ErrNotExist) {
		return err
	}
	if s.legacyDir == "" || filepath.Clean(s.legacyDir) == filepath.Clean(s.dir) {
		return nil
	}
	old := filepath.Join(s.legacyDir, filepath.Base(path))
	if _, err := os.Stat(old); errors.Is(err, fs.ErrNotExist) {
		return nil
	} else if err != nil {
		return err
	}
	count := 0
	for _, suffix := range []string{"-wal", "-shm", "-journal", ""} {
		if suffix != "" {
			if _, err := os.Stat(path + suffix); err == nil {
				if _, err := os.Stat(old + suffix); err == nil {
					return errors.New("store: conflicting migration sidecars")
				} else if !errors.Is(err, fs.ErrNotExist) {
					return err
				}
				continue
			} else if !errors.Is(err, fs.ErrNotExist) {
				return err
			}
		}
		if err := os.Rename(old+suffix, path+suffix); errors.Is(err, fs.ErrNotExist) && suffix != "" {
			continue
		} else if err != nil {
			return err
		}
		count++
		if suffix != "" {
			if err := errors.Join(syncDir(s.legacyDir), syncDir(s.dir)); err != nil {
				return err
			}
		}
	}
	if err := errors.Join(syncDir(s.legacyDir), syncDir(s.dir)); err != nil {
		return err
	}
	log.Printf("store: migrated %d account files", count)
	return nil
}
