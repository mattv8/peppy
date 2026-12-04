// Package registry holds the networks compiled into the bridge host.
package registry

import (
	"fmt"
	"maps"
	"slices"
	"sync"

	"github.com/mattv8/peppy/services/connector/bridge/network"
)

var (
	mu       sync.Mutex
	networks = map[string]network.Network{}
)

// Register adds a network under its descriptor id. It panics on a nil network, an empty id or
// a duplicate id, because the set of networks is fixed at build time.
func Register(n network.Network) {
	if n == nil {
		panic("registry: nil network")
	}
	id := n.Descriptor().ID
	if id == "" {
		panic("registry: empty network id")
	}
	mu.Lock()
	defer mu.Unlock()
	if _, duplicate := networks[id]; duplicate {
		panic(fmt.Sprintf("registry: duplicate network id %q", id))
	}
	networks[id] = n
}

// All returns every registered network, sorted by id.
func All() []network.Network {
	mu.Lock()
	defer mu.Unlock()
	ids := slices.Sorted(maps.Keys(networks))
	out := make([]network.Network, 0, len(ids))
	for _, id := range ids {
		out = append(out, networks[id])
	}
	return out
}

// Get returns the network registered under id.
func Get(id string) (network.Network, bool) {
	mu.Lock()
	defer mu.Unlock()
	n, ok := networks[id]
	return n, ok
}
