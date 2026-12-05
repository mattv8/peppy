package store

import (
	"context"
	"database/sql"
	"database/sql/driver"
	"encoding/hex"
	"errors"
	"fmt"
	"net/url"
	"os"

	sqlcipher "github.com/mutecomm/go-sqlcipher/v4"
)

// connectionSetup runs on every new connection after the key pragma.
var connectionSetup = []string{
	"PRAGMA temp_store = MEMORY",
	"PRAGMA busy_timeout = 5000",
	"PRAGMA synchronous = FULL",
	"PRAGMA journal_mode = WAL",
}

// keyedConnector opens SQLCipher connections; each one is keyed before any read.
type keyedConnector struct {
	drv  *sqlcipher.SQLiteDriver
	path string
	key  []byte
}

// Connect opens the file with the raw key in the DSN, which the driver applies
// before any other statement. Executing PRAGMA key after Open did not reopen reliably.
// Foreign keys are enforced on every connection; network device stores rely on them.
func (c *keyedConnector) Connect(context.Context) (driver.Conn, error) {
	conn, err := c.drv.Open(c.path + "?_pragma_key=" + url.QueryEscape(keyLiteral(c.key)) + "&_foreign_keys=1")
	if err != nil {
		return nil, err
	}
	if err := setupConnection(conn); err != nil {
		_ = conn.Close()
		return nil, err
	}
	return conn, nil
}

func (c *keyedConnector) Driver() driver.Driver { return c.drv }

// keyLiteral is SQLCipher's raw-key form for a 32-byte key; no KDF runs.
func keyLiteral(key []byte) string {
	return "x'" + hex.EncodeToString(key) + "'"
}

// keyPragma builds a rekey statement for an open, keyed connection.
func keyPragma(name string, key []byte) string {
	return "PRAGMA " + name + " = \"" + keyLiteral(key) + "\""
}

func setupConnection(conn driver.Conn) error {
	execer, ok := conn.(driver.ExecerContext)
	if !ok {
		return errors.New("store: driver cannot execute statements")
	}
	ctx := context.Background()
	for _, query := range connectionSetup {
		if _, err := execer.ExecContext(ctx, query, nil); err != nil {
			return err
		}
	}
	return nil
}

// verifyOpen forces the first connection, then checks that SQLCipher is linked
// and that the database passes cipher_integrity_check.
func verifyOpen(ctx context.Context, db *sql.DB) error {
	if err := db.PingContext(ctx); err != nil {
		return fmt.Errorf("store: open database: %w", err)
	}
	var version string
	if err := db.QueryRowContext(ctx, "PRAGMA cipher_version").Scan(&version); err != nil {
		return fmt.Errorf("store: cipher version: %w", err)
	}
	if version == "" {
		return errors.New("store: SQLCipher is not active")
	}
	rows, err := db.QueryContext(ctx, "PRAGMA cipher_integrity_check")
	if err != nil {
		return fmt.Errorf("store: integrity check: %w", err)
	}
	defer rows.Close()
	if rows.Next() {
		return errors.New("store: integrity check failed")
	}
	return rows.Err()
}

// handle owns one open keyed database and the key its connector uses.
type handle struct {
	db  *sql.DB
	key []byte
}

// openKeyed opens (or creates, mode 0600) the database at path with key.
// The key is copied; the caller keeps and zeroes its own slice.
func openKeyed(ctx context.Context, path string, key []byte) (*handle, error) {
	if err := ensureFile(path); err != nil {
		return nil, err
	}
	conn := &keyedConnector{drv: &sqlcipher.SQLiteDriver{}, path: path, key: append([]byte(nil), key...)}
	db := sql.OpenDB(conn)
	if err := verifyOpen(ctx, db); err != nil {
		_ = db.Close()
		clear(conn.key)
		return nil, err
	}
	return &handle{db: db, key: conn.key}, nil
}

func (h *handle) close() error {
	err := h.db.Close()
	clear(h.key)
	return err
}

// ensureFile creates the database file with mode 0600 before SQLite touches it.
func ensureFile(path string) error {
	f, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return err
	}
	if err := f.Chmod(0o600); err != nil {
		_ = f.Close()
		return err
	}
	return f.Close()
}
