package server

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

type gatedEventHost struct {
	*fakeHost
	entered chan struct{}
	unblock chan struct{}
}

func (h *gatedEventHost) AppendEvent(ctx context.Context, event protocol.Event) (uint64, error) {
	close(h.entered)
	<-h.unblock
	return h.fakeHost.AppendEvent(ctx, event)
}

func TestLogoutDrainsEventAndFencesCallbacksByAccount(t *testing.T) {
	rig := newRig(t)
	host := &gatedEventHost{fakeHost: rig.host, entered: make(chan struct{}), unblock: make(chan struct{})}
	s := newSession(context.Background(), &Server{}, nil, Stores{Host: host, Accounts: rig.accounts}, map[string]Network{testNetwork: rig.module})
	t.Cleanup(s.cancel)
	event := network.Event{Network: testNetwork, AccountID: "acct-1", Kind: network.EventKind("message"), Payload: []byte(`{}`)}
	result := make(chan error, 1)
	go func() { result <- s.Event(context.Background(), event) }()
	select {
	case <-host.entered:
	case <-time.After(5 * time.Second):
		t.Fatal("event did not reach persistence")
	}
	s.logout(newID(), protocol.Logout{Network: testNetwork, AccountID: "acct-1"})
	if err := s.Event(context.Background(), event); !errors.Is(err, errAccountFenced) {
		t.Fatalf("fenced event returned %v", err)
	}
	state := network.AccountState{Network: testNetwork, AccountID: "acct-1", State: network.AccountConnected}
	if err := s.AccountState(context.Background(), state); !errors.Is(err, errAccountFenced) {
		t.Fatalf("fenced account state returned %v", err)
	}
	state.Network = "other"
	if err := s.AccountState(context.Background(), state); err != nil {
		t.Fatalf("different network was fenced: %v", err)
	}
	state.Network, state.AccountID = testNetwork, "other"
	if err := s.AccountState(context.Background(), state); err != nil {
		t.Fatalf("different account was fenced: %v", err)
	}
	if rig.module.logoutCount() != 0 || rig.host.purgedCount() != 0 {
		t.Fatal("logout overtook event persistence")
	}
	close(host.unblock)
	if err := <-result; err != nil {
		t.Fatal(err)
	}
	s.logouts.Wait()
	if rig.module.logoutCount() != 1 || rig.host.purgedCount() != 1 {
		t.Fatal("logout did not follow event persistence")
	}
	event.AccountID = "acct-1"
	if err := s.Event(context.Background(), event); !errors.Is(err, errAccountFenced) {
		t.Fatalf("event accepted after confirmation: %v", err)
	}
	state = network.AccountState{Network: testNetwork, AccountID: "acct-1", State: network.AccountConnected}
	if err := s.AccountState(context.Background(), state); !errors.Is(err, errAccountFenced) {
		t.Fatalf("account state accepted after confirmation: %v", err)
	}
}

func TestLogoutWaitsForAccountStateEnqueue(t *testing.T) {
	rig := newRig(t)
	s := newSession(context.Background(), &Server{}, nil, Stores{Host: rig.host, Accounts: rig.accounts}, map[string]Network{testNetwork: rig.module})
	t.Cleanup(s.cancel)
	s.outbox = make(chan outbound, 1)
	s.outbox <- outbound{}
	result := make(chan error, 1)
	go func() {
		result <- s.AccountState(context.Background(), network.AccountState{Network: testNetwork, AccountID: "acct-1", State: network.AccountConnected})
	}()
	key := accountKey{network: testNetwork, id: "acct-1"}
	waitFor(t, "account state admission", func() bool {
		s.accountWork.mu.Lock()
		defer s.accountWork.mu.Unlock()
		activity := s.accountWork.accounts[key]
		return activity != nil && activity.active == 1
	})
	s.logout(newID(), protocol.Logout{Network: testNetwork, AccountID: "acct-1"})
	if rig.module.logoutCount() != 0 {
		t.Fatal("logout overtook blocked account state")
	}
	<-s.outbox
	if err := <-result; err != nil {
		t.Fatal(err)
	}
	<-s.outbox
	s.logouts.Wait()
	if rig.module.logoutCount() != 1 || rig.host.purgedCount() != 1 {
		t.Fatal("logout did not follow account state enqueue")
	}
}

func TestLogoutWaitsForMediaAndRefusesFurtherFetches(t *testing.T) {
	rig := newRig(t)
	rig.start(t, uint32(os.Geteuid()))
	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	entered, unblock := make(chan struct{}, 2), make(chan struct{})
	t.Cleanup(func() {
		select {
		case <-unblock:
		default:
			close(unblock)
		}
	})
	rig.module.setHooks(nil, nil, func(ctx context.Context, _ network.MediaRequest, sink network.MediaSink) error {
		entered <- struct{}{}
		<-unblock
		return sink.WriteChunk(ctx, []byte("hello"))
	})
	first := newID()
	conn.send(protocol.Frame{ID: newID(), Body: protocol.MediaFetch{FetchID: first, Network: testNetwork, AccountID: "acct-1", MediaRef: "media", MaxBytes: 100}})
	select {
	case <-entered:
	case <-time.After(5 * time.Second):
		t.Fatal("fetch did not enter provider")
	}
	logout := newID()
	conn.send(protocol.Frame{ID: logout, Body: protocol.Logout{Network: testNetwork, AccountID: "acct-1"}})
	second := newID()
	conn.send(protocol.Frame{ID: newID(), Body: protocol.MediaFetch{FetchID: second, Network: testNetwork, AccountID: "acct-1", MediaRef: "media", MaxBytes: 100}})
	frame := conn.next()
	if failure, ok := frame.Body.(protocol.MediaError); !ok || failure.FetchID != second {
		t.Fatalf("expected refused media fetch, got %#v", frame.Body)
	}
	if rig.module.logoutCount() != 0 || rig.host.purgedCount() != 0 {
		t.Fatal("logout overtook media")
	}
	close(unblock)
	for range 2 {
		frame = conn.next()
		if chunk, ok := frame.Body.(protocol.MediaChunk); !ok || chunk.FetchID != first {
			t.Fatalf("expected media chunk before logout, got %#v", frame.Body)
		}
	}
	frame = conn.next()
	if state, ok := frame.Body.(protocol.AccountState); !ok || state.State != "logged_out" || frame.ReplyTo == nil || *frame.ReplyTo != logout {
		t.Fatalf("expected logout confirmation, got %#v", frame)
	}
	after := newID()
	conn.send(protocol.Frame{ID: newID(), Body: protocol.MediaFetch{FetchID: after, Network: testNetwork, AccountID: "acct-1", MediaRef: "media", MaxBytes: 100}})
	frame = conn.next()
	if failure, ok := frame.Body.(protocol.MediaError); !ok || failure.FetchID != after {
		t.Fatalf("expected media refusal after confirmation, got %#v", frame.Body)
	}
	select {
	case <-entered:
		t.Fatal("a fenced fetch reached the provider")
	default:
	}
}
