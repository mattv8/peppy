package sdk

import (
	"context"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/wire"
)

// link is what a session's proxies share: the host connection and the session context. Once the
// session context is done, the proxies make no more calls.
type link struct {
	conn *wire.Conn
	ctx  context.Context
}

// live reports network.ErrSessionClosed once the session has ended.
func (l link) live() error {
	if l.ctx.Err() != nil {
		return network.ErrSessionClosed
	}
	return nil
}

// session is one start..stop lifetime. ending is guarded by server.mu.
type session struct {
	link
	cancel context.CancelFunc
	sink   *sinkProxy
	store  *storeProxy
	ending bool
}

func newSession(ctx context.Context, cancel context.CancelFunc, conn *wire.Conn, accountsDir string) *session {
	l := link{conn: conn, ctx: ctx}
	return &session{
		link:   l,
		cancel: cancel,
		sink:   &sinkProxy{link: l},
		store:  newStoreProxy(l, accountsDir),
	}
}

// close releases the session's handles and then cancels its context.
func (s *session) close() {
	s.store.closeAll()
	s.cancel()
}

// sinkProxy forwards the network's events to the host and waits for each ack.
type sinkProxy struct {
	link
}

var _ network.EventSink = (*sinkProxy)(nil)

func (p *sinkProxy) LoginStep(ctx context.Context, loginID string, step network.LoginStep) error {
	if err := p.live(); err != nil {
		return err
	}
	body, err := wire.LoginStepToWire(step)
	if err != nil {
		return err
	}
	return p.conn.Call(ctx, wire.MSinkLoginStep, wire.LoginStepNotice{LoginID: loginID, Step: body}, nil)
}

func (p *sinkProxy) AccountState(ctx context.Context, state network.AccountState) error {
	if err := p.live(); err != nil {
		return err
	}
	return p.conn.Call(ctx, wire.MSinkAccountState, wire.AccountStateToWire(state), nil)
}

func (p *sinkProxy) Event(ctx context.Context, ev network.Event) error {
	if err := p.live(); err != nil {
		return err
	}
	return p.conn.Call(ctx, wire.MSinkEvent, wire.EventToWire(ev), nil)
}

// mediaSink streams one fetch_media object to the host, in chunks of at most wire.MaxChunk.
type mediaSink struct {
	link
	fetchID string
}

var _ network.MediaSink = (*mediaSink)(nil)

// WriteChunk sends data in order, waiting for each chunk's ack before the next. Empty data sends
// nothing.
func (m *mediaSink) WriteChunk(ctx context.Context, data []byte) error {
	for len(data) > 0 {
		if err := m.live(); err != nil {
			return err
		}
		n := min(len(data), wire.MaxChunk)
		chunk := wire.MediaChunk{Call: m.fetchID, Data: data[:n]}
		if err := m.conn.Call(ctx, wire.MMediaChunk, chunk, nil); err != nil {
			return err
		}
		data = data[n:]
	}
	return nil
}
