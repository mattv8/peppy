// Package store keeps the bridge host's encrypted databases: one SQLCipher
// file per connector account or pending login, and one host database holding
// the event and send ledgers. Every key is derived from the store key with
// HKDF-SHA256; no plaintext fallback exists.
package store

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"strings"

	"github.com/mattv8/peppy/services/connector/bridge/internal/validate"
)

// maxNameBytes is the store's per-identifier byte budget. It mirrors
// validate.AccountIDMaxBytes, the byte bound enforced for account IDs on every upper layer,
// so an account ID accepted by the protocol, network or plugin-wire validators is always
// accepted here too.
const maxNameBytes = validate.AccountIDMaxBytes

var (
	errNilKeyring = errors.New("store: nil keyring")
	// ErrAccountExists reports a promotion onto an account that already has a store.
	ErrAccountExists = errors.New("store: account already exists")
	// ErrNoPending reports a promotion for a login without a pending store.
	ErrNoPending = errors.New("store: no pending store for login")
)

// checkName rejects empty, oversized and NUL-containing identifiers. NUL is the
// HKDF info separator, so it must never appear inside an identifier.
func checkName(field, value string) error {
	if value == "" || len(value) > maxNameBytes || strings.ContainsRune(value, 0) {
		return fmt.Errorf("store: invalid %s", field)
	}
	return nil
}

// ensureDir creates the store directory with mode 0700. Paths that would break
// the driver's DSN (query, fragment, percent, or a file: URI) are refused.
func ensureDir(dir string) error {
	if strings.ContainsAny(dir, "?#%") || strings.HasPrefix(dir, "file:") {
		return errors.New("store: unsupported directory path")
	}
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	return os.Chmod(dir, 0o700)
}

// syncDir makes renames and removals in dir durable.
func syncDir(dir string) error {
	f, err := os.Open(dir)
	if err != nil {
		return err
	}
	err = f.Sync()
	return errors.Join(err, f.Close())
}

// removeFiles removes path and its SQLite sidecars. Missing files are not errors.
func removeFiles(path string, suffixes ...string) error {
	var errs []error
	for _, suffix := range suffixes {
		err := os.Remove(path + suffix)
		if err != nil && !errors.Is(err, fs.ErrNotExist) {
			errs = append(errs, err)
		}
	}
	return errors.Join(errs...)
}

// removeDB removes a database file with its WAL, shared-memory and journal sidecars.
func removeDB(path string) error {
	return removeFiles(path, "", "-wal", "-shm", "-journal")
}
