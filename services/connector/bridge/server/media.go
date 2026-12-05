package server

import (
	"context"
	"encoding/base64"
	"errors"
	"log"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

var errMediaTooLarge = errors.New("media exceeds the requested size")

// mediaSink turns a network's byte writes into contiguous media_chunk frames. Each frame carries
// at most protocol.MediaChunkMaxBytes decoded bytes, and the total never passes max.
type mediaSink struct {
	session *session
	fetchID protocol.WireUUID
	max     uint64
	offset  uint64
}

// WriteChunk queues data as one or more media_chunk frames.
func (m *mediaSink) WriteChunk(ctx context.Context, data []byte) error {
	if uint64(len(data)) > m.max-m.offset {
		return errMediaTooLarge
	}
	for len(data) > 0 {
		size := min(len(data), protocol.MediaChunkMaxBytes)
		frame := protocol.Frame{
			ID: newWireID(),
			Body: protocol.MediaChunk{
				FetchID:    m.fetchID,
				Offset:     m.offset,
				DataBase64: base64.StdEncoding.EncodeToString(data[:size]),
			},
		}
		if err := m.session.enqueue(ctx, frame); err != nil {
			return err
		}
		m.offset += uint64(size)
		data = data[size:]
	}
	return nil
}

// startMedia begins a fetch. At most protocol.MaxMediaFetches run at once.
func (s *session) startMedia(body protocol.MediaFetch) {
	network, ok := s.networks[body.Network]
	if !ok {
		s.replyMediaError(body.FetchID, "unknown_network")
		return
	}
	key := string(body.FetchID)
	s.mu.Lock()
	if _, dup := s.fetches[key]; dup {
		s.mu.Unlock()
		s.replyMediaError(body.FetchID, "duplicate_fetch")
		return
	}
	if len(s.fetches) >= protocol.MaxMediaFetches {
		s.mu.Unlock()
		s.replyMediaError(body.FetchID, "too_many_fetches")
		return
	}
	account := accountKey{network: body.Network, id: body.AccountID}
	if !s.accountWork.admit(account) {
		s.mu.Unlock()
		s.replyMediaError(body.FetchID, "busy")
		return
	}
	ctx, cancel := context.WithCancel(s.ctx)
	s.fetches[key] = cancel
	s.mu.Unlock()
	go s.runMedia(ctx, cancel, key, network, body)
}

// runMedia drives one fetch to its terminal frame. A cancelled fetch sends nothing more.
func (s *session) runMedia(ctx context.Context, cancel context.CancelFunc, key string, network Network, body protocol.MediaFetch) {
	defer s.accountWork.finish(accountKey{network: body.Network, id: body.AccountID})
	defer func() {
		s.mu.Lock()
		delete(s.fetches, key)
		s.mu.Unlock()
		cancel()
	}()
	sink := &mediaSink{session: s, fetchID: body.FetchID, max: body.MaxBytes}
	err := network.FetchMedia(ctx, mediaRequestOf(body), sink)
	if ctx.Err() != nil {
		return
	}
	if err != nil {
		log.Printf("bridge: media fetch failed on %s", body.Network)
		code := "failed"
		if errors.Is(err, errMediaTooLarge) {
			code = "too_large"
		}
		s.replyMediaError(body.FetchID, code)
		return
	}
	_ = s.enqueue(ctx, protocol.Frame{
		ID: newWireID(),
		Body: protocol.MediaChunk{
			FetchID: body.FetchID,
			Offset:  sink.offset,
			Last:    true,
		},
	})
}

// cancelMedia aborts an open fetch. Unknown ids are ignored.
func (s *session) cancelMedia(body protocol.MediaCancel) {
	s.mu.Lock()
	cancel, ok := s.fetches[string(body.FetchID)]
	s.mu.Unlock()
	if ok {
		cancel()
	}
}

func (s *session) replyMediaError(fetchID protocol.WireUUID, code string) {
	_ = s.enqueue(s.ctx, protocol.Frame{
		ID:   newWireID(),
		Body: protocol.MediaError{FetchID: fetchID, Code: code},
	})
}
