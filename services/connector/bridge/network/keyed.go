package network

import (
	"context"
	"time"
)

// DatabaseCloseBudget bounds how long the host waits, after asking a plugin to close a database,
// for every plugin process that may still hold it to exit. Every layer of one close shares this
// single budget; callers that wait for a close size their own waits from it.
const DatabaseCloseBudget = 10 * time.Second

type closeDeadlineKey struct{}

// WithCloseDeadline returns ctx carrying an absolute teardown deadline for database closes. A closer
// caps its waits for plugin processes to exit at the earlier of its own DatabaseCloseBudget window
// and this deadline. The context's own deadline still bounds only the close request itself.
func WithCloseDeadline(ctx context.Context, deadline time.Time) context.Context {
	return context.WithValue(ctx, closeDeadlineKey{}, deadline)
}

// CloseDeadline reports the teardown deadline set by WithCloseDeadline, if any.
func CloseDeadline(ctx context.Context) (time.Time, bool) {
	deadline, ok := ctx.Value(closeDeadlineKey{}).(time.Time)
	return deadline, ok
}

// DatabaseLease names an existing database and its key. The receiver zeroizes Key.
type DatabaseLease struct {
	Path string
	Key  []byte
}

// KeyedAccountStore issues leases without retaining admission locks.
type KeyedAccountStore interface {
	LeaseAccount(ctx context.Context, network, accountID string) (DatabaseLease, error)
	LeasePending(ctx context.Context, network, loginID string) (DatabaseLease, error)
}
