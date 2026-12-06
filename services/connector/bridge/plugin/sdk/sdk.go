// Package sdk is the Go SDK that a network plugin program links. Serve runs a network.Network as a
// bridge plugin process: it serves wire API v1 (package wire) over fd 3 and returns when the host
// closes the connection.
//
// The contract:
//   - One process serves one worker session. The host launches a fresh process after each session
//     and never reuses one, so no key or open database outlives its session.
//   - The host sends init (the descriptor check), then start, then login, send, media and logout
//     calls, then stop. stop runs Network.Stop, then closes every handle and zeroizes its key.
//   - Account databases are reached only through the store. The host creates each file, leases its
//     path and key, and the SDK opens the existing file. A plugin never creates database files itself.
//   - Keys are zeroized when their handle closes: on store_close, on promote and delete, on stop, and
//     when the connection ends. store_close, promote and delete wait for a close already running for
//     the handle, and for a local open already running (a database being opened, not a lease RPC),
//     before they acknowledge. A lease still waiting on the host is fenced: its opener keeps nothing
//     and returns network.ErrAccountFenced.
//   - Limit: the SDK is the plugin's own code, so a plugin that lies about an acknowledgement is not
//     stopped by the protocol. The host's guarantee for a destructive step comes from ending the
//     process (SIGTERM, then SIGKILL) and waiting for it to exit, not from the ack.
//   - Schema compatibility (spec §6): a plugin version must run on account databases written by any
//     later version of the same major. A rollback can follow a schema upgrade, so a change to the
//     stored schema must stay readable by the previous version of that major.
//
// Runtime limits for plugin authors. A plugin is one process, linked against glibc. The bridge's
// seccomp filter lets a plugin signal only its own pid and process group, so child processes cannot
// be signalled one at a time and cannot signal themselves. A Go child process also loses async
// preemption. setsid and setpgid are denied. musl-linked programs use tkill for raise and
// pthread_kill, which is denied, so build against glibc.
package sdk

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"sync"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/wire"
)

const (
	hostFD      = 3
	stopTimeout = 5 * time.Second
)

// Serve runs n as a plugin process over fd 3; it returns when the host closes the connection.
func Serve(n network.Network) error {
	if err := harden(); err != nil {
		return fmt.Errorf("sdk: harden process: %w", err)
	}
	f := os.NewFile(hostFD, "peppy-host")
	conn, err := net.FileConn(f)
	_ = f.Close()
	if err != nil {
		return fmt.Errorf("sdk: host connection: %w", err)
	}
	return ServeConn(context.Background(), conn, n)
}

// ServeConn is Serve over c, for tests and embedding. It returns nil when the peer closes the
// connection, and ctx.Err() when ctx ends first (the connection is then closed).
func ServeConn(ctx context.Context, c net.Conn, n network.Network) error {
	return newServer(ctx, n).run(c)
}

// server is the plugin side of one connection. mu guards the fields below it; it is never held
// across a wire Call or a network call.
type server struct {
	n     network.Network
	ctx   context.Context
	ready chan struct{} // closed once conn is set; handlers wait for it
	conn  *wire.Conn

	mu          sync.Mutex
	initialised bool
	accountsDir string
	sess        *session
}

func newServer(ctx context.Context, n network.Network) *server {
	return &server{n: n, ctx: ctx, ready: make(chan struct{})}
}

// run serves the host on c until the connection ends or the server context ends.
func (s *server) run(c net.Conn) error {
	conn := wire.NewConn(c, wire.Options{Handler: s.handle})
	s.conn = conn
	close(s.ready)

	select {
	case <-conn.Done():
	case <-s.ctx.Done():
		_ = conn.Close()
	}
	<-conn.Done()

	stopCtx, cancel := context.WithTimeout(context.Background(), stopTimeout)
	defer cancel()
	_ = s.stopSession(stopCtx)

	if err := s.ctx.Err(); err != nil {
		return err
	}
	err := conn.Err()
	if errors.Is(err, io.EOF) || errors.Is(err, net.ErrClosed) {
		return nil
	}
	return err
}

// handle serves one host request. Every method except init needs an initialised server.
func (s *server) handle(ctx context.Context, method string, body json.RawMessage) (any, error) {
	<-s.ready
	if method == wire.MInit {
		return s.init(body)
	}
	if !s.isInitialised() {
		return nil, invalid("not initialised")
	}
	switch method {
	case wire.MStart:
		return nil, s.start(ctx)
	case wire.MLoginStart:
		return nil, s.loginStart(ctx, body)
	case wire.MLoginInput:
		return nil, s.loginInput(ctx, body)
	case wire.MLoginCancel:
		return nil, s.loginCancel(ctx, body)
	case wire.MSend:
		return s.send(ctx, body)
	case wire.MFetchMedia:
		return nil, s.fetchMedia(ctx, body)
	case wire.MLogout:
		return nil, s.logout(ctx, body)
	case wire.MPause:
		return nil, s.setPaused(ctx, true)
	case wire.MResume:
		return nil, s.setPaused(ctx, false)
	case wire.MStop:
		return nil, s.stopSession(ctx)
	case wire.MStoreClose:
		return nil, s.storeClose(ctx, body)
	default:
		return nil, wire.ErrUnknownMethod
	}
}

func (s *server) init(body json.RawMessage) (any, error) {
	if s.isInitialised() {
		return nil, invalid("already initialised")
	}
	var req wire.InitRequest
	if err := decodeBody(body, &req); err != nil {
		return nil, err
	}
	if err := req.Validate(); err != nil {
		return nil, err
	}
	desc := s.n.Descriptor()
	if desc.ID != req.Network {
		return nil, fmt.Errorf("sdk: network %q is not %q: %w", desc.ID, req.Network, network.ErrWrongNetwork)
	}

	s.mu.Lock()
	defer s.mu.Unlock()
	if s.initialised {
		return nil, invalid("already initialised")
	}
	s.initialised = true
	s.accountsDir = req.AccountsDir
	return wire.InitReply{API: wire.Version, Descriptor: wire.DescriptorToWire(desc)}, nil
}

// start opens a session and runs Network.Start on it. The start request's context is watched
// while Start runs: if the host gives up, the session is cancelled too.
func (s *server) start(ctx context.Context) error {
	sess, err := s.openSession()
	if err != nil {
		return err
	}
	stop := context.AfterFunc(ctx, sess.cancel)
	err = s.n.Start(sess.ctx, sess.sink, sess.store)
	fired := !stop()
	if fired {
		err = ctx.Err()
	}
	if err != nil {
		sess.close()
		s.dropSession(sess)
		return err
	}
	return nil
}

// openSession creates the session for a start and marks it active.
func (s *server) openSession() (*session, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.sess != nil {
		return nil, invalid("session already started")
	}
	ctx, cancel := context.WithCancel(s.ctx)
	sess := newSession(ctx, cancel, s.conn, s.accountsDir)
	s.sess = sess
	return sess, nil
}

// stopSession ends the active session: Network.Stop, then close every handle and cancel the
// session context. Without a session, or while one is already ending, it does nothing.
func (s *server) stopSession(ctx context.Context) error {
	s.mu.Lock()
	sess := s.sess
	if sess == nil || sess.ending {
		s.mu.Unlock()
		return nil
	}
	sess.ending = true
	s.mu.Unlock()

	err := s.n.Stop(ctx)
	sess.close()
	s.dropSession(sess)
	return err
}

// dropSession clears the active session if it is still sess.
func (s *server) dropSession(sess *session) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.sess == sess {
		s.sess = nil
	}
}

// active returns the session that accepts network calls, or ErrSessionClosed.
func (s *server) active() (*session, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.sess == nil || s.sess.ending {
		return nil, network.ErrSessionClosed
	}
	return s.sess, nil
}

// current returns the session, ending or not, or nil.
func (s *server) current() *session {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.sess
}

// openHandles counts the open store handles of the current session (a test hook).
func (s *server) openHandles() int {
	sess := s.current()
	if sess == nil {
		return 0
	}
	return sess.store.openCount()
}

func (s *server) isInitialised() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.initialised
}

func (s *server) loginStart(ctx context.Context, body json.RawMessage) error {
	var req wire.LoginStartRequest
	if err := decodeBody(body, &req); err != nil {
		return err
	}
	if err := req.Validate(); err != nil {
		return err
	}
	if _, err := s.active(); err != nil {
		return err
	}
	return s.n.LoginStart(ctx, req.LoginID, req.Flow)
}

func (s *server) loginInput(ctx context.Context, body json.RawMessage) error {
	var req wire.LoginInputRequest
	if err := decodeBody(body, &req); err != nil {
		return err
	}
	if err := req.Validate(); err != nil {
		return err
	}
	if _, err := s.active(); err != nil {
		return err
	}
	return s.n.LoginInput(ctx, req.LoginID, req.Fields)
}

func (s *server) loginCancel(ctx context.Context, body json.RawMessage) error {
	var req wire.LoginCancelRequest
	if err := decodeBody(body, &req); err != nil {
		return err
	}
	if err := req.Validate(); err != nil {
		return err
	}
	if _, err := s.active(); err != nil {
		return err
	}
	return s.n.LoginCancel(ctx, req.LoginID)
}

// send converts and validates the request before the network sees it.
func (s *server) send(ctx context.Context, body json.RawMessage) (any, error) {
	var wireReq wire.SendRequest
	if err := decodeBody(body, &wireReq); err != nil {
		return nil, err
	}
	req, err := wire.SendRequestFromWire(wireReq)
	if err != nil {
		return nil, err
	}
	if _, err := s.active(); err != nil {
		return nil, err
	}
	return wire.SendResultToWire(s.n.Send(ctx, req)), nil
}

// fetchMedia streams one object; its chunks reach the host as media_chunk calls keyed by FetchID.
func (s *server) fetchMedia(ctx context.Context, body json.RawMessage) error {
	var wireReq wire.FetchMediaRequest
	if err := decodeBody(body, &wireReq); err != nil {
		return err
	}
	req, err := wire.MediaRequestFromWire(wireReq)
	if err != nil {
		return err
	}
	sess, err := s.active()
	if err != nil {
		return err
	}
	media := &mediaSink{link: sess.link, fetchID: req.FetchID}
	return s.n.FetchMedia(ctx, req, media)
}

func (s *server) logout(ctx context.Context, body json.RawMessage) error {
	var req wire.LogoutRequest
	if err := decodeBody(body, &req); err != nil {
		return err
	}
	if err := req.Validate(); err != nil {
		return err
	}
	if _, err := s.active(); err != nil {
		return err
	}
	return s.n.Logout(ctx, req.AccountID)
}

func (s *server) setPaused(ctx context.Context, paused bool) error {
	if _, err := s.active(); err != nil {
		return err
	}
	if paused {
		return s.n.Pause(ctx)
	}
	return s.n.Resume(ctx)
}

// storeClose closes the handle the host names. It is idempotent.
func (s *server) storeClose(ctx context.Context, body json.RawMessage) error {
	var req wire.StoreCloseRequest
	if err := decodeBody(body, &req); err != nil {
		return err
	}
	if err := req.Validate(); err != nil {
		return err
	}
	sess := s.current()
	if sess == nil {
		return nil
	}
	return sess.store.closeHandle(ctx, handleKey{kind: req.Kind, network: req.Network, id: req.ID})
}

// decodeBody decodes one request body. A malformed body wraps network.ErrInvalid.
func decodeBody(body json.RawMessage, v any) error {
	if err := json.Unmarshal(body, v); err != nil {
		return fmt.Errorf("sdk: request body: %w: %w", network.ErrInvalid, err)
	}
	return nil
}

// invalid reports a request the plugin refuses for the given reason.
func invalid(reason string) error {
	return fmt.Errorf("sdk: %s: %w", reason, network.ErrInvalid)
}
