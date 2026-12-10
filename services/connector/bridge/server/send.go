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
	if !s.admitCall(s.sendSlots) {
		s.sendOutcome(replyTo, protocol.SendResult{
			RequestID: body.RequestID,
			Outcome:   "failed",
			ErrorCode: stringPtr("busy"),
		})
		return
	}
	key := accountKey{network: body.Network, id: body.AccountID}
	if !s.accountWork.admit(key) {
		release(s.sendSlots)
		s.sendOutcome(replyTo, protocol.SendResult{
			RequestID: body.RequestID,
			Outcome:   "failed",
			ErrorCode: stringPtr("busy"),
		})
		return
	}
	go func() {
		defer release(s.sendSlots)
		defer s.accountWork.finish(key)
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

// logout closes the account on the network, then erases its local records. A failed network logout
// retains the records for retry. Erasure outlives the session so a disconnect cannot skip it.
func (s *session) logout(replyTo protocol.WireUUID, body protocol.Logout) {
	module, ok := s.networks[body.Network]
	if !ok {
		s.replyError(replyTo, "unknown_network")
		return
	}
	if !s.admitCall(s.logoutCalls) {
		s.replyError(replyTo, "busy")
		return
	}
	key := accountKey{network: body.Network, id: body.AccountID}
	done, admitted := s.accountWork.beginLogout(key)
	if !admitted {
		release(s.logoutCalls)
		s.replyError(replyTo, "busy")
		return
	}
	// dispatch runs on the reader goroutine, which is also where cleanup runs, so Add cannot race
	// with Wait.
	s.logouts.Add(1)
	go func() {
		defer s.logouts.Done()
		ready := s.runLogout(replyTo, module, body, key, done)
		release(s.logoutCalls)
		if ready != nil {
			close(ready)
		}
	}()
}

// runLogout performs the logout steps for an admitted account. It returns the channel that holds
// the logged_out confirmation until the caller has released the logout slot, or nil when the
// logout failed. Every failure finishes the logout unsuccessfully and replies logout_failed.
func (s *session) runLogout(replyTo protocol.WireUUID, module Network, body protocol.Logout, key accountKey, done <-chan struct{}) chan struct{} {
	waitCtx, cancelWait := context.WithTimeout(context.WithoutCancel(s.ctx), cleanupTimeout)
	defer cancelWait()
	if !awaitLogoutTurn(waitCtx, done) {
		s.failLogout(replyTo, key)
		return nil
	}
	if err := s.logoutOnNetwork(module, body.AccountID, key); err != nil {
		log.Printf("bridge: logout incomplete on %s", body.Network)
		s.failLogout(replyTo, key)
		return nil
	}
	if err := s.eraseAccount(body.Network, body.AccountID); err != nil {
		log.Printf("bridge: logout %s on %s", logoutFailureCategory(err), body.Network)
		s.failLogout(replyTo, key)
		return nil
	}
	s.accountWork.markLogoutSuccess(key)
	ready := make(chan struct{})
	s.logoutConfirmed(replyTo, body, ready)
	if s.afterLogoutConfirmation != nil {
		s.afterLogoutConfirmation()
	}
	s.accountWork.finishLogout(key, true)
	return ready
}

// awaitLogoutTurn waits for the account's earlier work to finish. It reports false when ctx ends
// first.
func awaitLogoutTurn(ctx context.Context, done <-chan struct{}) bool {
	select {
	case <-done:
	case <-ctx.Done():
		return false
	}
	return ctx.Err() == nil
}

// logoutOnNetwork asks the network to close the account while the account is marked as a provider
// call. An unknown account means the network already lost it, so that counts as success.
func (s *session) logoutOnNetwork(module Network, accountID string, key accountKey) error {
	s.accountWork.setProviderCall(key, true)
	defer s.accountWork.setProviderCall(key, false)
	err := module.Logout(s.ctx, accountID)
	if errors.Is(err, network.ErrUnknownAccount) {
		return nil
	}
	return err
}

// eraseAccount deletes the account's host records and its account store entry. The result joins
// both errors.
func (s *session) eraseAccount(networkID, accountID string) error {
	purgeCtx, cancel := context.WithTimeout(context.WithoutCancel(s.ctx), cleanupTimeout)
	defer cancel()
	purgeErr := s.stores.Host.PurgeAccount(purgeCtx, networkID, accountID)
	storeErr := s.stores.Accounts.DeleteAccount(purgeCtx, networkID, accountID)
	return errors.Join(purgeErr, storeErr)
}

// logoutFailureCategory names an erase failure for the log without its details.
func logoutFailureCategory(err error) string {
	if errors.Is(err, network.ErrCloseUnconfirmed) {
		return "close_unconfirmed"
	}
	return "purge_failed"
}

// failLogout finishes the account's logout unsuccessfully and replies logout_failed.
func (s *session) failLogout(replyTo protocol.WireUUID, key accountKey) {
	s.accountWork.finishLogout(key, false)
	s.replyError(replyTo, "logout_failed")
}

// logoutConfirmed replies to the logout frame with the account's logged_out state. It is sent only
// after the purge and the store deletion have both succeeded.
func (s *session) logoutConfirmed(replyTo protocol.WireUUID, body protocol.Logout, ready <-chan struct{}) {
	_ = s.enqueueWhenReady(s.ctx, protocol.Frame{
		ID:      newWireID(),
		ReplyTo: &replyTo,
		Body: protocol.AccountState{
			Network:   body.Network,
			AccountID: body.AccountID,
			State:     "logged_out",
		},
	}, ready)
}

func stringPtr(value string) *string {
	return &value
}
