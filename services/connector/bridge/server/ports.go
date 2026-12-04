package server

import (
	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

// The server drives the contracts the network and store packages define.
type (
	Network      = network.Network
	AccountStore = network.AccountStore
	HostDB       = store.HostDB
	StoredEvent  = store.StoredEvent
)

// ErrStoreFull reports that the host event store is at its bound. The host pauses the networks
// and the network holds the event until an ack frees space.
var ErrStoreFull = store.ErrFull
