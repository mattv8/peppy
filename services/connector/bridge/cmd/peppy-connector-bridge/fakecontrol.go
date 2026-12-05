//go:build peppy_fakecontrol

package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"log"
	"net"
	"os"
	"sync"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/networks/fake"
)

// This file exists only in the peppy_fakecontrol build used by the e2e. Release images never
// compile it, so the control socket does not exist there.
//
// Protocol: one JSON object per line, {accountId, conversationRef, messageRef, senderRef, text,
// attachments}. attachments is optional; each item is {slot, mediaRef, mediaType, name, byteSize}.
// Each line gets one reply line: "ok", or "error:<code>". The connection stays open for more lines.

const (
	maxFakeControlLine   = 64 << 10
	maxFakeControlConns  = 4
	fakeControlIdle      = 30 * time.Second
	fakeControlReadChunk = 4096
)

// fakeControlRequest is one injected message. Unknown fields are refused.
type fakeControlRequest struct {
	AccountID       string               `json:"accountId"`
	ConversationRef string               `json:"conversationRef"`
	MessageRef      string               `json:"messageRef"`
	SenderRef       string               `json:"senderRef"`
	Text            string               `json:"text"`
	Attachments     []network.Attachment `json:"attachments"`
}

var errLineTooLong = errors.New("line too long")

// startFakeControl serves the control socket when PEPPY_CONNECTOR_FAKE_CONTROL names a path. It
// returns once the listener is bound; serving stops when ctx is cancelled.
func startFakeControl(ctx context.Context, network *fake.Network) error {
	path := os.Getenv(envFakeControl)
	if path == "" {
		return nil
	}
	listener, err := listenFakeControl(path)
	if err != nil {
		return err
	}
	log.Printf("fake control hook listening")
	go serveFakeControl(ctx, network, listener)
	return nil
}

// listenFakeControl binds a Unix socket at path with mode 0600. A stale socket left by an earlier
// run is replaced; any other file at path is refused.
func listenFakeControl(path string) (net.Listener, error) {
	if info, err := os.Lstat(path); err == nil {
		if info.Mode()&os.ModeSocket == 0 {
			return nil, errors.New("fake control path exists and is not a socket")
		}
		if err := os.Remove(path); err != nil {
			return nil, err
		}
	}
	listener, err := net.Listen("unix", path)
	if err != nil {
		return nil, err
	}
	if err := os.Chmod(path, 0o600); err != nil {
		_ = listener.Close()
		return nil, err
	}
	return listener, nil
}

// serveFakeControl accepts control connections until ctx is cancelled. Cancelling closes the
// listener and every open connection, then waits for their goroutines.
func serveFakeControl(ctx context.Context, network *fake.Network, listener net.Listener) {
	var wg sync.WaitGroup
	var mu sync.Mutex
	open := map[net.Conn]struct{}{}
	slots := make(chan struct{}, maxFakeControlConns)

	go func() {
		<-ctx.Done()
		_ = listener.Close()
		mu.Lock()
		for conn := range open {
			_ = conn.Close()
		}
		mu.Unlock()
	}()

	for {
		conn, err := listener.Accept()
		if err != nil {
			break
		}
		select {
		case slots <- struct{}{}:
		default:
			_, _ = conn.Write([]byte("error:too_many_connections\n"))
			_ = conn.Close()
			continue
		}
		mu.Lock()
		open[conn] = struct{}{}
		mu.Unlock()
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer func() {
				mu.Lock()
				delete(open, conn)
				mu.Unlock()
				_ = conn.Close()
				<-slots
			}()
			handleFakeControl(ctx, network, conn)
		}()
	}
	wg.Wait()
}

// handleFakeControl answers lines on one connection until it closes, a line is too long, or the
// connection is idle past the deadline.
func handleFakeControl(ctx context.Context, network *fake.Network, conn net.Conn) {
	reader := bufio.NewReaderSize(conn, fakeControlReadChunk)
	for {
		_ = conn.SetReadDeadline(time.Now().Add(fakeControlIdle))
		line, err := readBoundedLine(reader, maxFakeControlLine)
		if errors.Is(err, errLineTooLong) {
			_, _ = conn.Write([]byte("error:line_too_long\n"))
			return
		}
		if err != nil {
			return
		}
		reply := injectLine(ctx, network, line)
		if _, err := conn.Write([]byte(reply + "\n")); err != nil {
			return
		}
	}
}

// readBoundedLine returns the next line without its terminator. It fails with errLineTooLong as
// soon as the line exceeds limit bytes, without buffering the rest.
func readBoundedLine(reader *bufio.Reader, limit int) ([]byte, error) {
	var line []byte
	for {
		chunk, err := reader.ReadSlice('\n')
		line = append(line, chunk...)
		if len(line) > limit {
			return nil, errLineTooLong
		}
		if err == nil {
			return bytes.TrimRight(line[:len(line)-1], "\r"), nil
		}
		if errors.Is(err, bufio.ErrBufferFull) {
			continue
		}
		if errors.Is(err, io.EOF) && len(line) > 0 {
			return bytes.TrimRight(line, "\r"), nil
		}
		return nil, err
	}
}

// injectLine decodes one request strictly and injects it. It returns the reply line. The
// attachments are validated by the payload validators inside Inject.
func injectLine(ctx context.Context, network *fake.Network, line []byte) string {
	var req fakeControlRequest
	dec := json.NewDecoder(bytes.NewReader(line))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&req); err != nil {
		return "error:bad_json"
	}
	if _, err := dec.Token(); !errors.Is(err, io.EOF) {
		return "error:bad_json"
	}
	err := network.Inject(ctx, req.AccountID, fake.InboundMessage{
		MessageRef:      req.MessageRef,
		ConversationRef: req.ConversationRef,
		SenderRef:       req.SenderRef,
		Text:            req.Text,
		Attachments:     req.Attachments,
	})
	return fakeControlReply(err)
}

// fakeControlReply maps an Inject error to a reply code. The code names the rule, never the text.
func fakeControlReply(err error) string {
	switch {
	case err == nil:
		return "ok"
	case errors.Is(err, fake.ErrUnknownAccount):
		return "error:unknown_account"
	case errors.Is(err, fake.ErrBadInput):
		return "error:bad_input"
	case errors.Is(err, fake.ErrNotStarted):
		return "error:not_started"
	default:
		return "error:inject_failed"
	}
}
