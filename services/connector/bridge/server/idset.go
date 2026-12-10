package server

import (
	"sync"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// boundedRing remembers up to a fixed number of keys with their values and forgets the oldest
// first. Its slots are allocated once, so eviction neither shrinks nor reallocates a backing
// array, and an evicted key is overwritten rather than left in an unreferenced slice prefix. It is
// not safe for concurrent use.
type boundedRing[K comparable, V any] struct {
	keys   []K
	values map[K]V
	// next is the slot the next key is written to. Once the ring is full it is also the oldest
	// slot.
	next int
	size int
}

func newBoundedRing[K comparable, V any](limit int) *boundedRing[K, V] {
	return &boundedRing[K, V]{keys: make([]K, limit), values: make(map[K]V, limit)}
}

// add records key with value and reports false when key was already present. A present key keeps
// its stored value and its place in the order.
func (r *boundedRing[K, V]) add(key K, value V) bool {
	if _, ok := r.values[key]; ok {
		return false
	}
	if r.size == len(r.keys) {
		delete(r.values, r.keys[r.next])
	} else {
		r.size++
	}
	r.keys[r.next] = key
	r.values[key] = value
	r.next = (r.next + 1) % len(r.keys)
	return true
}

// get returns the value stored for key and whether key is remembered.
func (r *boundedRing[K, V]) get(key K) (V, bool) {
	value, ok := r.values[key]
	return value, ok
}

// boundedSet is a boundedRing of keys guarded by a mutex. It bounds replay and digest memory.
type boundedSet[K comparable] struct {
	mu   sync.Mutex
	ring *boundedRing[K, struct{}]
}

func newBoundedSet[K comparable](limit int) *boundedSet[K] {
	return &boundedSet[K]{ring: newBoundedRing[K, struct{}](limit)}
}

// add records key and reports false when it was already present.
func (s *boundedSet[K]) add(key K) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.ring.add(key, struct{}{})
}

// idSet remembers up to limit frame ids and forgets the oldest first. It bounds replay memory.
type idSet = boundedSet[protocol.WireUUID]

func newIDSet(limit int) *idSet {
	return newBoundedSet[protocol.WireUUID](limit)
}
