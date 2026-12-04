// Package network is the host-side contract that every bridge network implements.
//
// The host validates every DTO here before it leaves Go, and networks build DTOs only through
// the constructors, so bounds hold on both sides of the socket.
package network

import (
	"context"
	"database/sql"
)

// Network is one messaging network the bridge runs. The host never retries Send.
type Network interface {
	Descriptor() NetworkDescriptor
	Start(ctx context.Context, sink EventSink, store AccountStore) error
	LoginStart(ctx context.Context, loginID, flow string) error
	LoginInput(ctx context.Context, loginID string, fields map[string]string) error
	LoginCancel(ctx context.Context, loginID string) error
	// Send makes one network attempt and reports its outcome.
	Send(ctx context.Context, req SendRequest) SendResult
	FetchMedia(ctx context.Context, req MediaRequest, sink MediaSink) error
	Logout(ctx context.Context, accountID string) error
	Pause(ctx context.Context) error
	Resume(ctx context.Context) error
	Stop(ctx context.Context) error
}

// EventSink receives what a network produces. Event returns after the host has persisted it.
type EventSink interface {
	LoginStep(ctx context.Context, loginID string, step LoginStep) error
	AccountState(ctx context.Context, state AccountState) error
	Event(ctx context.Context, ev Event) error
}

// MediaSink receives one media object in order. The host sets the offsets.
type MediaSink interface {
	WriteChunk(ctx context.Context, data []byte) error
}

// AccountStore is the host's encrypted per-account storage, scoped by network id.
// The host's store package implements it.
type AccountStore interface {
	OpenAccount(ctx context.Context, network, accountID string) (*sql.DB, error)
	OpenPending(ctx context.Context, network, loginID string) (*sql.DB, error)
	PromotePending(ctx context.Context, network, loginID, accountID string) error
	DeleteAccount(ctx context.Context, network, accountID string) error
	DeletePending(ctx context.Context, network, loginID string) error
}
