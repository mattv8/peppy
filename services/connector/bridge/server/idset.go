package server

import (
	"sync"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// idSet remembers up to limit frame ids and forgets the oldest first. It bounds replay memory.
type idSet struct {
	mu    sync.Mutex
	limit int
	seen  map[protocol.WireUUID]struct{}
	order []protocol.WireUUID
}

func newIDSet(limit int) *idSet {
	return &idSet{limit: limit, seen: make(map[protocol.WireUUID]struct{}, limit)}
}

// add records id and reports false when it was already present.
func (s *idSet) add(id protocol.WireUUID) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if _, ok := s.seen[id]; ok {
		return false
	}
	if len(s.order) >= s.limit {
		oldest := s.order[0]
		s.order = s.order[1:]
		delete(s.seen, oldest)
	}
	s.order = append(s.order, id)
	s.seen[id] = struct{}{}
	return true
}
