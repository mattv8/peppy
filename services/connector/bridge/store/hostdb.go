package store

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"path/filepath"
	"time"

	"github.com/google/uuid"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

const hostFileName = "host.db"

const (
	// MaxHostEvents bounds unacknowledged events. Appends past it return ErrFull.
	MaxHostEvents = 10000
	// MaxHostBytes bounds the stored size of unacknowledged events.
	MaxHostBytes = 64 << 20
	// MaxSendRows bounds the send ledger. BeginSend past it returns ErrLedgerFull.
	MaxSendRows = 10000
	// MaxSendBytes bounds the stored size of the send ledger.
	MaxSendBytes = 16 << 20
	// maxSendResultBytes is reserved for every ledger row when it is begun, so FinishSend can
	// never grow the ledger past MaxSendBytes. It covers the largest encoded SendResult: a 256
	// character remote id, escaped at six bytes a character, plus the fixed fields.
	maxSendResultBytes = 1536
	sendHorizon        = 24 * time.Hour
	sendFutureSlack    = 2 * time.Minute
)

var (
	// ErrFull reports the event store bound; the caller pauses the network.
	ErrFull = errors.New("store: event store full")
	// ErrLedgerFull reports the send ledger bound.
	ErrLedgerFull = errors.New("store: send ledger full")
	// ErrSendOutsideHorizon means a v7 request cannot safely be admitted.
	ErrSendOutsideHorizon = errors.New("store: send request outside replay horizon")
	// ErrResultTooLarge reports a send result encoding past the bytes reserved for it. The row
	// stays in flight, so the next hello reports it unknown.
	ErrResultTooLarge = errors.New("store: send result exceeds its reservation")
	// ErrUnknownSend reports FinishSend for a request that BeginSend never recorded.
	ErrUnknownSend = errors.New("store: unknown send request")
	// ErrAckAhead reports an ack for a sequence that was never appended.
	ErrAckAhead = errors.New("store: ack beyond appended events")
)

// StoredEvent is an event with its sequence number.
type StoredEvent struct {
	Seq  uint64
	Body protocol.Event
}

// QuarantinedEvent is a legacy event row moved out of the pending queue during schema migration.
type QuarantinedEvent struct {
	Seq       uint64
	Network   string
	AccountID string
	Body      []byte
	Reason    string
}

// QuarantinedEvents returns all quarantined legacy event rows in sequence order.
func QuarantinedEvents(ctx context.Context, db HostDB) ([]QuarantinedEvent, error) {
	h, ok := db.(*hostDB)
	if !ok {
		return nil, errors.New("store: quarantine inspection unsupported")
	}
	rows, err := h.h.db.QueryContext(ctx, `SELECT seq, network, account_id, body, reason FROM events_quarantine ORDER BY seq`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var events []QuarantinedEvent
	for rows.Next() {
		var event QuarantinedEvent
		if err := rows.Scan(&event.Seq, &event.Network, &event.AccountID, &event.Body, &event.Reason); err != nil {
			return nil, err
		}
		events = append(events, event)
	}
	return events, rows.Err()
}

// HostDB is the host's encrypted event and send ledger.
type HostDB interface {
	AppendEvent(ctx context.Context, ev protocol.Event) (seq uint64, err error)
	Pending(ctx context.Context, after uint64, limit int) ([]StoredEvent, error)
	AckThrough(ctx context.Context, seq uint64) error
	// MaxSeq returns the highest sequence ever issued, 0 when none was.
	MaxSeq(ctx context.Context) (uint64, error)
	BeginSend(ctx context.Context, requestID, network, accountID string) (fresh bool, err error)
	PurgeAccount(ctx context.Context, network, accountID string) error
	FinishSend(ctx context.Context, requestID string, result protocol.SendResult) error
	InFlightSends(ctx context.Context) ([]string, error)
	Close() error
}

type hostDB struct {
	h *handle
}

// OpenHostDB opens (or creates) the host database in dir.
func OpenHostDB(dir string, k *Keyring) (HostDB, error) {
	if k == nil {
		return nil, errNilKeyring
	}
	if err := ensureDir(dir); err != nil {
		return nil, err
	}
	key, err := k.hostKey()
	if err != nil {
		return nil, err
	}
	defer clear(key)
	h, err := openKeyed(context.Background(), filepath.Join(dir, hostFileName), key)
	if err != nil {
		return nil, err
	}
	// One connection serializes ledger writes and avoids busy-retry races.
	h.db.SetMaxOpenConns(1)
	if err := migrateHost(context.Background(), h.db); err != nil {
		_ = h.close()
		return nil, err
	}
	return &hostDB{h: h}, nil
}

// AppendEvent stores ev durably and returns its sequence number. It returns ErrFull
// when the store already holds MaxHostEvents events or MaxHostBytes bytes.
func (d *hostDB) AppendEvent(ctx context.Context, ev protocol.Event) (uint64, error) {
	if err := ev.Validate(); err != nil {
		return 0, err
	}
	tx, err := d.h.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer tx.Rollback()

	var next, count, size int64
	if err := tx.QueryRowContext(ctx, `SELECT value FROM meta WHERE key = 'next_seq'`).Scan(&next); err != nil {
		return 0, err
	}
	if err := tx.QueryRowContext(ctx, `SELECT COUNT(*), COALESCE(SUM(LENGTH(body)), 0) FROM events`).Scan(&count, &size); err != nil {
		return 0, err
	}
	if next < 1 || next == math.MaxInt64 {
		return 0, errors.New("store: sequence exhausted")
	}
	ev.Seq = protocol.DecimalU64(next)
	body, err := json.Marshal(ev)
	if err != nil {
		return 0, err
	}
	if count >= MaxHostEvents || size+int64(len(body)) > MaxHostBytes {
		return 0, ErrFull
	}
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO events (seq, network, account_id, body) VALUES (?, ?, ?, ?)`,
		next, ev.Network, ev.AccountID, body); err != nil {
		return 0, err
	}
	if _, err := tx.ExecContext(ctx, `UPDATE meta SET value = ? WHERE key = 'next_seq'`, next+1); err != nil {
		return 0, err
	}
	if err := tx.Commit(); err != nil {
		return 0, err
	}
	return uint64(next), nil
}

// Pending returns up to limit unacknowledged events after the given sequence, in order.
func (d *hostDB) Pending(ctx context.Context, after uint64, limit int) ([]StoredEvent, error) {
	if limit < 1 || limit > MaxHostEvents {
		return nil, fmt.Errorf("store: invalid limit %d", limit)
	}
	if after > math.MaxInt64 {
		return nil, nil
	}
	rows, err := d.h.db.QueryContext(ctx,
		`SELECT seq, body FROM events WHERE seq > ? ORDER BY seq LIMIT ?`, int64(after), limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []StoredEvent
	for rows.Next() {
		var seq int64
		var body []byte
		if err := rows.Scan(&seq, &body); err != nil {
			return nil, err
		}
		var ev protocol.Event
		if err := json.Unmarshal(body, &ev); err != nil {
			return nil, fmt.Errorf("store: stored event %d: %w", seq, err)
		}
		out = append(out, StoredEvent{Seq: uint64(seq), Body: ev})
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	return out, nil
}

// AckThrough deletes events up to and including seq and records the ack marker.
// Acks are idempotent; an ack beyond the last appended event is an error.
func (d *hostDB) AckThrough(ctx context.Context, seq uint64) error {
	tx, err := d.h.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()

	var next int64
	if err := tx.QueryRowContext(ctx, `SELECT value FROM meta WHERE key = 'next_seq'`).Scan(&next); err != nil {
		return err
	}
	if seq >= uint64(next) {
		return ErrAckAhead
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM events WHERE seq <= ?`, int64(seq)); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE meta SET value = MAX(value, ?) WHERE key = 'acked_through'`, int64(seq)); err != nil {
		return err
	}
	return tx.Commit()
}

// MaxSeq returns the highest sequence ever issued. It stays put when events are acknowledged,
// and it is 0 for a store that has issued none.
func (d *hostDB) MaxSeq(ctx context.Context) (uint64, error) {
	var next int64
	if err := d.h.db.QueryRowContext(ctx, `SELECT value FROM meta WHERE key = 'next_seq'`).Scan(&next); err != nil {
		return 0, err
	}
	return uint64(next - 1), nil
}

// BeginSend durably records requestID as in flight for the account. fresh is false
// when the ID was seen before, even on a full ledger. A new ID past MaxSendRows or
// MaxSendBytes returns ErrLedgerFull and records nothing. Legacy and v7 IDs have
// separate budgets; terminal v7 rows beyond the durable cutoff are retired.
func (d *hostDB) BeginSend(ctx context.Context, requestID, network, accountID string) (bool, error) {
	if err := checkRequestID(requestID); err != nil {
		return false, err
	}
	if err := checkName("network", network); err != nil {
		return false, err
	}
	if err := checkName("account id", accountID); err != nil {
		return false, err
	}
	tx, err := d.h.db.BeginTx(ctx, nil)
	if err != nil {
		return false, err
	}
	defer tx.Rollback()

	now := time.Now().UnixMilli()
	cutoff := now - sendHorizon.Milliseconds()
	if _, err := tx.ExecContext(ctx, `UPDATE meta SET value = MAX(value, ?) WHERE key = 'send_cutoff_ms'`, cutoff); err != nil {
		return false, err
	}
	if err := tx.QueryRowContext(ctx, `SELECT value FROM meta WHERE key = 'send_cutoff_ms'`).Scan(&cutoff); err != nil {
		return false, err
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM sends WHERE state = 'finished' AND request_time_ms <= ?`, cutoff); err != nil {
		return false, err
	}
	id, _ := uuid.Parse(requestID)
	var requestTime any
	prefix := "send_legacy_"
	if id.Version() == 7 {
		ms := int64(id[0])<<40 | int64(id[1])<<32 | int64(id[2])<<24 | int64(id[3])<<16 | int64(id[4])<<8 | int64(id[5])
		if ms <= cutoff || ms > now+sendFutureSlack.Milliseconds() {
			if err := tx.Commit(); err != nil {
				return false, err
			}
			return false, ErrSendOutsideHorizon
		}
		requestTime = ms
		prefix = "send_v7_"
	}
	var seen int
	if err := tx.QueryRowContext(ctx, `SELECT COUNT(*) FROM sends WHERE request_id = ?`, requestID).Scan(&seen); err != nil {
		return false, err
	}
	if seen > 0 {
		return false, tx.Commit()
	}
	// Every row is charged its result reservation, so the size covers results not yet written.
	var count, size int64
	if err := tx.QueryRowContext(ctx, `SELECT (SELECT value FROM meta WHERE key = ?), (SELECT value FROM meta WHERE key = ?)`,
		prefix+"count", prefix+"bytes").Scan(&count, &size); err != nil {
		return false, err
	}
	rowBytes := int64(len(requestID) + len(network) + len(accountID) + maxSendResultBytes)
	if count >= MaxSendRows || size+rowBytes > MaxSendBytes {
		if err := tx.Commit(); err != nil {
			return false, err
		}
		return false, ErrLedgerFull
	}
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO sends (request_id, network, account_id, state, request_time_ms) VALUES (?, ?, ?, 'in_flight', ?)`,
		requestID, network, accountID, requestTime); err != nil {
		return false, err
	}
	if err := tx.Commit(); err != nil {
		return false, err
	}
	return true, nil
}

// PurgeAccount deletes pending events and scrubs send rows while preserving their
// request-ID fences. An interrupted send is conservatively settled as unknown.
func (d *hostDB) PurgeAccount(ctx context.Context, network, accountID string) error {
	if err := checkName("network", network); err != nil {
		return err
	}
	if err := checkName("account id", accountID); err != nil {
		return err
	}
	tx, err := d.h.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	for _, query := range []string{
		`DELETE FROM events WHERE network = ? AND account_id = ?`,
		`DELETE FROM events_quarantine WHERE network = ? AND account_id = ?`,
		`UPDATE sends SET network = '', account_id = '', state = 'finished', result = NULL WHERE network = ? AND account_id = ?`,
	} {
		if _, err := tx.ExecContext(ctx, query, network, accountID); err != nil {
			return err
		}
	}
	return tx.Commit()
}

// FinishSend records the result of an in-flight send. Repeating a finished send is a no-op.
func (d *hostDB) FinishSend(ctx context.Context, requestID string, result protocol.SendResult) error {
	if err := checkRequestID(requestID); err != nil {
		return err
	}
	if string(result.RequestID) != requestID {
		return errors.New("store: send result request mismatch")
	}
	if err := result.Validate(); err != nil {
		return err
	}
	body, err := json.Marshal(result)
	if err != nil {
		return err
	}
	if len(body) > maxSendResultBytes {
		return ErrResultTooLarge
	}
	res, err := d.h.db.ExecContext(ctx,
		`UPDATE sends SET state = 'finished', result = ? WHERE request_id = ? AND state = 'in_flight'`, body, requestID)
	if err != nil {
		return err
	}
	n, err := res.RowsAffected()
	if err != nil {
		return err
	}
	if n == 1 {
		return nil
	}
	var state string
	err = d.h.db.QueryRowContext(ctx, `SELECT state FROM sends WHERE request_id = ?`, requestID).Scan(&state)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrUnknownSend
	}
	return err
}

// InFlightSends lists requests begun but not finished, such as after a restart.
func (d *hostDB) InFlightSends(ctx context.Context) ([]string, error) {
	rows, err := d.h.db.QueryContext(ctx, `SELECT request_id FROM sends WHERE state = 'in_flight' ORDER BY request_id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var id string
		if err := rows.Scan(&id); err != nil {
			return nil, err
		}
		out = append(out, id)
	}
	return out, rows.Err()
}

func (d *hostDB) Close() error {
	return d.h.close()
}

// checkRequestID requires a canonical lowercase UUID.
func checkRequestID(requestID string) error {
	id, err := uuid.Parse(requestID)
	if err != nil || id.String() != requestID {
		return errors.New("store: invalid request id")
	}
	return nil
}
