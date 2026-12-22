package wire

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"sync"
	"sync/atomic"
	"time"
)

// Handler serves one incoming request; the returned value is the reply body (nil → {}),
// an error becomes E via CodeOf.
type Handler func(ctx context.Context, method string, body json.RawMessage) (any, error)

// Options configures a Conn. Zero values take the package defaults.
type Options struct {
	Handler        Handler
	OnWriteTimeout func()        // called once when a write misses the deadline
	MaxInFlight    int           // 0 → MaxInFlight
	WriteTimeout   time.Duration // 0 → WriteTimeout
}

var (
	errClosed      = errors.New("wire: connection closed")
	errDuplicateID = errors.New("wire: duplicate request id")
	errFlood       = errors.New("wire: peer exceeded the request limit")
	errNoEncoding  = errors.New("wire: reply could not be encoded")
)

// Conn is a bidirectional RPC endpoint. NewConn starts a reader and one writer goroutine.
//
// All frames leave through the writer, one at a time, each with its own write deadline. Frames
// wait in bounded queues: requests from Call, replies and busy replies from handlers and the
// reader, and cancels. Incoming requests beyond MaxInFlight get E{busy} at once. An incoming slot
// stays occupied until its handler has returned and its reply has been queued, even after the
// peer cancels the request, so handler goroutines never exceed MaxInFlight.
type Conn struct {
	nc           net.Conn
	handler      Handler
	onTimeout    func()
	maxInFlight  int
	writeTimeout time.Duration

	requests chan *outgoing // requests from Call
	replies  chan *outgoing // replies and busy replies
	control  chan *outgoing // cancels, best effort
	work     chan inboundWork

	timeoutOnce sync.Once

	mu         sync.Mutex
	closed     bool
	err        error
	inbound    map[string]*inboundRequest // active requests by id; a cancelled request is removed
	occupied   int                        // incoming slots: active handlers plus cancelled ones still running
	workers    int                        // reusable inbound workers
	busyQueued int                        // busy replies queued but not yet written
	outbound   map[string]chan Envelope

	done       chan struct{}
	connCtx    context.Context
	connCancel context.CancelFunc
}

// inboundRequest identifies one incoming request instance. Its pointer is the slot's token, so a
// finished handler only ever touches its own entry, even when the peer reuses the id.
type inboundRequest struct {
	cancel context.CancelFunc
}

type inboundWork struct {
	ctx  context.Context
	self *inboundRequest
	env  Envelope
}

// outgoing is one encoded frame waiting for the writer. state moves queued → writing → written,
// or queued → skipped when its Call gave up before the writer started it.
type outgoing struct {
	frame []byte
	ctx   context.Context // the request's context; nil for replies and cancels
	state atomic.Int32
	busy  bool // a busy reply, counted in busyQueued
}

// withdraw moves a queued request to skipped. It reports true when the request will not be written:
// either this call withdrew it, or the writer already skipped it. A written or writing request
// reports false, so its outcome stays unknown.
func withdraw(it *outgoing) bool {
	return it.state.CompareAndSwap(itemQueued, itemSkipped) || it.state.Load() == itemSkipped
}

const (
	itemQueued int32 = iota
	itemWriting
	itemWritten
	itemSkipped
)

// NewConn wraps nc and starts the reader and the writer.
func NewConn(nc net.Conn, opts Options) *Conn {
	c := &Conn{
		nc:           nc,
		handler:      opts.Handler,
		onTimeout:    opts.OnWriteTimeout,
		maxInFlight:  opts.MaxInFlight,
		writeTimeout: opts.WriteTimeout,
		inbound:      map[string]*inboundRequest{},
		outbound:     map[string]chan Envelope{},
		done:         make(chan struct{}),
	}
	if c.maxInFlight <= 0 {
		c.maxInFlight = MaxInFlight
	}
	if c.writeTimeout <= 0 {
		c.writeTimeout = WriteTimeout
	}
	c.requests = make(chan *outgoing, c.maxInFlight)
	c.replies = make(chan *outgoing, 2*c.maxInFlight)
	c.control = make(chan *outgoing, c.maxInFlight)
	c.work = make(chan inboundWork, c.maxInFlight)
	c.connCtx, c.connCancel = context.WithCancel(context.Background())
	go c.readLoop()
	go c.writeLoop()
	return c
}

// Call sends a request and decodes the reply into out (nil allowed). Failures before the request
// is written wrap ErrNotSent. Over the outgoing limit it returns ErrBusy. If ctx ends before the
// writer starts the request, the request is withdrawn and Call returns ErrNotSent. Once the writer
// has started it, Call returns ctx.Err() at once, the outcome is unknown, and a cancel is queued.
func (c *Conn) Call(ctx context.Context, method string, in, out any) error {
	if method == "" {
		return notSent(errors.New("wire: empty method"))
	}
	if err := ctx.Err(); err != nil {
		return notSent(err)
	}
	body, err := marshalBody(in)
	if err != nil {
		return notSent(err)
	}
	id := newID()
	frame, err := encodeFrame(Envelope{V: Version, ID: id, M: method, B: body})
	if err != nil {
		return notSent(err)
	}
	ch := make(chan Envelope, 1)
	if err := c.register(id, ch); err != nil {
		return notSent(err)
	}
	req := &outgoing{frame: frame, ctx: ctx}
	if err := c.enqueueRequest(ctx, req); err != nil {
		c.unregister(id)
		return err
	}
	select {
	case rep := <-ch:
		return decodeReply(rep, out)
	case <-ctx.Done():
		c.unregister(id)
		if withdraw(req) {
			return notSent(ctx.Err())
		}
		c.queueCancel(id)
		return ctx.Err()
	case <-c.done:
		c.unregister(id)
		if withdraw(req) {
			return notSent(c.Err())
		}
		return c.Err()
	}
}

// Done returns a channel that is closed when the connection ends.
func (c *Conn) Done() <-chan struct{} { return c.done }

// Err returns why the connection ended, or nil while it is open.
func (c *Conn) Err() error {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.err
}

// Close ends the connection. It is idempotent.
func (c *Conn) Close() error {
	c.shutdown(errClosed)
	return nil
}

func (c *Conn) readLoop() {
	for {
		e, err := ReadFrame(c.nc)
		if err != nil {
			c.shutdown(fmt.Errorf("wire: read: %w", err))
			return
		}
		if e.M != "" {
			c.handleRequest(e)
		} else {
			c.handleReply(e)
		}
	}
}

// writeLoop is the only goroutine that writes to the socket.
func (c *Conn) writeLoop() {
	for {
		var it *outgoing
		select {
		case <-c.done:
			return
		case it = <-c.requests:
		case it = <-c.replies:
		case it = <-c.control:
		}
		c.writeOne(it)
		if it.busy {
			c.mu.Lock()
			c.busyQueued--
			c.mu.Unlock()
		}
	}
}

// writeOne writes one frame with its own deadline. A request whose context has ended before the
// write starts is skipped here, whether or not its Call is still scheduled to withdraw it. Once
// the state reads writing, the frame may reach the peer, and the outcome is unknown.
func (c *Conn) writeOne(it *outgoing) {
	defer clear(it.frame)
	if it.ctx != nil && it.ctx.Err() != nil {
		withdraw(it)
		return
	}
	if !it.state.CompareAndSwap(itemQueued, itemWriting) {
		return
	}
	if err := c.nc.SetWriteDeadline(time.Now().Add(c.writeTimeout)); err != nil {
		c.shutdown(err)
		return
	}
	if _, err := c.nc.Write(it.frame); err != nil {
		var ne net.Error
		if errors.As(err, &ne) && ne.Timeout() && c.onTimeout != nil {
			c.timeoutOnce.Do(c.onTimeout)
		}
		c.shutdown(err)
		return
	}
	it.state.Store(itemWritten)
}

func (c *Conn) handleRequest(e Envelope) {
	if e.M == MCancel {
		c.cancelIncoming(e.B)
		return
	}
	c.mu.Lock()
	if c.closed {
		c.mu.Unlock()
		return
	}
	if _, dup := c.inbound[e.ID]; dup {
		c.mu.Unlock()
		c.shutdown(errDuplicateID)
		return
	}
	if c.occupied >= c.maxInFlight {
		if c.busyQueued >= c.maxInFlight {
			c.mu.Unlock()
			c.shutdown(errFlood)
			return
		}
		c.busyQueued++
		c.mu.Unlock()
		c.queueBusy(e.ID)
		return
	}
	ctx, cancel := context.WithCancel(c.connCtx)
	self := &inboundRequest{cancel: cancel}
	c.inbound[e.ID] = self
	c.occupied++
	if c.workers < c.occupied {
		c.workers++
		go c.workerLoop()
	}
	c.work <- inboundWork{ctx: ctx, self: self, env: e}
	c.mu.Unlock()
}

func (c *Conn) workerLoop() {
	for {
		select {
		case <-c.done:
			return
		default:
		}
		select {
		case <-c.done:
			return
		case w := <-c.work:
			select {
			case <-c.done:
				c.discardWork(w)
				return
			default:
			}
			c.serve(w.ctx, w.self, w.env)
		}
	}
}

func (c *Conn) discardWork(w inboundWork) {
	w.self.cancel()
	clear(w.env.B)
	c.mu.Lock()
	c.occupied--
	c.mu.Unlock()
}

// queueBusy queues the busy reply for an over-limit request. The reader never waits: the queue
// is sized so that the busy count and the reply count fit, and a full queue ends the connection.
func (c *Conn) queueBusy(id string) {
	frame, err := encodeFrame(replyEnvelope(id, nil, ErrBusy))
	if err != nil {
		c.shutdown(err)
		return
	}
	select {
	case c.replies <- &outgoing{frame: frame, busy: true}:
	default:
		c.shutdown(errFlood)
	}
}

func (c *Conn) cancelIncoming(body json.RawMessage) {
	var req struct {
		ID string `json:"id"`
	}
	if json.Unmarshal(body, &req) != nil {
		return
	}
	c.mu.Lock()
	r, ok := c.inbound[req.ID]
	delete(c.inbound, req.ID)
	c.mu.Unlock()
	if ok {
		r.cancel()
	}
}

// serve runs one handler, queues its reply unless the request was cancelled, and frees the slot
// only after that.
func (c *Conn) serve(ctx context.Context, self *inboundRequest, e Envelope) {
	res, err := c.dispatch(ctx, e)
	self.cancel()
	if c.retire(e.ID, self) {
		c.sendReply(e.ID, res, err)
	}
	c.mu.Lock()
	c.occupied--
	c.mu.Unlock()
}

func (c *Conn) dispatch(ctx context.Context, e Envelope) (any, error) {
	if c.handler == nil {
		return nil, ErrUnknownMethod
	}
	return c.handler(ctx, e.M, e.B)
}

// retire removes the request from the active set if this instance is still the active one. It
// reports whether the reply should still be sent.
func (c *Conn) retire(id string, self *inboundRequest) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.inbound[id] != self {
		return false
	}
	delete(c.inbound, id)
	return true
}

// sendReply queues the reply, waiting for queue space unless the connection ends.
func (c *Conn) sendReply(id string, res any, err error) {
	frame, encErr := encodeFrame(replyEnvelope(id, res, err))
	if encErr != nil {
		// Too large or unencodable: the peer still gets an answer.
		frame, _ = encodeFrame(replyEnvelope(id, nil, errNoEncoding))
	}
	select {
	case c.replies <- &outgoing{frame: frame}:
	case <-c.done:
	}
}

// queueCancel asks the peer to cancel request id. Cancels are best-effort: the control queue holds
// at most MaxInFlight of them, and a full queue drops the cancel without waiting. The peer then
// keeps its handler until it finishes, and the late reply is dropped on arrival. This is weaker
// than a guaranteed cancel: no delivery is promised under control-queue saturation.
func (c *Conn) queueCancel(id string) {
	frame, err := encodeFrame(cancelEnvelope(id))
	if err != nil {
		return
	}
	select {
	case c.control <- &outgoing{frame: frame}:
	default:
	}
}

// enqueueRequest puts a request on the request queue, giving up when its context ends or the
// connection does.
func (c *Conn) enqueueRequest(ctx context.Context, it *outgoing) error {
	select {
	case c.requests <- it:
		return nil
	case <-ctx.Done():
		return notSent(ctx.Err())
	case <-c.done:
		return notSent(c.Err())
	}
}

func (c *Conn) handleReply(e Envelope) {
	c.mu.Lock()
	ch, ok := c.outbound[e.Re]
	delete(c.outbound, e.Re)
	c.mu.Unlock()
	if ok {
		ch <- e // buffered and removed from the map above, so this never blocks
	}
}

func (c *Conn) register(id string, ch chan Envelope) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.closed {
		return c.err
	}
	if len(c.outbound) >= c.maxInFlight {
		return ErrBusy
	}
	c.outbound[id] = ch
	return nil
}

func (c *Conn) unregister(id string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	delete(c.outbound, id)
}

// shutdown ends the connection once: it records why, cancels every incoming context, fails every
// pending call (through done) and closes the socket.
func (c *Conn) shutdown(err error) {
	c.mu.Lock()
	if c.closed {
		c.mu.Unlock()
		return
	}
	c.closed = true
	c.err = err
	c.inbound = map[string]*inboundRequest{}
	c.outbound = map[string]chan Envelope{}
	c.mu.Unlock()
	c.connCancel()
	close(c.done)
drain:
	for {
		select {
		case w := <-c.work:
			c.discardWork(w)
		default:
			break drain
		}
	}
	_ = c.nc.Close()
}

// notSent marks a failure that happened before the request was written.
func notSent(cause error) error {
	return fmt.Errorf("%w: %w", ErrNotSent, cause)
}

// encodeFrame returns the complete frame for e, checking the envelope shape and the size limit.
func encodeFrame(e Envelope) ([]byte, error) {
	defer clear(e.B)
	var buf bytes.Buffer
	if err := WriteFrame(&buf, e); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}

func marshalBody(in any) (json.RawMessage, error) {
	if in == nil {
		return json.RawMessage("{}"), nil
	}
	return json.Marshal(in)
}

func decodeReply(rep Envelope, out any) error {
	defer clear(rep.B)
	if rep.E != nil {
		return ErrorOf(rep.E.Code, rep.E.Message)
	}
	if out == nil || len(rep.B) == 0 {
		return nil
	}
	return json.Unmarshal(rep.B, out)
}

func replyEnvelope(re string, res any, err error) Envelope {
	env := Envelope{V: Version, ID: newID(), Re: re}
	if err != nil {
		env.E = &Error{Code: CodeOf(err), Message: sanitizeMessage(err.Error(), maxErrorMessageBytes)}
		return env
	}
	if res == nil {
		env.B = json.RawMessage("{}")
		return env
	}
	body, mErr := json.Marshal(res)
	if mErr != nil {
		env.E = &Error{Code: CodeInternal, Message: sanitizeMessage(mErr.Error(), maxErrorMessageBytes)}
		return env
	}
	env.B = body
	return env
}

// cancelEnvelope asks the peer to cancel request id. Ids are validated UUIDs, so %q is safe JSON.
func cancelEnvelope(id string) Envelope {
	return Envelope{V: Version, ID: newID(), M: MCancel, B: json.RawMessage(fmt.Sprintf(`{"id":%q}`, id))}
}

// newID returns a random UUID version 4. crypto/rand does not fail on supported platforms.
func newID() string {
	var b [16]byte
	_, _ = rand.Read(b[:])
	b[6] = (b[6] & 0x0f) | 0x40
	b[8] = (b[8] & 0x3f) | 0x80
	return fmt.Sprintf("%x-%x-%x-%x-%x", b[0:4], b[4:6], b[6:8], b[8:10], b[10:])
}
