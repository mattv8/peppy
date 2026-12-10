package server

import (
	"context"
	"os"
	"slices"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// serveWith starts a server for cfg until the test ends.
func serveWith(t *testing.T, cfg Config) *Server {
	t.Helper()
	srv, err := New(cfg)
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		defer close(done)
		_ = srv.Serve(ctx)
	}()
	t.Cleanup(func() {
		cancel()
		_ = srv.Close()
		<-done
	})
	return srv
}

// helloIDs lists the network ids in hello_ok.
func helloIDs(ok protocol.HelloOk) []string {
	ids := make([]string, 0, len(ok.Networks))
	for _, descriptor := range ok.Networks {
		ids = append(ids, descriptor.ID)
	}
	return ids
}

func TestNetworkListIsReadPerSession(t *testing.T) {
	rig := newRig(t)
	other := newNamedModule("other")
	var mu sync.Mutex
	list := []Network{rig.module}
	cfg := rig.config(uint32(os.Geteuid()))
	cfg.Networks = nil
	cfg.NetworkList = func() []Network {
		mu.Lock()
		defer mu.Unlock()
		return list
	}
	srv := serveWith(t, cfg)

	token := newToken(t)
	rig.writeToken(t, token)
	first := rig.dial(t)
	if ids := helloIDs(first.hello(token, nil)); !slices.Equal(ids, []string{testNetwork}) {
		t.Fatalf("first session hello_ok networks = %v", ids)
	}
	waitFor(t, "first session to be active", func() bool { return srv.activeSession() != nil })
	if !srv.EndSession() {
		t.Fatal("first session was not active")
	}
	waitFor(t, "first session to end", func() bool { return srv.activeSession() == nil })

	mu.Lock()
	list = []Network{rig.module, other}
	mu.Unlock()
	token2 := newToken(t)
	rig.writeToken(t, token2)
	second := rig.dial(t)
	if ids := helloIDs(second.hello(token2, nil)); !slices.Equal(ids, []string{testNetwork, "other"}) {
		t.Fatalf("second session hello_ok networks = %v", ids)
	}
}

func TestNetworkListDuplicateIDRefusesSession(t *testing.T) {
	rig := newRig(t)
	var opened atomic.Int32
	cfg := rig.config(uint32(os.Geteuid()))
	cfg.OpenStores = func(key []byte) (Stores, error) {
		zero(key)
		opened.Add(1)
		return Stores{Host: rig.host, Accounts: rig.accounts}, nil
	}
	cfg.NetworkList = func() []Network {
		return []Network{rig.module, newFakeModule()}
	}
	serveWith(t, cfg)

	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Hello{Token: token, StoreKey: storeKeyB64}})
	expectClosed(t, conn.conn)
	if n := opened.Load(); n != 0 {
		t.Fatalf("stores opened %d times for a refused session", n)
	}
}

func TestEndSessionEndsActiveSession(t *testing.T) {
	rig := newRig(t)
	srv := serveWith(t, rig.config(uint32(os.Geteuid())))
	if srv.EndSession() {
		t.Fatal("EndSession reported a session with none active")
	}

	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	waitFor(t, "active session", func() bool { return srv.activeSession() != nil })
	if !srv.EndSession() {
		t.Fatal("EndSession did not end the active session")
	}
	expectClosed(t, conn.conn)
	waitFor(t, "session to end", func() bool { return srv.activeSession() == nil })
	if srv.EndSession() {
		t.Fatal("EndSession reported a session after it ended")
	}
}

func TestQuietIsFalseWhileSendIsInNetwork(t *testing.T) {
	rig := newRig(t)
	srv := serveWith(t, rig.config(uint32(os.Geteuid())))
	if !srv.Quiet() {
		t.Fatal("Quiet is false with no session")
	}

	entered := make(chan struct{})
	release := make(chan struct{})
	rig.module.setHooks(nil, func(_ context.Context, req network.SendRequest) network.SendResult {
		close(entered)
		<-release
		return network.SendResult{RequestID: req.RequestID, Outcome: network.SendSent, RemoteID: "remote-1"}
	}, nil)
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Send{
		RequestID: newID(), Network: testNetwork, AccountID: "acct-1", ConversationRef: "conv-1", Text: "hello",
	}})
	select {
	case <-entered:
	case <-time.After(5 * time.Second):
		t.Fatal("send did not reach the network")
	}
	if srv.Quiet() {
		t.Fatal("Quiet is true while a send is inside a network")
	}

	close(release)
	if _, ok := conn.next().Body.(protocol.SendResult); !ok {
		t.Fatal("expected send_result after the send returned")
	}
	waitFor(t, "quiet after the send", srv.Quiet)
}
