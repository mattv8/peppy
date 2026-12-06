package remote

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/wire"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// serve returns the handler for the requests that process c sends to the host. Plugins are
// untrusted: a request is refused unless admit allows it, and every body is decoded and validated
// before it reaches the session.
func (n *Network) serve(c *process) wire.Handler {
	return func(ctx context.Context, method string, body json.RawMessage) (any, error) {
		if !isHostMethod(method) {
			return nil, wire.ErrUnknownMethod
		}
		sess, scoped := n.admit(c, method)
		if sess == nil {
			return nil, network.ErrSessionClosed
		}
		if scoped {
			// During stop, only the pending databases of logins the session left open may be deleted.
			req, err := decode[wire.DeletePendingRequest](body)
			if err != nil {
				return nil, err
			}
			if !n.stoppingHasLogin(c, req.LoginID) {
				return nil, network.ErrSessionClosed
			}
		}
		return n.dispatch(ctx, c, sess, method, body)
	}
}

// isHostMethod reports whether method is a plugin-to-host request (§8).
func isHostMethod(method string) bool {
	switch method {
	case wire.MSinkLoginStep, wire.MSinkAccountState, wire.MSinkEvent, wire.MMediaChunk,
		wire.MStoreLeaseAccount, wire.MStoreLeasePending, wire.MStorePromotePending,
		wire.MStoreDeleteAccount, wire.MStoreDeletePending:
		return true
	default:
		return false
	}
}

func (n *Network) dispatch(ctx context.Context, c *process, sess *session, method string, body json.RawMessage) (any, error) {
	switch method {
	case wire.MSinkLoginStep:
		return nil, n.loginStep(ctx, c, sess, body)
	case wire.MSinkAccountState:
		return nil, n.accountState(ctx, sess, body)
	case wire.MSinkEvent:
		return nil, n.event(ctx, sess, body)
	case wire.MMediaChunk:
		return nil, n.mediaChunk(c, body)
	case wire.MStoreLeaseAccount:
		return n.leaseAccount(ctx, sess, body)
	case wire.MStoreLeasePending:
		return n.leasePending(ctx, sess, body)
	case wire.MStorePromotePending:
		return nil, n.promotePending(ctx, sess, body)
	case wire.MStoreDeleteAccount:
		return nil, n.deleteAccount(ctx, sess, body)
	case wire.MStoreDeletePending:
		return nil, n.deletePending(ctx, sess, body)
	default:
		return nil, wire.ErrUnknownMethod
	}
}

// loginStep delivers a login step. A terminal step finishes its login only after the sink accepts
// it, so a rejected terminal step leaves the login open for the exit notice.
func (n *Network) loginStep(ctx context.Context, c *process, sess *session, body json.RawMessage) error {
	notice, err := decode[wire.LoginStepNotice](body)
	if err != nil {
		return err
	}
	step, err := wire.LoginStepFromWire(notice.Step)
	if err != nil {
		return err
	}
	if !isTerminal(step) {
		return sess.sink.LoginStep(ctx, notice.LoginID, step)
	}
	tracked, ok := n.beginTerminal(c, notice.LoginID)
	if !ok {
		return invalid(errors.New("login already finished"))
	}
	deliveryErr := sess.sink.LoginStep(ctx, notice.LoginID, step)
	n.endTerminal(c, sess.sink, notice.LoginID, tracked, deliveryErr)
	return deliveryErr
}

func (n *Network) accountState(ctx context.Context, sess *session, body json.RawMessage) error {
	var raw protocol.AccountState
	if err := json.Unmarshal(body, &raw); err != nil {
		return invalid(err)
	}
	state, err := wire.AccountStateFromWire(raw)
	if err != nil {
		return err
	}
	if err := n.checkNetwork(state.Network); err != nil {
		return err
	}
	return sess.sink.AccountState(ctx, state)
}

func (n *Network) event(ctx context.Context, sess *session, body json.RawMessage) error {
	var raw protocol.Event
	if err := json.Unmarshal(body, &raw); err != nil {
		return invalid(err)
	}
	ev, err := wire.EventFromWire(raw)
	if err != nil {
		return err
	}
	if err := n.checkNetwork(ev.Network); err != nil {
		return err
	}
	return sess.sink.Event(ctx, ev)
}

// mediaChunk writes one chunk of an open fetch that process c issued. Writes never overlap, the
// sink's context is the operation's, the total stays within the requested size, and the first
// rejected chunk is latched: every later chunk and FetchMedia return that same error. A chunk that
// fails validation after its fetch is known is latched too.
func (n *Network) mediaChunk(c *process, body json.RawMessage) error {
	var head struct {
		Call string `json:"call"`
	}
	if err := json.Unmarshal(body, &head); err != nil {
		return invalid(err)
	}
	f, ok := n.acquireFetch(c, head.Call)
	if !ok {
		return invalid(errors.New("media chunk for no open fetch"))
	}
	defer func() { <-f.gate }()
	n.mu.Lock()
	latched := f.err
	n.mu.Unlock()
	if latched != nil {
		return latched
	}
	chunk, err := decode[wire.MediaChunk](body)
	if err != nil {
		n.latch(f, err)
		return err
	}
	size := uint64(len(chunk.Data))
	if size == 0 {
		err := invalid(errors.New("empty media chunk"))
		n.latch(f, err)
		return err
	}
	if size > f.max-f.offset {
		n.latch(f, network.ErrMediaTooLarge)
		return network.ErrMediaTooLarge
	}
	if err := f.sink.WriteChunk(f.opCtx, chunk.Data); err != nil {
		n.latch(f, err)
		return err
	}
	f.offset += size
	f.idle.Reset(n.deadlines.fetchIdle)
	return nil
}

// acquireFetch returns the open fetch for id, issued by process c, holding its write gate. A chunk
// that finds the gate taken is an overlapping write: it is refused and latched.
//
// The gate excludes overlapping writes only. A second chunk sent between one chunk's unlock and the
// plugin's reading of its ack is not excluded here: the host accepts the next chunk as soon as the
// gate is free. The SDK waits for each ack, so a compliant plugin never relies on that gap.
func (n *Network) acquireFetch(c *process, id string) (*fetch, bool) {
	n.mu.Lock()
	f := n.fetches[id]
	ok := f != nil && f.proc == c && !f.expired
	n.mu.Unlock()
	if !ok {
		return nil, false
	}
	select {
	case f.gate <- struct{}{}:
	default:
		n.latch(f, invalid(errors.New("media chunk before the previous ack")))
		return nil, false
	}
	n.mu.Lock()
	open := n.fetches[id] == f && !f.expired
	n.mu.Unlock()
	if !open {
		<-f.gate
		return nil, false
	}
	return f, true
}

// latch records the first error of a fetch. Later errors do not replace it.
func (n *Network) latch(f *fetch, err error) {
	n.mu.Lock()
	defer n.mu.Unlock()
	if f.err == nil {
		f.err = err
	}
}

func (n *Network) leaseAccount(ctx context.Context, sess *session, body json.RawMessage) (any, error) {
	req, err := decode[wire.LeaseAccountRequest](body)
	if err != nil {
		return nil, err
	}
	keyed, err := n.keyedStore(sess, req.Network)
	if err != nil {
		return nil, err
	}
	lease, err := keyed.LeaseAccount(ctx, req.Network, req.AccountID)
	return leaseReply(lease, err)
}

func (n *Network) leasePending(ctx context.Context, sess *session, body json.RawMessage) (any, error) {
	req, err := decode[wire.LeasePendingRequest](body)
	if err != nil {
		return nil, err
	}
	keyed, err := n.keyedStore(sess, req.Network)
	if err != nil {
		return nil, err
	}
	lease, err := keyed.LeasePending(ctx, req.Network, req.LoginID)
	return leaseReply(lease, err)
}

func (n *Network) promotePending(ctx context.Context, sess *session, body json.RawMessage) error {
	req, err := decode[wire.PromotePendingRequest](body)
	if err != nil {
		return err
	}
	if err := n.checkNetwork(req.Network); err != nil {
		return err
	}
	return sess.store.PromotePending(ctx, req.Network, req.LoginID, req.AccountID)
}

func (n *Network) deleteAccount(ctx context.Context, sess *session, body json.RawMessage) error {
	req, err := decode[wire.DeleteAccountRequest](body)
	if err != nil {
		return err
	}
	if err := n.checkNetwork(req.Network); err != nil {
		return err
	}
	return sess.store.DeleteAccount(ctx, req.Network, req.AccountID)
}

func (n *Network) deletePending(ctx context.Context, sess *session, body json.RawMessage) error {
	req, err := decode[wire.DeletePendingRequest](body)
	if err != nil {
		return err
	}
	if err := n.checkNetwork(req.Network); err != nil {
		return err
	}
	return sess.store.DeletePending(ctx, req.Network, req.LoginID)
}

// keyedStore returns the session store's leases for networkID. A store without leases refuses the
// request, because the plugin would then hold a key the host does not manage.
func (n *Network) keyedStore(sess *session, networkID string) (network.KeyedAccountStore, error) {
	if err := n.checkNetwork(networkID); err != nil {
		return nil, err
	}
	keyed, ok := sess.store.(network.KeyedAccountStore)
	if !ok {
		return nil, network.ErrHeldByPlugin
	}
	return keyed, nil
}

// checkNetwork refuses a request that names another network than this adapter serves.
func (n *Network) checkNetwork(networkID string) error {
	if networkID != n.opts.NetworkID {
		return network.ErrWrongNetwork
	}
	return nil
}

// leaseReply encodes a lease for the plugin and then zeroizes the key, which the receiver owns.
func leaseReply(lease network.DatabaseLease, err error) (any, error) {
	if err != nil {
		return nil, err
	}
	defer func() { clear(lease.Key) }()
	reply := wire.LeaseReply{Path: lease.Path, Key: lease.Key}
	if err := reply.Validate(); err != nil {
		return nil, err
	}
	body, err := json.Marshal(reply)
	if err != nil {
		return nil, err
	}
	return json.RawMessage(body), nil
}

// isTerminal reports whether a login step ends the sign-in.
func isTerminal(step network.LoginStep) bool {
	switch step.(type) {
	case network.Complete, network.Failed, network.Cancelled:
		return true
	default:
		return false
	}
}

// decode unmarshals one plugin body and validates it. Every failure wraps network.ErrInvalid.
func decode[T interface{ Validate() error }](body json.RawMessage) (T, error) {
	var value T
	if err := json.Unmarshal(body, &value); err != nil {
		return value, invalid(err)
	}
	return value, value.Validate()
}

// invalid wraps a rejected plugin value so that errors.Is(err, network.ErrInvalid) holds.
func invalid(err error) error {
	return fmt.Errorf("%w: %w", network.ErrInvalid, err)
}
