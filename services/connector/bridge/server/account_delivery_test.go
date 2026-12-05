package server

import (
	"context"
	"errors"
	"net"
	"sync"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

type snapshotHost struct {
	*fakeHost
	once     sync.Once
	captured chan struct{}
	release  chan struct{}
	reads    chan uint64
}

func (h *snapshotHost) Pending(ctx context.Context, after uint64, limit int) ([]StoredEvent, error) {
	rows, err := h.fakeHost.Pending(ctx, after, limit)
	h.once.Do(func() {
		close(h.captured)
		<-h.release
	})
	if h.reads != nil {
		select {
		case h.reads <- after:
		default:
		}
	}
	return rows, err
}

func (h *snapshotHost) PurgeAccount(ctx context.Context, network, account string) error {
	h.mu.Lock()
	kept := h.events[:0]
	for _, event := range h.events {
		if event.Body.Network != network || event.Body.AccountID != account {
			kept = append(kept, event)
		}
	}
	h.events = kept
	h.mu.Unlock()
	return h.fakeHost.PurgeAccount(ctx, network, account)
}

func TestDeliveryRechecksSnapshotAfterLogoutPurge(t *testing.T) {
	rig := newRig(t)
	host := &snapshotHost{fakeHost: rig.host, captured: make(chan struct{}), release: make(chan struct{}), reads: make(chan uint64, 8)}
	for _, account := range []string{"acct-1", "acct-2"} {
		_, err := host.AppendEvent(context.Background(), protocol.Event{Network: testNetwork, AccountID: account, Kind: "message", Payload: []byte(`{}`)})
		if err != nil {
			t.Fatal(err)
		}
	}
	conn, peer := net.Pipe()
	defer conn.Close()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Host: host, Accounts: rig.accounts}, map[string]Network{testNetwork: rig.module})
	done := make(chan struct{})
	go func() { defer close(done); s.deliverLoop(0) }()
	defer func() { s.cancel(); <-done }()
	select {
	case <-host.captured:
	case <-time.After(5 * time.Second):
		t.Fatal("pending snapshot not captured")
	}
	s.logout(newID(), protocol.Logout{Network: testNetwork, AccountID: "acct-1"})
	s.logouts.Wait()
	close(host.release)
	<-s.outbox // logout confirmation
	select {
	case out := <-s.outbox:
		frame, err := protocol.Decode(out.encoded[4:])
		if err != nil {
			t.Fatal(err)
		}
		event, ok := frame.Body.(protocol.Event)
		if !ok || event.AccountID != "acct-2" || event.Seq != 2 {
			t.Fatalf("stale event delivered after purge: %#v", frame.Body)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("unrelated event not delivered")
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if len(s.eventIDs) != 1 {
		t.Fatalf("stale event registrations: %d", len(s.eventIDs))
	}
}

func TestFailedLogoutBlocksRetainedEventUntilRetry(t *testing.T) {
	rig := newRig(t)
	host := &snapshotHost{fakeHost: rig.host, captured: make(chan struct{}), release: make(chan struct{}), reads: make(chan uint64, 8)}
	for _, account := range []string{"acct-1", "acct-2"} {
		_, _ = host.AppendEvent(context.Background(), protocol.Event{Network: testNetwork, AccountID: account, Kind: "message", Payload: []byte(`{}`)})
	}
	conn, peer := net.Pipe()
	defer conn.Close()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Host: host, Accounts: rig.accounts}, map[string]Network{testNetwork: rig.module})
	done := make(chan struct{})
	go func() { defer close(done); s.deliverLoop(0) }()
	defer func() { s.cancel(); <-done }()
	<-host.captured
	rig.module.setLimitHooks(nil, func(context.Context, string) error { return errors.New("refused") })
	s.logout(newID(), protocol.Logout{Network: testNetwork, AccountID: "acct-1"})
	s.logouts.Wait()
	<-s.outbox // failure
	close(host.release)
	for range 2 {
		select {
		case after := <-host.reads:
			if after != 0 {
				t.Fatalf("cursor advanced past retained row: %d", after)
			}
		case <-time.After(5 * time.Second):
			t.Fatal("failed logout did not recheck retained row")
		}
	}
	if len(host.pendingSeqs()) != 2 {
		t.Fatal("failed logout removed retained events")
	}
	s.mu.Lock()
	registered := len(s.eventIDs)
	s.mu.Unlock()
	if registered != 0 {
		t.Fatalf("registered fenced deliveries: %d", registered)
	}
	// A later retry releases the ordered cursor after purging the retained row.
	rig.module.setLimitHooks(nil, func(context.Context, string) error { return nil })
	s.logout(newID(), protocol.Logout{Network: testNetwork, AccountID: "acct-1"})
	s.logouts.Wait()
	gotEvent, gotConfirmation := false, false
	for range 2 {
		select {
		case out := <-s.outbox:
			frame, err := protocol.Decode(out.encoded[4:])
			if err != nil {
				t.Fatal(err)
			}
			if event, ok := frame.Body.(protocol.Event); ok && (event.Seq != 2 || event.AccountID != "acct-2") {
				t.Fatalf("retained event delivered across failed logout: %#v", event)
			}
			switch frame.Body.(type) {
			case protocol.Event:
				gotEvent = true
			case protocol.AccountState:
				gotConfirmation = true
			}
		case <-time.After(5 * time.Second):
			t.Fatal("retry did not resume delivery")
		}
	}
	if !gotEvent || !gotConfirmation {
		t.Fatal("retry did not confirm and deliver the later event")
	}
}

func TestLogoutWaitsForAdmittedDeliveryEnqueue(t *testing.T) {
	rig := newRig(t)
	_, err := rig.host.AppendEvent(context.Background(), protocol.Event{Network: testNetwork, AccountID: "acct-1", Kind: "message", Payload: []byte(`{}`)})
	if err != nil {
		t.Fatal(err)
	}
	conn, peer := net.Pipe()
	defer conn.Close()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Host: rig.host, Accounts: rig.accounts}, map[string]Network{testNetwork: rig.module})
	s.outbox = make(chan outbound, 1)
	s.outbox <- outbound{}
	done := make(chan struct{})
	go func() { defer close(done); s.deliverLoop(0) }()
	defer func() { s.cancel(); <-done }()
	waitFor(t, "delivery admission", func() bool {
		s.mu.Lock()
		defer s.mu.Unlock()
		return len(s.eventIDs) == 1
	})
	s.logout(newID(), protocol.Logout{Network: testNetwork, AccountID: "acct-1"})
	if rig.module.logoutCount() != 0 {
		t.Fatal("logout overtook admitted delivery")
	}
	<-s.outbox
	select {
	case out := <-s.outbox:
		frame, err := protocol.Decode(out.encoded[4:])
		if err != nil {
			t.Fatal(err)
		}
		if _, ok := frame.Body.(protocol.Event); !ok {
			t.Fatalf("expected event before confirmation, got %#v", frame.Body)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("event was not enqueued")
	}
	s.logouts.Wait()
	select {
	case out := <-s.outbox:
		frame, err := protocol.Decode(out.encoded[4:])
		if err != nil {
			t.Fatal(err)
		}
		if _, ok := frame.Body.(protocol.AccountState); !ok {
			t.Fatalf("expected logout confirmation, got %#v", frame.Body)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("logout did not confirm")
	}
}
