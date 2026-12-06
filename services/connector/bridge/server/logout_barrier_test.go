package server

import (
	"context"
	"net"
	"sync"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

func TestLogoutConfirmationWaitsForFinalization(t *testing.T) {
	rig := newRig(t)
	conn, peer := net.Pipe()
	defer peer.Close()
	s := newSession(context.Background(), &Server{}, conn, Stores{Host: rig.host, Accounts: rig.accounts}, map[string]Network{testNetwork: rig.module})
	defer s.cleanup()
	queued := make(chan struct{})
	releaseFinalization := make(chan struct{})
	var releaseOnce sync.Once
	release := func() { releaseOnce.Do(func() { close(releaseFinalization) }) }
	defer release()
	s.afterLogoutConfirmation = func() {
		close(queued)
		<-releaseFinalization
	}
	s.writer.Add(1)
	go s.writeLoop()
	id := newID()
	body := protocol.Logout{Network: testNetwork, AccountID: "acct"}
	s.logout(id, body)
	<-queued
	result := make(chan protocol.Frame, 1)
	go func() {
		frame, _ := protocol.ReadFrame(peer)
		result <- frame
	}()
	select {
	case <-result:
		t.Fatal("confirmation was written before logout finalized")
	case <-time.After(50 * time.Millisecond):
	}
	release()
	select {
	case frame := <-result:
		state, ok := frame.Body.(protocol.AccountState)
		if !ok || state.State != "logged_out" || frame.ReplyTo == nil || *frame.ReplyTo != id {
			t.Fatalf("unexpected confirmation: %#v", frame)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("confirmation was not written")
	}
	if len(s.logoutCalls) != 0 {
		t.Fatal("confirmation preceded release of logout slot")
	}
	done, admitted := s.accountWork.beginLogout(accountKey{network: testNetwork, id: "acct"})
	if !admitted {
		t.Fatal("confirmation preceded logout finalization")
	}
	<-done
	s.accountWork.finishLogout(accountKey{network: testNetwork, id: "acct"}, false)
}
