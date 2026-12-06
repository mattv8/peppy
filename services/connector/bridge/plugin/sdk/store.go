package sdk

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"path/filepath"
	"strings"
	"sync"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/wire"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

// handleKey names one database handle: its kind (wire.StoreKindAccount or wire.StoreKindPending),
// its network and its id.
type handleKey struct {
	kind    string
	network string
	id      string
}

// entry is the state of one handle key. Its fields are guarded by storeProxy.mu.
type entry struct {
	db        *store.Database // the open handle, or nil
	opening   *attempt        // a lease and open in flight, or nil
	closing   chan struct{}   // open while db is being closed; closed once it is
	mutating  chan struct{}   // open while a destructive host call for the key runs; closed after
	uncertain bool            // a mutation may still be running at the host
}

// attempt is one lease-and-open of a key. A close or a destructive call fences it: the opener then
// closes whatever it opened and returns network.ErrAccountFenced, so nothing is cached for the key.
type attempt struct {
	fenced bool          // a close or destructive call ended the attempt before it cached
	local  bool          // the lease arrived; OpenDatabase runs next (closers wait for this)
	done   chan struct{} // closed when the attempt ends
}

// storeProxy is the session's network.AccountStore. It leases each database from the host, opens
// the existing file with the leased key, and caches the handle until the network, the host or the
// session closes it.
//
// Locking: mu guards every field below it and is never held across a host call or a database
// close. Waiting happens on per-key channels, outside mu.
//
// Destructive calls hold their key fenced through the host RPC. An ambiguous outcome keeps it
// fenced until session end. A store_close does not wait for the RPC: the handle is already closed.
type storeProxy struct {
	link
	accountsDir string

	// Test hooks, set before the proxy is used concurrently. Nil in production.
	beforeOpen  func() // runs after a lease arrives, before OpenDatabase
	beforeClose func() // runs before a cached handle is closed

	mu      sync.Mutex
	closed  bool
	entries map[handleKey]*entry
	shut    chan struct{} // closed when closeAll has finished
	opened  int           // databases opened
	closedN int           // databases closed; opened - closedN are live
}

var _ network.AccountStore = (*storeProxy)(nil)

func newStoreProxy(l link, accountsDir string) *storeProxy {
	return &storeProxy{
		link:        l,
		accountsDir: accountsDir,
		entries:     map[handleKey]*entry{},
		shut:        make(chan struct{}),
	}
}

func (p *storeProxy) OpenAccount(ctx context.Context, netID, accountID string) (*sql.DB, error) {
	req := wire.LeaseAccountRequest{Network: netID, AccountID: accountID}
	return p.open(ctx, handleKey{kind: wire.StoreKindAccount, network: netID, id: accountID}, wire.MStoreLeaseAccount, req)
}

func (p *storeProxy) OpenPending(ctx context.Context, netID, loginID string) (*sql.DB, error) {
	req := wire.LeasePendingRequest{Network: netID, LoginID: loginID}
	return p.open(ctx, handleKey{kind: wire.StoreKindPending, network: netID, id: loginID}, wire.MStoreLeasePending, req)
}

// PromotePending fences the pending key for the host's promote.
func (p *storeProxy) PromotePending(ctx context.Context, netID, loginID, accountID string) error {
	key := handleKey{kind: wire.StoreKindPending, network: netID, id: loginID}
	req := wire.PromotePendingRequest{Network: netID, LoginID: loginID, AccountID: accountID}
	return p.mutate(ctx, key, func() error {
		return p.conn.Call(ctx, wire.MStorePromotePending, req, nil)
	})
}

// DeleteAccount fences the account key for the host's delete.
func (p *storeProxy) DeleteAccount(ctx context.Context, netID, accountID string) error {
	key := handleKey{kind: wire.StoreKindAccount, network: netID, id: accountID}
	req := wire.DeleteAccountRequest{Network: netID, AccountID: accountID}
	return p.mutate(ctx, key, func() error {
		return p.conn.Call(ctx, wire.MStoreDeleteAccount, req, nil)
	})
}

// DeletePending fences the pending key for the host's delete.
func (p *storeProxy) DeletePending(ctx context.Context, netID, loginID string) error {
	key := handleKey{kind: wire.StoreKindPending, network: netID, id: loginID}
	req := wire.DeletePendingRequest{Network: netID, LoginID: loginID}
	return p.mutate(ctx, key, func() error {
		return p.conn.Call(ctx, wire.MStoreDeletePending, req, nil)
	})
}

// open returns the cached handle for key. Otherwise it leases the database, unless another
// attempt is in flight, a close runs for the key, or a destructive call holds it; then it waits
// for that to finish first.
func (p *storeProxy) open(ctx context.Context, key handleKey, method string, req any) (*sql.DB, error) {
	for {
		p.mu.Lock()
		if p.closed {
			p.mu.Unlock()
			return nil, network.ErrSessionClosed
		}
		e := p.entries[key]
		if e != nil && e.uncertain {
			p.mu.Unlock()
			return nil, network.ErrAccountFenced
		}
		if e != nil && e.db != nil {
			db := e.db.DB
			p.mu.Unlock()
			return db, nil
		}
		if wait := e.busy(); wait != nil {
			p.mu.Unlock()
			if err := waitOne(ctx, wait); err != nil {
				return nil, err
			}
			continue
		}
		if e == nil {
			e = &entry{}
			p.entries[key] = e
		}
		a := &attempt{done: make(chan struct{})}
		e.opening = a
		p.mu.Unlock()
		return p.leaseAndOpen(ctx, key, e, a, method, req)
	}
}

// busy returns the channel a new open must wait for, or nil. A nil entry is idle.
func (e *entry) busy() chan struct{} {
	switch {
	case e == nil:
		return nil
	case e.closing != nil:
		return e.closing
	case e.opening != nil:
		return e.opening.done
	case e.mutating != nil:
		return e.mutating
	}
	return nil
}

// leaseAndOpen runs one attempt: the lease RPC, then OpenDatabase, then caching. Every path ends
// the attempt exactly once.
func (p *storeProxy) leaseAndOpen(ctx context.Context, key handleKey, e *entry, a *attempt, method string, req any) (*sql.DB, error) {
	var lease wire.LeaseReply
	if err := p.conn.Call(ctx, method, req, &lease); err != nil {
		clear(lease.Key)
		p.finish(key, e, a, nil)
		return nil, err
	}
	path, err := p.checkLease(lease)
	if err != nil {
		clear(lease.Key)
		p.finish(key, e, a, nil)
		return nil, err
	}
	if err := p.markLocal(a); err != nil {
		clear(lease.Key)
		p.finish(key, e, a, nil)
		return nil, err
	}
	if p.beforeOpen != nil {
		p.beforeOpen()
	}
	// OpenDatabase owns lease.Key from here on: it zeroizes the key on failure too.
	db, err := store.OpenDatabase(path, lease.Key)
	if err != nil {
		p.finish(key, e, a, nil)
		return nil, err
	}
	return p.adopt(key, e, a, db)
}

// checkLease validates the host's reply and returns its clean path. insideDir is a consistency
// check on the host's path, not a filesystem fence: the host is trusted, and the fence is Landlock.
func (p *storeProxy) checkLease(lease wire.LeaseReply) (string, error) {
	if err := lease.Validate(); err != nil {
		return "", err
	}
	path := filepath.Clean(lease.Path)
	if !insideDir(p.accountsDir, path) {
		return "", fmt.Errorf("sdk: lease path outside the accounts directory: %w", network.ErrInvalid)
	}
	return path, nil
}

// markLocal records that the lease arrived. It refuses when the session closed or the attempt was
// fenced, so no database is opened for it.
func (p *storeProxy) markLocal(a *attempt) error {
	p.mu.Lock()
	defer p.mu.Unlock()
	if err := p.refusalLocked(a); err != nil {
		return err
	}
	a.local = true
	return nil
}

// adopt caches a freshly opened database, unless the attempt was fenced or the session closed
// while it opened. The decision and the caching happen under one lock hold, so a closer that runs
// after it sees the handle.
func (p *storeProxy) adopt(key handleKey, e *entry, a *attempt, db *store.Database) (*sql.DB, error) {
	p.mu.Lock()
	p.opened++
	if err := p.refusalLocked(a); err != nil {
		p.mu.Unlock()
		p.closeDB(db)
		p.finish(key, e, a, nil)
		return nil, err
	}
	p.finishLocked(key, e, a, db)
	p.mu.Unlock()
	return db.DB, nil
}

// refusalLocked reports why an attempt must not cache: the session closed, or the attempt was
// fenced. It returns nil when the attempt may proceed.
func (p *storeProxy) refusalLocked(a *attempt) error {
	switch {
	case p.closed:
		return network.ErrSessionClosed
	case a.fenced:
		return network.ErrAccountFenced
	}
	return nil
}

// finish ends attempt a, caching db when it is non-nil.
func (p *storeProxy) finish(key handleKey, e *entry, a *attempt, db *store.Database) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.finishLocked(key, e, a, db)
}

func (p *storeProxy) finishLocked(key handleKey, e *entry, a *attempt, db *store.Database) {
	if e.opening == a {
		e.opening = nil
	}
	if db != nil {
		e.db = db
	}
	close(a.done)
	p.pruneLocked(key, e)
}

// pruneLocked forgets an idle entry, if it is still the one the map holds.
func (p *storeProxy) pruneLocked(key handleKey, e *entry) {
	if e.db == nil && e.opening == nil && e.closing == nil && e.mutating == nil && !e.uncertain && p.entries[key] == e {
		delete(p.entries, key)
	}
}

// closeKey is the store_close path. It fences an attempt in flight for the key and closes the
// cached handle. It waits only for work already local: a database being opened, or a close another
// caller is running. It never waits for a lease RPC or a destructive host call, so a store_close
// that the host sends during its own promote or delete acks at once. ctx bounds the waits.
func (p *storeProxy) closeKey(ctx context.Context, key handleKey) error {
	p.mu.Lock()
	if p.closed {
		p.mu.Unlock()
		return network.ErrSessionClosed
	}
	e := p.entries[key]
	if e == nil {
		p.mu.Unlock()
		return nil
	}
	var waits []chan struct{}
	if a := e.opening; a != nil {
		a.fenced = true
		if a.local {
			waits = append(waits, a.done)
		}
	}
	if db := e.db; db != nil {
		e.db = nil
		done := make(chan struct{})
		e.closing = done
		p.mu.Unlock()
		if p.beforeClose != nil {
			p.beforeClose()
		}
		p.closeDB(db)
		p.mu.Lock()
		e.closing = nil
		close(done)
		p.pruneLocked(key, e)
	} else if e.closing != nil {
		waits = append(waits, e.closing)
	}
	p.mu.Unlock()
	return waitAll(ctx, waits)
}

// mutate runs a destructive host call for key. The key stays fenced for the whole call: its cached
// handle is closed first, no open of the key starts until the call returns, and an open already
// local finishes before the call. A store_close for the key acks without waiting for this call.
func (p *storeProxy) mutate(ctx context.Context, key handleKey, call func() error) error {
	e, mutation, err := p.beginMutation(ctx, key)
	if err != nil {
		return err
	}
	err = call()
	var remoteErr *wire.RemoteError
	ambiguous := err != nil && !errors.Is(err, wire.ErrNotSent) && !errors.As(err, &remoteErr)
	p.endMutation(key, e, mutation, ambiguous)
	return err
}

// beginMutation claims key for a destructive call and closes its cached handle. It waits for a
// close or another destructive call on the key first.
func (p *storeProxy) beginMutation(ctx context.Context, key handleKey) (*entry, chan struct{}, error) {
	for {
		p.mu.Lock()
		if p.closed {
			p.mu.Unlock()
			return nil, nil, network.ErrSessionClosed
		}
		e := p.entries[key]
		if e != nil && e.uncertain {
			p.mu.Unlock()
			return nil, nil, network.ErrAccountFenced
		}
		if e == nil {
			e = &entry{}
			p.entries[key] = e
		}
		if wait := firstNonNil(e.closing, e.mutating); wait != nil {
			p.mu.Unlock()
			if err := waitOne(ctx, wait); err != nil {
				return nil, nil, err
			}
			continue
		}

		var waits []chan struct{}
		if a := e.opening; a != nil {
			a.fenced = true
			if a.local {
				waits = append(waits, a.done)
			}
		}
		mutation := make(chan struct{})
		e.mutating = mutation
		db := e.db
		e.db = nil
		var closing chan struct{}
		if db != nil {
			closing = make(chan struct{})
			e.closing = closing
		}
		p.mu.Unlock()

		if db != nil {
			if p.beforeClose != nil {
				p.beforeClose()
			}
			p.closeDB(db)
			p.mu.Lock()
			e.closing = nil
			close(closing)
			p.mu.Unlock()
		}
		for _, w := range waits {
			<-w
		}
		return e, mutation, nil
	}
}

// endMutation wakes waiters, retaining the fence when the host's outcome is unknown.
func (p *storeProxy) endMutation(key handleKey, e *entry, mutation chan struct{}, ambiguous bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	e.uncertain = ambiguous
	e.mutating = nil
	close(mutation)
	p.pruneLocked(key, e)
}

// closeAll ends the session: it refuses later calls, fences every attempt, closes every cached
// handle (zeroizing its key) and waits for the closes and local opens already in progress. Lease
// RPCs and destructive host calls are not waited for; their openers see the closed session and
// keep nothing. Callers that arrive after it started wait for shut to close.
func (p *storeProxy) closeAll() {
	p.mu.Lock()
	if p.closed {
		p.mu.Unlock()
		<-p.shut
		return
	}
	p.closed = true
	var waits []chan struct{}
	var dbs []*store.Database
	for _, e := range p.entries {
		if a := e.opening; a != nil {
			a.fenced = true
			if a.local {
				waits = append(waits, a.done)
			}
		}
		if e.db != nil {
			dbs = append(dbs, e.db)
			e.db = nil
		}
		if e.closing != nil {
			waits = append(waits, e.closing)
		}
	}
	p.entries = map[handleKey]*entry{}
	p.mu.Unlock()

	for _, db := range dbs {
		p.closeDB(db)
	}
	for _, w := range waits {
		<-w
	}
	close(p.shut)
}

// closeDB closes one database outside the lock. Close zeroizes its key.
func (p *storeProxy) closeDB(db *store.Database) {
	_ = db.Close()
	p.mu.Lock()
	p.closedN++
	p.mu.Unlock()
}

// closeHandle is the host's store_close. It acks once the handle for key is closed. During
// teardown it waits for the teardown to finish, bounded by ctx; if ctx ends first it returns the
// error, so the host falls back to waiting for process exit.
func (p *storeProxy) closeHandle(ctx context.Context, key handleKey) error {
	err := p.closeKey(ctx, key)
	if errors.Is(err, network.ErrSessionClosed) {
		select {
		case <-p.shut:
			return nil
		case <-ctx.Done():
			return ctx.Err()
		}
	}
	return err
}

// openCount reports how many handles are cached (a test hook).
func (p *storeProxy) openCount() int {
	p.mu.Lock()
	defer p.mu.Unlock()
	n := 0
	for _, e := range p.entries {
		if e.db != nil {
			n++
		}
	}
	return n
}

// liveDatabases reports how many databases this proxy opened and has not yet closed (a test hook).
func (p *storeProxy) liveDatabases() int {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.opened - p.closedN
}

// waitAll waits for every channel, or returns ctx.Err() first.
func waitAll(ctx context.Context, chans []chan struct{}) error {
	for _, c := range chans {
		if err := waitOne(ctx, c); err != nil {
			return err
		}
	}
	return nil
}

func waitOne(ctx context.Context, c chan struct{}) error {
	select {
	case <-c:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

func firstNonNil(chans ...chan struct{}) chan struct{} {
	for _, c := range chans {
		if c != nil {
			return c
		}
	}
	return nil
}

// insideDir reports whether path names an entry below dir, by spelling alone.
func insideDir(dir, path string) bool {
	rel, err := filepath.Rel(filepath.Clean(dir), path)
	if err != nil || filepath.IsAbs(rel) {
		return false
	}
	return rel != "." && rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator))
}
