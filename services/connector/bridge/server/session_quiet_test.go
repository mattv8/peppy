package server

import (
	"context"
	"os"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// setQuietGrace sets quietGrace for the test and restores it afterwards.
func setQuietGrace(t *testing.T, grace time.Duration) {
	t.Helper()
	previous := quietGrace
	quietGrace = grace
	t.Cleanup(func() { quietGrace = previous })
}

// sessionReady reports whether the active session has finished starting its networks.
func sessionReady(srv *Server) bool {
	sess := srv.activeSession()
	if sess == nil {
		return false
	}
	sess.admitMu.Lock()
	defer sess.admitMu.Unlock()
	return !sess.readyAt.IsZero()
}

func TestEndSessionIfQuietWaitsForSendInNetwork(t *testing.T) {
	setQuietGrace(t, 0)
	rig := newRig(t)
	srv := serveWith(t, rig.config(uint32(os.Geteuid())))

	entered := make(chan struct{})
	release := make(chan struct{})
	var releaseOnce sync.Once
	defer releaseOnce.Do(func() { close(release) })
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
	waitFor(t, "session ready", func() bool { return sessionReady(srv) })
	conn.send(protocol.Frame{ID: newID(), Body: protocol.Send{
		RequestID: newID(), Network: testNetwork, AccountID: "acct-1", ConversationRef: "conv-1", Text: "hello",
	}})
	select {
	case <-entered:
	case <-time.After(5 * time.Second):
		t.Fatal("send did not reach the network")
	}
	if srv.EndSessionIfQuiet() {
		t.Fatal("EndSessionIfQuiet ended a session with a send in a network")
	}

	releaseOnce.Do(func() { close(release) })
	if _, ok := conn.next().Body.(protocol.SendResult); !ok {
		t.Fatal("expected send_result after the send returned")
	}
	waitFor(t, "quiet end", srv.EndSessionIfQuiet)
	expectClosed(t, conn.conn)
}

func TestFreshSessionIsNotQuietWithinGrace(t *testing.T) {
	setQuietGrace(t, time.Hour)
	rig := newRig(t)
	srv := serveWith(t, rig.config(uint32(os.Geteuid())))

	token := newToken(t)
	rig.writeToken(t, token)
	conn := rig.dial(t)
	conn.hello(token, nil)
	awaitSink(t, rig.module)
	waitFor(t, "session ready", func() bool { return sessionReady(srv) })
	if srv.EndSessionIfQuiet() {
		t.Fatal("a freshly started session was ended inside the grace")
	}

	setQuietGrace(t, 0)
	waitFor(t, "quiet end after grace", srv.EndSessionIfQuiet)
	expectClosed(t, conn.conn)
}

// TestEndSessionIfQuietRacesAdmission races a send against the quiet switch. Either the send is
// admitted and the switch refuses to end the session, or the switch ends the session first and the
// send never reaches the network. A call that reaches the network and is then cut off fails the test.
func TestEndSessionIfQuietRacesAdmission(t *testing.T) {
	setQuietGrace(t, 0)
	rig := newRig(t)
	srv := serveWith(t, rig.config(uint32(os.Geteuid())))

	var started, cutOff atomic.Int32
	const rounds = 100
	var ended, admitted int
	for round := range rounds {
		func() {
			release := make(chan struct{})
			var releaseOnce sync.Once
			defer releaseOnce.Do(func() { close(release) })
			rig.module.setHooks(nil, func(ctx context.Context, req network.SendRequest) network.SendResult {
				started.Add(1)
				select {
				case <-ctx.Done():
					cutOff.Add(1)
				case <-release:
				}
				return network.SendResult{RequestID: req.RequestID, Outcome: network.SendSent, RemoteID: "remote-1"}
			}, nil)
			token := newToken(t)
			rig.writeToken(t, token)
			conn := rig.dial(t)
			defer conn.conn.Close()
			conn.hello(token, nil)
			waitFor(t, "session ready", func() bool { return sessionReady(srv) })

			before := started.Load()
			start := make(chan struct{})
			var wg sync.WaitGroup
			var endedNow bool
			wg.Add(2)
			go func() {
				defer wg.Done()
				<-start
				// Spread the quiet switch across the send's dispatch so both orders occur.
				time.Sleep(time.Duration(round%50) * 20 * time.Microsecond)
				endedNow = srv.EndSessionIfQuiet()
			}()
			go func() {
				defer wg.Done()
				<-start
				_ = protocol.WriteFrame(conn.conn, protocol.Frame{ID: newID(), Body: protocol.Send{
					RequestID: newID(), Network: testNetwork, AccountID: "acct-1", ConversationRef: "conv-1", Text: "hello",
				}})
			}()
			close(start)
			wg.Wait()
			releaseOnce.Do(func() { close(release) })

			if endedNow {
				ended++
				waitFor(t, "session end", func() bool { return srv.activeSession() == nil })
				if got := started.Load() - before; got != 0 {
					t.Fatalf("quietly ended send reached the network %d times, want 0", got)
				}
			} else {
				// The check found work in flight, so the send was admitted and must be answered.
				admitted++
				result, ok := conn.next().Body.(protocol.SendResult)
				if !ok || result.Outcome != "sent" {
					t.Fatalf("admitted send was not answered as sent: %#v", result)
				}
				if got := started.Load() - before; got != 1 {
					t.Fatalf("admitted send reached the network %d times, want 1", got)
				}
				srv.EndSession()
				waitFor(t, "session end", func() bool { return srv.activeSession() == nil })
			}
			if n := cutOff.Load(); n != 0 {
				t.Fatalf("%d send(s) reached the network and were cut off", n)
			}
		}()
	}
	t.Logf("rounds: %d ended quietly, %d admitted and kept", ended, admitted)
}
