package host

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"os"
	"sync"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

// DatabaseCloser closes the plugin's open database handle for one account or pending login before
// the host deletes or moves its file. kind is "account" or "pending".
type DatabaseCloser interface {
	CloseDatabase(ctx context.Context, kind, id string) error
}

// PluginStore describes the account store of one plugin network.
type PluginStore struct {
	Network     string
	AccountsDir string         // absolute; created 0700 when missing
	Closer      DatabaseCloser // the plugin's current adapter; nil skips the close step
}

// RoutingStore sends plugin networks to their own plugin account store and every other network to
// the host's account store. It is safe for concurrent use.
type RoutingStore struct {
	hostAccounts network.AccountStore
	// plugins is built once by NewRoutingStore and never changed afterwards.
	plugins map[string]*pluginEntry
}

var (
	_ network.AccountStore      = (*RoutingStore)(nil)
	_ network.KeyedAccountStore = (*RoutingStore)(nil)
)

// pluginEntry holds one plugin network's store. Its mutex guards the lazy open and the close, but
// not the store's own calls, so one network never blocks another.
type pluginEntry struct {
	cfg       PluginStore
	legacyDir string
	keyring   *store.Keyring

	mu        sync.Mutex
	attempted bool
	opens     int // open attempts; tests check that it stays at one
	st        store.PluginAccounts
	err       error
	closed    bool
	fenceMu   sync.Mutex
	fences    map[databaseKey]chan struct{}
}

type databaseKey struct {
	kind string
	id   string
}

// fence reserves all keys atomically, so promotions cannot deadlock with deletions.
func (e *pluginEntry) fence(ctx context.Context, keys ...databaseKey) (func(), error) {
	for {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		e.fenceMu.Lock()
		var wait <-chan struct{}
		for _, key := range keys {
			if ch := e.fences[key]; ch != nil {
				wait = ch
				break
			}
		}
		if wait == nil {
			if e.fences == nil {
				e.fences = make(map[databaseKey]chan struct{})
			}
			done := make(chan struct{})
			for _, key := range keys {
				e.fences[key] = done
			}
			e.fenceMu.Unlock()
			return func() {
				e.fenceMu.Lock()
				for _, key := range keys {
					delete(e.fences, key)
				}
				close(done)
				e.fenceMu.Unlock()
			}, nil
		}
		e.fenceMu.Unlock()
		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-wait:
		}
	}
}

// NewRoutingStore sends plugin networks to their own store.OpenPluginAccounts(AccountsDir,
// legacyDir, keyring), opened on first use, and every other network to hostAccounts.
// If several plugins name the same Network, the first entry wins and the rest are ignored.
func NewRoutingStore(hostAccounts network.AccountStore, legacyDir string, keyring *store.Keyring, plugins []PluginStore) *RoutingStore {
	r := &RoutingStore{hostAccounts: hostAccounts, plugins: make(map[string]*pluginEntry, len(plugins))}
	for _, p := range plugins {
		if _, dup := r.plugins[p.Network]; dup {
			continue
		}
		r.plugins[p.Network] = &pluginEntry{cfg: p, legacyDir: legacyDir, keyring: keyring}
	}
	return r
}

// open returns the plugin store, opening it on the first call. The open, or its error, is cached
// for the life of the routing store.
func (e *pluginEntry) open() (store.PluginAccounts, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.closed {
		return nil, network.ErrSessionClosed
	}
	if !e.attempted {
		e.attempted = true
		e.opens++
		e.st, e.err = e.openStore()
	}
	return e.st, e.err
}

func (e *pluginEntry) openStore() (store.PluginAccounts, error) {
	if err := os.MkdirAll(e.cfg.AccountsDir, 0o700); err != nil {
		return nil, fmt.Errorf("routing: create plugin accounts dir: %w", err)
	}
	return store.OpenPluginAccounts(e.cfg.AccountsDir, e.legacyDir, e.keyring)
}

// close closes the store if it was opened. Later opens fail with ErrSessionClosed.
func (e *pluginEntry) close() error {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.closed {
		return nil
	}
	e.closed = true
	if e.st != nil {
		return e.st.Close()
	}
	return nil
}

// closeDatabase asks the plugin to close its handle; a nil closer has nothing to close.
func (e *pluginEntry) closeDatabase(ctx context.Context, kind, id string) error {
	if e.cfg.Closer == nil {
		return nil
	}
	if err := e.cfg.Closer.CloseDatabase(ctx, kind, id); err != nil {
		return fmt.Errorf("routing: close plugin %s database: %w", kind, err)
	}
	return nil
}

func (r *RoutingStore) OpenAccount(ctx context.Context, networkID, accountID string) (*sql.DB, error) {
	e := r.plugins[networkID]
	if e == nil {
		return r.hostAccounts.OpenAccount(ctx, networkID, accountID)
	}
	st, err := e.open()
	if err != nil {
		return nil, err
	}
	return st.OpenAccount(ctx, networkID, accountID)
}

func (r *RoutingStore) OpenPending(ctx context.Context, networkID, loginID string) (*sql.DB, error) {
	e := r.plugins[networkID]
	if e == nil {
		return r.hostAccounts.OpenPending(ctx, networkID, loginID)
	}
	st, err := e.open()
	if err != nil {
		return nil, err
	}
	return st.OpenPending(ctx, networkID, loginID)
}

// PromotePending closes the plugin's pending handle first. If that fails, nothing is promoted.
func (r *RoutingStore) PromotePending(ctx context.Context, networkID, loginID, accountID string) error {
	e := r.plugins[networkID]
	if e == nil {
		return r.hostAccounts.PromotePending(ctx, networkID, loginID, accountID)
	}
	release, err := e.fence(ctx, databaseKey{"pending", loginID}, databaseKey{"account", accountID})
	if err != nil {
		return err
	}
	defer release()
	st, err := e.open()
	if err != nil {
		return err
	}
	if err := e.closeDatabase(ctx, "pending", loginID); err != nil {
		return err
	}
	return st.PromotePending(ctx, networkID, loginID, accountID)
}

// DeleteAccount closes the plugin's account handle first. If that fails, nothing is deleted.
func (r *RoutingStore) DeleteAccount(ctx context.Context, networkID, accountID string) error {
	e := r.plugins[networkID]
	if e == nil {
		return r.hostAccounts.DeleteAccount(ctx, networkID, accountID)
	}
	release, err := e.fence(ctx, databaseKey{"account", accountID})
	if err != nil {
		return err
	}
	defer release()
	st, err := e.open()
	if err != nil {
		return err
	}
	if err := e.closeDatabase(ctx, "account", accountID); err != nil {
		return err
	}
	return st.DeleteAccount(ctx, networkID, accountID)
}

// RollbackPromotion removes only an account still owned by the given login.
func (r *RoutingStore) RollbackPromotion(ctx context.Context, networkID, loginID, accountID string) error {
	e := r.plugins[networkID]
	if e == nil {
		return nil
	}
	release, err := e.fence(ctx, databaseKey{"account", accountID})
	if err != nil {
		return err
	}
	defer release()
	st, err := e.open()
	if err != nil {
		return err
	}
	owner, ok, err := st.PromotionOwner(networkID, accountID)
	if err != nil {
		return err
	}
	if !ok || owner != loginID {
		return nil
	}
	if err := e.closeDatabase(ctx, "account", accountID); err != nil {
		return err
	}
	return st.RollbackPromotion(ctx, networkID, loginID, accountID)
}

// DeletePending closes the plugin's pending handle first. If that fails, nothing is deleted.
func (r *RoutingStore) DeletePending(ctx context.Context, networkID, loginID string) error {
	e := r.plugins[networkID]
	if e == nil {
		return r.hostAccounts.DeletePending(ctx, networkID, loginID)
	}
	release, err := e.fence(ctx, databaseKey{"pending", loginID})
	if err != nil {
		return err
	}
	defer release()
	st, err := e.open()
	if err != nil {
		return err
	}
	if err := e.closeDatabase(ctx, "pending", loginID); err != nil {
		return err
	}
	return st.DeletePending(ctx, networkID, loginID)
}

// LeaseAccount issues a lease for a plugin network. Host networks have no database leases.
func (r *RoutingStore) LeaseAccount(ctx context.Context, networkID, accountID string) (network.DatabaseLease, error) {
	e := r.plugins[networkID]
	if e == nil {
		return network.DatabaseLease{}, errNoLeases
	}
	release, err := e.fence(ctx, databaseKey{"account", accountID})
	if err != nil {
		return network.DatabaseLease{}, err
	}
	defer release()
	st, err := e.open()
	if err != nil {
		return network.DatabaseLease{}, err
	}
	return st.LeaseAccount(ctx, networkID, accountID)
}

// LeasePending issues a lease for a plugin network. Host networks have no database leases.
func (r *RoutingStore) LeasePending(ctx context.Context, networkID, loginID string) (network.DatabaseLease, error) {
	e := r.plugins[networkID]
	if e == nil {
		return network.DatabaseLease{}, errNoLeases
	}
	release, err := e.fence(ctx, databaseKey{"pending", loginID})
	if err != nil {
		return network.DatabaseLease{}, err
	}
	defer release()
	st, err := e.open()
	if err != nil {
		return network.DatabaseLease{}, err
	}
	return st.LeasePending(ctx, networkID, loginID)
}

var errNoLeases = fmt.Errorf("%w: network has no database leases", network.ErrInvalid)

// Close closes every plugin store that was opened. It never closes the host store and is
// idempotent. Afterwards, plugin-network calls return network.ErrSessionClosed.
func (r *RoutingStore) Close() error {
	var errs []error
	for _, e := range r.plugins {
		errs = append(errs, e.close())
	}
	return errors.Join(errs...)
}
