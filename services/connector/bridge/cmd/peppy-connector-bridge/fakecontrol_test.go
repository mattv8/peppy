//go:build peppy_fakecontrol

package main

import (
	"bufio"
	"context"
	"crypto/rand"
	"encoding/json"
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/networks/fake"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
	"github.com/mattv8/peppy/services/connector/bridge/store"
)

// hostSink appends network events to the host store, as the server's session sink does.
type hostSink struct{ host store.HostDB }

func (s hostSink) LoginStep(context.Context, string, network.LoginStep) error { return nil }

func (s hostSink) AccountState(context.Context, network.AccountState) error { return nil }

func (s hostSink) Event(ctx context.Context, ev network.Event) error {
	_, err := s.host.AppendEvent(ctx, protocol.Event{
		Network:   ev.Network,
		AccountID: ev.AccountID,
		Kind:      string(ev.Kind),
		Payload:   ev.Payload,
	})
	return err
}

// controlRig is a started fake network with real encrypted stores, one signed-in account, and
// the control socket serving it.
type controlRig struct {
	host      store.HostDB
	accountID string
	socket    string
	done      chan struct{}
	cancel    context.CancelFunc
}

func newControlRig(t *testing.T) *controlRig {
	t.Helper()
	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel)

	stateDir, err := os.MkdirTemp("", "fcstate")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(stateDir) })
	key := make([]byte, 32)
	if _, err := rand.Read(key); err != nil {
		t.Fatal(err)
	}
	stores, err := openStores(stateDir, nil)(key)
	if err != nil {
		t.Fatalf("open stores: %v", err)
	}
	t.Cleanup(func() { _ = stores.Close() })

	net := fake.New()
	if err := net.Start(ctx, hostSink{stores.Host}, stores.Accounts); err != nil {
		t.Fatalf("Start: %v", err)
	}
	t.Cleanup(func() { _ = net.Stop(context.Background()) })
	loginID := uuid.NewString()
	if err := net.LoginStart(ctx, loginID, "qr"); err != nil {
		t.Fatalf("LoginStart: %v", err)
	}
	if err := net.LoginInput(ctx, loginID, nil); err != nil {
		t.Fatalf("LoginInput: %v", err)
	}

	dir, err := os.MkdirTemp("", "fcsock")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	socket := filepath.Join(dir, "c.sock")
	listener, err := listenFakeControl(socket)
	if err != nil {
		t.Fatalf("listenFakeControl: %v", err)
	}
	rig := &controlRig{host: stores.Host, accountID: "fake-" + loginID, socket: socket, done: make(chan struct{}), cancel: cancel}
	go func() {
		defer close(rig.done)
		serveFakeControl(ctx, net, listener)
	}()
	t.Cleanup(func() {
		cancel()
		<-rig.done
	})
	return rig
}

// exchange sends one line and returns the single reply line.
func (r *controlRig) exchange(t *testing.T, line string) string {
	t.Helper()
	conn, err := net.DialTimeout("unix", r.socket, 2*time.Second)
	if err != nil {
		t.Fatalf("dial control socket: %v", err)
	}
	defer conn.Close()
	_ = conn.SetDeadline(time.Now().Add(5 * time.Second))
	if _, err := conn.Write([]byte(line + "\n")); err != nil {
		t.Fatalf("write: %v", err)
	}
	reply, err := bufio.NewReader(conn).ReadString('\n')
	if err != nil {
		t.Fatalf("read reply: %v", err)
	}
	return strings.TrimSuffix(reply, "\n")
}

func (r *controlRig) injectLine(accountID, text string) string {
	body, _ := json.Marshal(map[string]string{
		"accountId":       accountID,
		"conversationRef": "chat-1",
		"messageRef":      "m-" + uuid.NewString(),
		"senderRef":       "alice",
		"text":            text,
	})
	return string(body)
}

// TestControlHookInjectsIntoHostStore drives the socket and observes the injected message in the
// host's encrypted event store.
func TestControlHookInjectsIntoHostStore(t *testing.T) {
	rig := newControlRig(t)
	ctx := context.Background()

	if got := rig.exchange(t, rig.injectLine(rig.accountID, "hello from the hook")); got != "ok" {
		t.Fatalf("reply = %q, want ok", got)
	}
	rows, err := rig.host.Pending(ctx, 0, 100)
	if err != nil {
		t.Fatalf("Pending: %v", err)
	}
	found := false
	for _, row := range rows {
		if row.Body.Kind != string(network.EventMessage) {
			continue
		}
		var payload network.MessagePayload
		if err := json.Unmarshal(row.Body.Payload, &payload); err != nil {
			t.Fatalf("payload: %v", err)
		}
		if payload.Text == "hello from the hook" && payload.Direction == network.DirectionIncoming && row.Body.AccountID == rig.accountID {
			found = true
		}
	}
	if !found {
		t.Fatalf("injected message not in host store: %d events", len(rows))
	}
}

// injectLineWithAttachments is injectLine with an attachments array added to the control JSON.
func (r *controlRig) injectLineWithAttachments(t *testing.T, attachments any) string {
	t.Helper()
	body, err := json.Marshal(map[string]any{
		"accountId":       r.accountID,
		"conversationRef": "chat-1",
		"messageRef":      "m-" + uuid.NewString(),
		"senderRef":       "alice",
		"text":            "with media",
		"attachments":     attachments,
	})
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	return string(body)
}

// hostMessages returns the message payloads in the host store for the rig's account.
func (r *controlRig) hostMessages(t *testing.T) []network.MessagePayload {
	t.Helper()
	rows, err := r.host.Pending(context.Background(), 0, 100)
	if err != nil {
		t.Fatalf("Pending: %v", err)
	}
	var out []network.MessagePayload
	for _, row := range rows {
		if row.Body.Kind != string(network.EventMessage) || row.Body.AccountID != r.accountID {
			continue
		}
		var payload network.MessagePayload
		if err := json.Unmarshal(row.Body.Payload, &payload); err != nil {
			t.Fatalf("payload: %v", err)
		}
		out = append(out, payload)
	}
	return out
}

// TestControlHookInjectsAttachments checks that the optional attachments array reaches the event.
func TestControlHookInjectsAttachments(t *testing.T) {
	rig := newControlRig(t)
	want := network.Attachment{Slot: 0, MediaRef: "media-1", MediaType: "image/png", Name: "fake.png", ByteSize: 67}
	line := rig.injectLineWithAttachments(t, []network.Attachment{want})

	if got := rig.exchange(t, line); got != "ok" {
		t.Fatalf("reply = %q, want ok", got)
	}
	messages := rig.hostMessages(t)
	if len(messages) != 1 {
		t.Fatalf("messages = %d, want 1", len(messages))
	}
	got := messages[0].Attachments
	if len(got) != 1 || got[0] != want {
		t.Fatalf("attachments = %+v, want [%+v]", got, want)
	}
}

// TestControlHookRejectsBadAttachments checks that invalid attachments are refused as bad input
// and nothing is stored.
func TestControlHookRejectsBadAttachments(t *testing.T) {
	rig := newControlRig(t)
	valid := network.Attachment{Slot: 0, MediaRef: "media-1", MediaType: "image/png", Name: "fake.png", ByteSize: 67}
	withSlot := func(a network.Attachment, slot int) network.Attachment { a.Slot = slot; return a }
	cases := map[string][]network.Attachment{
		"slot out of range": {withSlot(valid, 16)},
		"duplicate slot":    {valid, withSlot(valid, 0)},
		"name with slash":   {{Slot: 0, MediaRef: "media-1", MediaType: "image/png", Name: "a/b.png", ByteSize: 67}},
		"empty media ref":   {{Slot: 0, MediaRef: "", MediaType: "image/png", Name: "fake.png", ByteSize: 67}},
	}
	before := len(rig.hostMessages(t))
	for name, attachments := range cases {
		t.Run(name, func(t *testing.T) {
			if got := rig.exchange(t, rig.injectLineWithAttachments(t, attachments)); got != "error:bad_input" {
				t.Fatalf("reply = %q, want error:bad_input", got)
			}
		})
	}
	if after := len(rig.hostMessages(t)); after != before {
		t.Fatalf("rejected messages were stored: %d, want %d", after, before)
	}
}

// TestControlHookRejectsUnknownAttachmentField keeps the strict decoder for attachment objects.
func TestControlHookRejectsUnknownAttachmentField(t *testing.T) {
	rig := newControlRig(t)
	line := `{"accountId":"` + rig.accountID + `","conversationRef":"c","messageRef":"m","senderRef":"s","text":"hi",` +
		`"attachments":[{"slot":0,"mediaRef":"r","mediaType":"image/png","name":"a.png","byteSize":1,"extra":1}]}`
	if got := rig.exchange(t, line); got != "error:bad_json" {
		t.Fatalf("reply = %q, want error:bad_json", got)
	}
}

// TestControlHookReportsErrorCodes checks each refusal reply, and that the socket stays usable.
func TestControlHookReportsErrorCodes(t *testing.T) {
	rig := newControlRig(t)
	cases := map[string]struct{ line, want string }{
		"unknown account": {rig.injectLine("fake-missing", "hi"), "error:unknown_account"},
		"empty text":      {rig.injectLine(rig.accountID, ""), "error:bad_input"},
		"not json":        {"{not json", "error:bad_json"},
		"unknown field":   {`{"accountId":"a","extra":1}`, "error:bad_json"},
		"trailing data":   {rig.injectLine(rig.accountID, "hi") + "{}", "error:bad_json"},
	}
	for name, tc := range cases {
		t.Run(name, func(t *testing.T) {
			if got := rig.exchange(t, tc.line); got != tc.want {
				t.Fatalf("reply = %q, want %q", got, tc.want)
			}
		})
	}
}

func TestControlHookRefusesOverlongLine(t *testing.T) {
	rig := newControlRig(t)
	long := `{"text":"` + strings.Repeat("x", maxFakeControlLine) + `"}`
	if got := rig.exchange(t, long); got != "error:line_too_long" {
		t.Fatalf("reply = %q, want error:line_too_long", got)
	}
}

func TestControlSocketIsOwnerOnly(t *testing.T) {
	rig := newControlRig(t)
	info, err := os.Stat(rig.socket)
	if err != nil {
		t.Fatal(err)
	}
	if info.Mode().Perm() != 0o600 {
		t.Fatalf("socket mode = %v, want 0600", info.Mode().Perm())
	}
}

// Cancelling the context stops the hook: the socket is removed and serving returns.
func TestControlHookStopsOnCancel(t *testing.T) {
	rig := newControlRig(t)
	rig.cancel()
	select {
	case <-rig.done:
	case <-time.After(3 * time.Second):
		t.Fatal("control hook did not stop after cancel")
	}
	if _, err := os.Stat(rig.socket); !os.IsNotExist(err) {
		t.Fatalf("socket still present after stop: %v", err)
	}
}
