package server

import (
	"context"
	"errors"
	"log"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// startSend runs one send attempt in its own goroutine so the reader keeps going.
func (s *session) startSend(replyTo protocol.WireUUID, body protocol.Send) {
	network, ok := s.networks[body.Network]
	if !ok {
		s.sendOutcome(replyTo, protocol.SendResult{
			RequestID: body.RequestID,
			Outcome:   "failed",
			ErrorCode: stringPtr("unknown_network"),
		})
		return
	}
	if !acquire(s.sendSlots) {
		s.sendOutcome(replyTo, protocol.SendResult{
			RequestID: body.RequestID,
			Outcome:   "failed",
			ErrorCode: stringPtr("busy"),
		})
		return
	}
	go func() {
		defer release(s.sendSlots)
		s.runSend(replyTo, network, body)
	}()
}

// runSend records the request in the ledger before the network sees it. A request the ledger has
// seen before is answered unknown without a network call. A network that does not support send
// is terminalized as failed/unsupported in the ledger, still without a network call. If the
// session ends before the network returns, the request stays in flight, so the next hello reports
// it unknown.
func (s *session) runSend(replyTo protocol.WireUUID, network Network, body protocol.Send) {
	requestID := string(body.RequestID)
	fresh, err := s.stores.Host.BeginSend(s.ctx, requestID, body.Network, body.AccountID)
	if err != nil {
		log.Printf("bridge: send ledger unavailable")
		s.sendOutcome(replyTo, protocol.SendResult{
			RequestID: body.RequestID,
			Outcome:   "failed",
			ErrorCode: stringPtr("store_unavailable"),
		})
		return
	}
	if !fresh {
		s.sendOutcome(replyTo, protocol.SendResult{RequestID: body.RequestID, Outcome: "unknown"})
		return
	}
	var result protocol.SendResult
	if network.Descriptor().SendSupported {
		result = sendResultOf(body.RequestID, network.Send(s.ctx, sendRequestOf(body)))
		if s.ctx.Err() != nil {
			return
		}
		if err := result.Validate(); err != nil {
			result = protocol.SendResult{RequestID: body.RequestID, Outcome: "unknown"}
		}
	} else {
		result = protocol.SendResult{RequestID: body.RequestID, Outcome: "failed", ErrorCode: stringPtr("unsupported")}
	}
	if err := s.stores.Host.FinishSend(s.ctx, requestID, result); err != nil {
		log.Printf("bridge: recording send result failed")
	}
	s.sendOutcome(replyTo, result)
}

func (s *session) sendOutcome(replyTo protocol.WireUUID, result protocol.SendResult) {
	_ = s.enqueue(s.ctx, protocol.Frame{ID: newWireID(), ReplyTo: &replyTo, Body: result})
}

// logout closes the account on the network, then erases its local records. The erase always runs,
// even when the network refuses, so records are never kept for an account the person removed. It
// runs on a context that outlives the session, so a disconnect cannot skip it.
func (s *session) logout(replyTo protocol.WireUUID, body protocol.Logout) {
	module, ok := s.networks[body.Network]
	if !ok {
		s.replyError(replyTo, "unknown_network")
		return
	}
	if !acquire(s.logoutCalls) {
		s.replyError(replyTo, "busy")
		return
	}
	// dispatch runs on the reader goroutine, which is also where cleanup runs, so Add cannot race
	// with Wait.
	s.logouts.Add(1)
	go func() {
		defer s.logouts.Done()
		defer release(s.logoutCalls)
		networkErr := module.Logout(s.ctx, body.AccountID)
		// An unknown account means the network already lost it, so the network step succeeded.
		if errors.Is(networkErr, network.ErrUnknownAccount) {
			networkErr = nil
		}
		purgeCtx, cancel := context.WithTimeout(context.WithoutCancel(s.ctx), cleanupTimeout)
		defer cancel()
		purgeErr := s.stores.Host.PurgeAccount(purgeCtx, body.Network, body.AccountID)
		storeErr := s.stores.Accounts.DeleteAccount(purgeCtx, body.Network, body.AccountID)
		if networkErr != nil || purgeErr != nil || storeErr != nil {
			log.Printf("bridge: logout incomplete on %s", body.Network)
			s.replyError(replyTo, "logout_failed")
			return
		}
		s.logoutConfirmed(replyTo, body)
	}()
}

// logoutConfirmed replies to the logout frame with the account's logged_out state. It is sent only
// after the purge and the store deletion have both succeeded.
func (s *session) logoutConfirmed(replyTo protocol.WireUUID, body protocol.Logout) {
	_ = s.enqueue(s.ctx, protocol.Frame{
		ID:      newWireID(),
		ReplyTo: &replyTo,
		Body: protocol.AccountState{
			Network:   body.Network,
			AccountID: body.AccountID,
			State:     "logged_out",
		},
	})
}

func stringPtr(value string) *string {
	return &value
}
