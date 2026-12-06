//go:build linux

package integration

import (
	"crypto/rand"
	"encoding/base64"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// worker is the test client of the bridge socket. A reader goroutine moves frames to inbox in
// arrival order; the test goroutine takes them with next, await and gather. Frames that do not
// match stay in pending, in order, for a later wait.
type worker struct {
	t       *testing.T
	conn    *net.UnixConn
	inbox   chan protocol.Frame
	pending []protocol.Frame
	closed  bool
	hello   protocol.HelloOk
}

// framed is a received frame with its body decoded as T.
type framed[T protocol.Body] struct {
	frame protocol.Frame
	body  T
}

// connect writes a fresh boot token, dials the socket, sends hello with acked as the worker's
// ackedThrough, and returns the connection once hello_ok has arrived.
func (b *bridge) connect(acked *protocol.DecimalU64) *worker {
	b.t.Helper()
	token := newBootToken(b.t)
	writeBootToken(b.t, b.tokenDir, token)
	conn, err := net.DialUnix("unix", nil, &net.UnixAddr{Name: b.socket, Net: "unix"})
	if err != nil {
		b.t.Fatal(err)
	}
	w := &worker{t: b.t, conn: conn, inbox: make(chan protocol.Frame, 1024)}
	b.t.Cleanup(w.close)
	w.write(protocol.Frame{ID: newID(), Body: protocol.Hello{
		Token:        token,
		StoreKey:     base64.StdEncoding.EncodeToString(b.key),
		AckedThrough: acked,
	}})
	_ = conn.SetReadDeadline(time.Now().Add(awaitTimeout))
	first, err := protocol.ReadFrame(conn)
	if err != nil {
		b.t.Fatalf("read hello_ok: %v", err)
	}
	ok, isOK := first.Body.(protocol.HelloOk)
	if !isOK {
		b.t.Fatalf("expected hello_ok, got %T", first.Body)
	}
	_ = conn.SetReadDeadline(time.Time{})
	w.hello = ok
	b.workers = append(b.workers, w)
	go w.readLoop()
	return w
}

func (w *worker) readLoop() {
	defer close(w.inbox)
	for {
		frame, err := protocol.ReadFrame(w.conn)
		if err != nil {
			return
		}
		w.inbox <- frame
	}
}

// waitClosed reads until the server closes the connection, and fails after timeout. Frames that
// arrive meanwhile are dropped.
func (w *worker) waitClosed(timeout time.Duration) {
	w.t.Helper()
	deadline := time.Now().Add(timeout)
	for !w.closed {
		if _, ok := next[protocol.Body](w, deadline, nil); !ok && !w.closed {
			w.t.Fatalf("the connection stayed open for %s", timeout)
		}
	}
}

// close ends the connection. It is safe to call more than once.
func (w *worker) close() {
	_ = w.conn.Close()
}

func (w *worker) write(frame protocol.Frame) {
	w.t.Helper()
	_ = w.conn.SetWriteDeadline(time.Now().Add(5 * time.Second))
	if err := protocol.WriteFrame(w.conn, frame); err != nil {
		w.t.Fatalf("write %T: %v", frame.Body, err)
	}
}

// send writes a request and returns its frame id, for matching the reply.
func (w *worker) send(body protocol.Body) protocol.WireUUID {
	w.t.Helper()
	id := newID()
	w.write(protocol.Frame{ID: id, Body: body})
	return id
}

// reply writes a frame that answers or acknowledges the frame to.
func (w *worker) reply(to protocol.WireUUID, body protocol.Body) {
	w.t.Helper()
	w.write(protocol.Frame{ID: newID(), ReplyTo: &to, Body: body})
}

// next returns the first frame of type T that match accepts (nil accepts all), or false at the
// deadline or when the connection has closed. Frames it passes over stay queued.
func next[T protocol.Body](w *worker, deadline time.Time, match func(framed[T]) bool) (framed[T], bool) {
	for i, frame := range w.pending {
		if got, ok := as(frame, match); ok {
			w.pending = slices.Delete(w.pending, i, i+1)
			return got, true
		}
	}
	for !w.closed {
		remaining := time.Until(deadline)
		if remaining <= 0 {
			break
		}
		timer := time.NewTimer(remaining)
		select {
		case frame, ok := <-w.inbox:
			timer.Stop()
			if !ok {
				w.closed = true
				return framed[T]{}, false
			}
			if got, ok := as(frame, match); ok {
				return got, true
			}
			w.pending = append(w.pending, frame)
		case <-timer.C:
			return framed[T]{}, false
		}
	}
	return framed[T]{}, false
}

func as[T protocol.Body](frame protocol.Frame, match func(framed[T]) bool) (framed[T], bool) {
	body, ok := frame.Body.(T)
	if !ok {
		return framed[T]{}, false
	}
	got := framed[T]{frame: frame, body: body}
	if match != nil && !match(got) {
		return framed[T]{}, false
	}
	return got, true
}

// await returns the next matching frame of type T and fails the test after awaitTimeout.
func await[T protocol.Body](w *worker, match func(framed[T]) bool) framed[T] {
	w.t.Helper()
	got, ok := next(w, time.Now().Add(awaitTimeout), match)
	if !ok {
		w.t.Fatalf("timed out or the connection closed waiting for %s", typeName[T]())
	}
	return got
}

// gather returns every matching frame of type T that arrives within quiet.
func gather[T protocol.Body](w *worker, quiet time.Duration, match func(framed[T]) bool) []framed[T] {
	deadline := time.Now().Add(quiet)
	var out []framed[T]
	for {
		got, ok := next(w, deadline, match)
		if !ok {
			return out
		}
		out = append(out, got)
	}
}

func typeName[T any]() string {
	return reflect.TypeOf((*T)(nil)).Elem().String()
}

// forLogin matches login_step frames of one login.
func forLogin(loginID protocol.WireUUID) func(framed[protocol.LoginStepFrame]) bool {
	return func(f framed[protocol.LoginStepFrame]) bool { return f.body.LoginID == loginID }
}

// forAccount matches account_state frames for one account.
func forAccount(accountID string) func(framed[protocol.AccountState]) bool {
	return func(f framed[protocol.AccountState]) bool { return f.body.AccountID == accountID }
}

// replyTo matches a frame that answers the request id.
func replyTo[T protocol.Body](id protocol.WireUUID) func(framed[T]) bool {
	return func(f framed[T]) bool { return f.frame.ReplyTo != nil && *f.frame.ReplyTo == id }
}

// newID returns a fresh wire UUID.
func newID() protocol.WireUUID {
	return protocol.NewWireUUID(uuid.New())
}

// newBootToken returns a fresh single-use token: base64 of 32 random bytes.
func newBootToken(t *testing.T) string {
	t.Helper()
	raw := make([]byte, 32)
	if _, err := rand.Read(raw); err != nil {
		t.Fatal(err)
	}
	return base64.StdEncoding.EncodeToString(raw)
}

// writeBootToken creates the boot token the way the worker does: exclusive, mode 0440, after
// removing any leftover file.
func writeBootToken(t *testing.T, dir, token string) {
	t.Helper()
	path := filepath.Join(dir, bootTokenName)
	if err := os.Remove(path); err != nil && !os.IsNotExist(err) {
		t.Fatal(err)
	}
	file, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o440)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := file.WriteString(token); err != nil {
		t.Fatal(err)
	}
	if err := file.Close(); err != nil {
		t.Fatal(err)
	}
}

// loginFake signs in through the fake's QR flow, checks the steps and the connected state, and
// returns the account id the network reported.
func loginFake(t *testing.T, w *worker) string {
	t.Helper()
	loginID := newID()
	w.send(protocol.LoginStart{LoginID: loginID, Network: fakeNetwork, Flow: fakeQRFlow})
	first := await[protocol.LoginStepFrame](w, forLogin(loginID))
	if _, ok := first.body.Step.(protocol.DisplayQR); !ok || first.body.StepSeq != 1 {
		t.Fatalf("first login step is %T at seq %d; want display_qr at seq 1", first.body.Step, first.body.StepSeq)
	}
	w.send(protocol.LoginInput{LoginID: loginID, Fields: map[string]string{"confirm": "yes"}})
	last := await[protocol.LoginStepFrame](w, forLogin(loginID))
	complete, ok := last.body.Step.(protocol.Complete)
	if !ok || last.body.StepSeq != 2 {
		t.Fatalf("second login step is %T at seq %d; want complete at seq 2", last.body.Step, last.body.StepSeq)
	}
	accountID := fmt.Sprintf("%s-%s", fakeNetwork, loginID)
	if complete.AccountID != accountID {
		t.Fatalf("complete names account %q, want %q", complete.AccountID, accountID)
	}
	state := await[protocol.AccountState](w, forAccount(accountID))
	if state.body.State != "connected" {
		t.Fatalf("account state %q after login, want connected", state.body.State)
	}
	return accountID
}

// sendText sends one message and returns its send_result.
func sendText(t *testing.T, w *worker, account, conversation, text string) protocol.SendResult {
	t.Helper()
	frameID := w.send(protocol.Send{
		RequestID:       newID(),
		Network:         fakeNetwork,
		AccountID:       account,
		ConversationRef: conversation,
		Text:            text,
	})
	result := await(w, replyTo[protocol.SendResult](frameID))
	return result.body
}
