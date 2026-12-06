package server

import (
	"context"
	"errors"
	"net"
	"sync"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

type observedContext struct {
	context.Context
	once    sync.Once
	waiting chan struct{}
}

func (c *observedContext) Done() <-chan struct{} {
	c.once.Do(func() { close(c.waiting) })
	return c.Context.Done()
}

func TestCleanupWaitsForBlockedMediaEnqueue(t *testing.T) {
	conn, peer := net.Pipe()
	defer peer.Close()
	cleared := make(chan bool, 1)
	srv := &Server{observeWrite: func(encoded []byte, sensitive bool) {
		allZero := sensitive && len(encoded) > 0
		for _, b := range encoded {
			allZero = allZero && b == 0
		}
		cleared <- allZero
	}}
	s := newSession(context.Background(), srv, conn, Stores{}, nil)
	for len(s.outbox) < cap(s.outbox) {
		s.outbox <- outbound{}
	}
	ctx := &observedContext{Context: context.Background(), waiting: make(chan struct{})}
	frame := protocol.Frame{ID: newID(), Body: protocol.MediaChunk{FetchID: newID(), DataBase64: "aGk=", Last: true}}
	result := make(chan error, 1)
	go func() { result <- s.enqueue(ctx, frame) }()
	select {
	case <-ctx.waiting:
	case <-time.After(5 * time.Second):
		t.Fatal("enqueue did not reach the full outbox")
	}
	s.cleanup()
	if err := <-result; !errors.Is(err, errSessionClosed) {
		t.Fatalf("blocked enqueue returned %v", err)
	}
	if len(cleared) != 1 || !<-cleared {
		t.Fatal("blocked enqueue buffer was not cleared")
	}
}

type signalingWriteConn struct {
	net.Conn
	writing chan struct{}
}

func (c *signalingWriteConn) Write(data []byte) (int, error) {
	close(c.writing)
	return c.Conn.Write(data)
}

func TestCleanupWaitsForWriterAndClearsQueuedMedia(t *testing.T) {
	conn, peer := net.Pipe()
	defer peer.Close()
	writing := make(chan struct{})
	observed := make(chan bool, 2)
	srv := &Server{observeWrite: func(encoded []byte, sensitive bool) {
		cleared := sensitive && len(encoded) > 0
		for _, b := range encoded {
			cleared = cleared && b == 0
		}
		observed <- cleared
	}}
	s := newSession(context.Background(), srv, &signalingWriteConn{Conn: conn, writing: writing}, Stores{}, nil)
	s.writer.Add(1)
	go s.writeLoop()
	frame := protocol.Frame{ID: newID(), Body: protocol.MediaChunk{FetchID: newID(), DataBase64: "aGk=", Last: true}}
	if err := s.enqueue(context.Background(), frame); err != nil {
		t.Fatal(err)
	}
	select {
	case <-writing:
	case <-time.After(5 * time.Second):
		t.Fatal("writer did not start")
	}
	if err := s.enqueue(context.Background(), frame); err != nil {
		t.Fatal(err)
	}
	done := make(chan struct{})
	go func() { s.cleanup(); close(done) }()
	select {
	case <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("cleanup blocked on writer")
	}
	if len(observed) != 2 || !<-observed || !<-observed {
		t.Fatal("writer and queued media were not both cleared")
	}
	if err := s.enqueue(context.Background(), frame); !errors.Is(err, errSessionClosed) {
		t.Fatalf("enqueue after cleanup = %v", err)
	}
}

func TestCleanupClearsQueuedAndCanceledMedia(t *testing.T) {
	conn, peer := net.Pipe()
	defer peer.Close()
	cleared := make(chan bool, 2)
	srv := &Server{observeWrite: func(encoded []byte, sensitive bool) {
		allZero := sensitive && len(encoded) > 0
		for _, b := range encoded {
			allZero = allZero && b == 0
		}
		cleared <- allZero
	}}
	s := newSession(context.Background(), srv, conn, Stores{}, nil)
	frame := protocol.Frame{ID: newID(), Body: protocol.MediaChunk{FetchID: newID(), DataBase64: "aGk=", Last: true}}
	if err := s.enqueue(context.Background(), frame); err != nil {
		t.Fatal(err)
	}
	for len(s.outbox) < cap(s.outbox) {
		s.outbox <- outbound{}
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if err := s.enqueue(ctx, frame); !errors.Is(err, context.Canceled) {
		t.Fatalf("enqueue error = %v, want canceled", err)
	}
	s.cleanup()
	if len(s.outbox) != 0 {
		t.Fatalf("outbox retains %d frames after cleanup", len(s.outbox))
	}
	if len(cleared) != 2 {
		t.Fatalf("cleared %d media buffers, want 2", len(cleared))
	}
	for i := 0; i < 2; i++ {
		if !<-cleared {
			t.Fatal("media buffer was not cleared")
		}
	}
}
