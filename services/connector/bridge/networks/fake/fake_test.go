package fake

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	_ "github.com/mutecomm/go-sqlcipher/v4"

	"github.com/google/uuid"
	"github.com/mattv8/peppy/services/connector/bridge/network"
)

// testStore is a plain-SQLite AccountStore for unit tests. The host's store encrypts; this
// one only needs the file lifecycle.
type testStore struct{ dir string }

func (s testStore) path(kind, id string) string {
	return filepath.Join(s.dir, kind+"-"+id+".db")
}

func (s testStore) OpenAccount(_ context.Context, _ string, accountID string) (*sql.DB, error) {
	return sql.Open("sqlite3", s.path("account", accountID))
}

func (s testStore) OpenPending(_ context.Context, _ string, loginID string) (*sql.DB, error) {
	return sql.Open("sqlite3", s.path("pending", loginID))
}

func (s testStore) PromotePending(_ context.Context, _ string, loginID, accountID string) error {
	return os.Rename(s.path("pending", loginID), s.path("account", accountID))
}

func (s testStore) DeleteAccount(_ context.Context, _ string, accountID string) error {
	return removeIfExists(s.path("account", accountID))
}

func (s testStore) DeletePending(_ context.Context, _ string, loginID string) error {
	return removeIfExists(s.path("pending", loginID))
}

func removeIfExists(path string) error {
	if err := os.Remove(path); err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return nil
}

// recordingSink records everything the fake emits, in order.
type recordingSink struct {
	mu     sync.Mutex
	steps  []network.LoginStep
	states []network.AccountState
	events []network.Event
	ready  chan struct{}
}

func newSink() *recordingSink {
	return &recordingSink{ready: make(chan struct{}, 64)}
}

func (s *recordingSink) LoginStep(_ context.Context, _ string, step network.LoginStep) error {
	s.mu.Lock()
	s.steps = append(s.steps, step)
	s.mu.Unlock()
	s.ready <- struct{}{}
	return nil
}

func (s *recordingSink) AccountState(_ context.Context, state network.AccountState) error {
	s.mu.Lock()
	s.states = append(s.states, state)
	s.mu.Unlock()
	return nil
}

func (s *recordingSink) Event(_ context.Context, ev network.Event) error {
	s.mu.Lock()
	s.events = append(s.events, ev)
	s.mu.Unlock()
	return nil
}

func (s *recordingSink) stepCount() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return len(s.steps)
}

func (s *recordingSink) lastStep(t *testing.T) network.LoginStep {
	t.Helper()
	s.mu.Lock()
	defer s.mu.Unlock()
	if len(s.steps) == 0 {
		t.Fatal("no login step recorded")
	}
	return s.steps[len(s.steps)-1]
}

func (s *recordingSink) lastState(t *testing.T) network.AccountState {
	t.Helper()
	s.mu.Lock()
	defer s.mu.Unlock()
	if len(s.states) == 0 {
		t.Fatal("no account state recorded")
	}
	return s.states[len(s.states)-1]
}

func startFake(t *testing.T, store network.AccountStore, sink network.EventSink, opts ...Option) *Network {
	t.Helper()
	n := New(opts...)
	if err := n.Start(context.Background(), sink, store); err != nil {
		t.Fatalf("Start: %v", err)
	}
	t.Cleanup(func() { _ = n.Stop(context.Background()) })
	return n
}

func newLoginID(t *testing.T) string {
	t.Helper()
	return uuid.NewString()
}

// signIn runs a qr login to completion and returns the account id.
func signIn(t *testing.T, n *Network, sink *recordingSink) string {
	t.Helper()
	loginID := newLoginID(t)
	if err := n.LoginStart(context.Background(), loginID, "qr"); err != nil {
		t.Fatalf("LoginStart: %v", err)
	}
	if err := n.LoginInput(context.Background(), loginID, nil); err != nil {
		t.Fatalf("LoginInput: %v", err)
	}
	return "fake-" + loginID
}

func TestDescriptorAdvertisesThreeFlowsAndSend(t *testing.T) {
	d := New().Descriptor()
	if d.ID != NetworkID || !d.SendSupported {
		t.Fatalf("descriptor = %+v", d)
	}
	if err := d.Validate(); err != nil {
		t.Fatalf("descriptor invalid: %v", err)
	}
	kinds := []network.LoginFlowKind{}
	for _, flow := range d.LoginFlows {
		kinds = append(kinds, flow.Kind)
	}
	want := []network.LoginFlowKind{network.LoginFlowQR, network.LoginFlowCode, network.LoginFlowInput}
	if len(kinds) != len(want) {
		t.Fatalf("kinds = %v", kinds)
	}
	for i := range want {
		if kinds[i] != want[i] {
			t.Fatalf("kinds = %v, want %v", kinds, want)
		}
	}
}

func TestStartRequiresSinkAndStore(t *testing.T) {
	if err := New().Start(context.Background(), nil, testStore{t.TempDir()}); err == nil {
		t.Fatal("Start without a sink succeeded")
	}
	if err := New().Start(context.Background(), newSink(), nil); err == nil {
		t.Fatal("Start without a store succeeded")
	}
}

func TestStartTwiceFails(t *testing.T) {
	n := startFake(t, testStore{t.TempDir()}, newSink())
	if err := n.Start(context.Background(), newSink(), testStore{t.TempDir()}); !errors.Is(err, ErrAlreadyStarted) {
		t.Fatalf("second Start = %v", err)
	}
}

func TestQRLoginCompletesOnInputAndPersistsAccount(t *testing.T) {
	dir := t.TempDir()
	store := testStore{dir}
	sink := newSink()
	n := startFake(t, store, sink)
	loginID := newLoginID(t)

	if err := n.LoginStart(context.Background(), loginID, "qr"); err != nil {
		t.Fatalf("LoginStart: %v", err)
	}
	if _, ok := sink.lastStep(t).(network.DisplayQR); !ok {
		t.Fatalf("first step = %T, want DisplayQR", sink.lastStep(t))
	}
	if err := n.LoginInput(context.Background(), loginID, map[string]string{}); err != nil {
		t.Fatalf("LoginInput: %v", err)
	}
	complete, ok := sink.lastStep(t).(network.Complete)
	if !ok || complete.AccountID != "fake-"+loginID {
		t.Fatalf("last step = %#v", sink.lastStep(t))
	}
	if st := sink.lastState(t); st.State != network.AccountConnected || st.AccountID != complete.AccountID {
		t.Fatalf("state = %+v", st)
	}
	if _, err := os.Stat(store.path("account", complete.AccountID)); err != nil {
		t.Fatalf("account store missing: %v", err)
	}

	// A new host session reloads the account list from the store and reports it connected.
	again := newSink()
	startFake(t, store, again)
	if got := again.lastState(t); got.AccountID != complete.AccountID || got.State != network.AccountConnected {
		t.Fatalf("reloaded state = %+v", got)
	}
}

func TestQRTimerCompletesWithoutInput(t *testing.T) {
	sink := newSink()
	n := startFake(t, testStore{t.TempDir()}, sink, WithQRCompleteAfter(5*time.Millisecond))
	loginID := newLoginID(t)
	if err := n.LoginStart(context.Background(), loginID, "qr"); err != nil {
		t.Fatalf("LoginStart: %v", err)
	}
	deadline := time.After(2 * time.Second)
	for {
		if _, ok := sink.lastStep(t).(network.Complete); ok {
			return
		}
		select {
		case <-sink.ready:
		case <-deadline:
			t.Fatal("QR timer never completed the login")
		case <-time.After(time.Millisecond):
		}
	}
}

func TestCodeFlowShowsPairingCodeThenCompletes(t *testing.T) {
	sink := newSink()
	n := startFake(t, testStore{t.TempDir()}, sink)
	loginID := newLoginID(t)
	if err := n.LoginStart(context.Background(), loginID, "code"); err != nil {
		t.Fatalf("LoginStart: %v", err)
	}
	code, ok := sink.lastStep(t).(network.DisplayCode)
	if !ok || code.Code != pairingCode {
		t.Fatalf("first step = %#v", sink.lastStep(t))
	}
	if err := n.LoginInput(context.Background(), loginID, nil); err != nil {
		t.Fatalf("LoginInput: %v", err)
	}
	if _, ok := sink.lastStep(t).(network.Complete); !ok {
		t.Fatalf("last step = %#v, want Complete", sink.lastStep(t))
	}
}

func TestInputFlowNeedsPhoneThenCompletes(t *testing.T) {
	sink := newSink()
	n := startFake(t, testStore{t.TempDir()}, sink)
	loginID := newLoginID(t)
	if err := n.LoginStart(context.Background(), loginID, "input"); err != nil {
		t.Fatalf("LoginStart: %v", err)
	}
	form, ok := sink.lastStep(t).(network.UserInput)
	if !ok || len(form.Fields) != 1 || form.Fields[0].ID != phoneField {
		t.Fatalf("first step = %#v", sink.lastStep(t))
	}
	if err := n.LoginInput(context.Background(), loginID, map[string]string{"code": "1"}); !errors.Is(err, ErrBadInput) {
		t.Fatalf("LoginInput without phone = %v", err)
	}
	if err := n.LoginInput(context.Background(), loginID, map[string]string{phoneField: "+15550100"}); err != nil {
		t.Fatalf("LoginInput: %v", err)
	}
	if _, ok := sink.lastStep(t).(network.Complete); !ok {
		t.Fatalf("last step = %#v, want Complete", sink.lastStep(t))
	}
}

func TestLoginCancelEmitsCancelledAndForgetsLogin(t *testing.T) {
	sink := newSink()
	n := startFake(t, testStore{t.TempDir()}, sink)
	loginID := newLoginID(t)
	if err := n.LoginStart(context.Background(), loginID, "qr"); err != nil {
		t.Fatalf("LoginStart: %v", err)
	}
	if err := n.LoginCancel(context.Background(), loginID); err != nil {
		t.Fatalf("LoginCancel: %v", err)
	}
	if _, ok := sink.lastStep(t).(network.Cancelled); !ok {
		t.Fatalf("last step = %#v, want Cancelled", sink.lastStep(t))
	}
	if err := n.LoginCancel(context.Background(), loginID); !errors.Is(err, ErrUnknownLogin) {
		t.Fatalf("second LoginCancel = %v", err)
	}
}

func TestLoginRefusesBadRequests(t *testing.T) {
	n := startFake(t, testStore{t.TempDir()}, newSink())
	ctx := context.Background()
	loginID := newLoginID(t)

	if err := n.LoginStart(ctx, "not-a-uuid", "qr"); err == nil {
		t.Fatal("non-UUID login id accepted")
	}
	if err := n.LoginStart(ctx, loginID, "sms"); !errors.Is(err, ErrUnsupportedFlow) {
		t.Fatalf("unknown flow = %v", err)
	}
	if err := n.LoginStart(ctx, loginID, "qr"); err != nil {
		t.Fatalf("LoginStart: %v", err)
	}
	if err := n.LoginStart(ctx, loginID, "qr"); !errors.Is(err, ErrLoginExists) {
		t.Fatalf("duplicate login = %v", err)
	}
	if err := n.LoginStart(ctx, newLoginID(t), "code"); err != nil {
		t.Fatalf("second login: %v", err)
	}
	if err := n.LoginStart(ctx, newLoginID(t), "input"); !errors.Is(err, ErrLoginLimit) {
		t.Fatalf("third active login = %v", err)
	}
	if err := n.LoginInput(ctx, newLoginID(t), nil); !errors.Is(err, ErrUnknownLogin) {
		t.Fatalf("input for unknown login = %v", err)
	}
	tooMany := map[string]string{}
	for i := 0; i <= 8; i++ {
		tooMany[string(rune('a'+i))] = "x"
	}
	if err := n.LoginInput(ctx, loginID, tooMany); !errors.Is(err, ErrBadInput) {
		t.Fatalf("nine fields = %v", err)
	}
	long := map[string]string{"a": string(bytes.Repeat([]byte("x"), 257))}
	if err := n.LoginInput(ctx, loginID, long); !errors.Is(err, ErrBadInput) {
		t.Fatalf("257-character value = %v", err)
	}
}

func TestSendEchoesWithDerivedRemoteID(t *testing.T) {
	sink := newSink()
	n := startFake(t, testStore{t.TempDir()}, sink)
	account := signIn(t, n, sink)
	requestID := uuid.NewString()
	req, err := network.NewSendRequest(requestID, NetworkID, account, "conv-1", "hello", "")
	if err != nil {
		t.Fatalf("NewSendRequest: %v", err)
	}

	result := n.Send(context.Background(), req)
	if result.Outcome != network.SendSent || result.RemoteID != "fake-"+requestID || result.RequestID != requestID {
		t.Fatalf("result = %+v", result)
	}
	if err := result.Validate(); err != nil {
		t.Fatalf("result invalid: %v", err)
	}
	sink.mu.Lock()
	last := sink.events[len(sink.events)-1]
	sink.mu.Unlock()
	var payload network.MessagePayload
	if err := json.Unmarshal(last.Payload, &payload); err != nil {
		t.Fatalf("payload: %v", err)
	}
	if last.Kind != network.EventMessage || payload.Direction != network.DirectionOutgoing || payload.Text != "hello" {
		t.Fatalf("event = %+v payload = %+v", last, payload)
	}
	if payload.RequestID != requestID || payload.MessageRef != "fake-"+requestID || payload.SenderRef != account {
		t.Fatalf("echo payload = %+v", payload)
	}
	if payload.Placeholder != network.PlaceholderNone || payload.Attachments == nil || len(payload.Attachments) != 0 {
		t.Fatalf("echo placeholder or attachments = %+v", payload)
	}
	if err := last.Validate(); err != nil {
		t.Fatalf("echo event invalid: %v", err)
	}
}

func TestSendFailsForUnknownAccountAndPause(t *testing.T) {
	sink := newSink()
	n := startFake(t, testStore{t.TempDir()}, sink)
	account := signIn(t, n, sink)
	ctx := context.Background()

	unknown, err := network.NewSendRequest(uuid.NewString(), NetworkID, "fake-missing", "conv", "hi", "")
	if err != nil {
		t.Fatalf("NewSendRequest: %v", err)
	}
	if got := n.Send(ctx, unknown); got.Outcome != network.SendFailed || got.ErrorCode != "unknown_account" {
		t.Fatalf("unknown account = %+v", got)
	}

	if err := n.Pause(ctx); err != nil {
		t.Fatalf("Pause: %v", err)
	}
	req, err := network.NewSendRequest(uuid.NewString(), NetworkID, account, "conv", "hi", "")
	if err != nil {
		t.Fatalf("NewSendRequest: %v", err)
	}
	if got := n.Send(ctx, req); got.Outcome != network.SendFailed || got.ErrorCode != "paused" {
		t.Fatalf("paused send = %+v", got)
	}
	if err := n.Resume(ctx); err != nil {
		t.Fatalf("Resume: %v", err)
	}
	if got := n.Send(ctx, req); got.Outcome != network.SendSent {
		t.Fatalf("resumed send = %+v", got)
	}
}

func TestSendRejectsInvalidRequestWithoutDTOConstructor(t *testing.T) {
	n := startFake(t, testStore{t.TempDir()}, newSink())
	got := n.Send(context.Background(), network.SendRequest{RequestID: "bad"})
	if got.Outcome != network.SendFailed || got.ErrorCode != "invalid_request" {
		t.Fatalf("invalid request = %+v", got)
	}
}

func TestInjectEmitsInboundMessage(t *testing.T) {
	sink := newSink()
	n := startFake(t, testStore{t.TempDir()}, sink)
	account := signIn(t, n, sink)
	msg := InboundMessage{MessageRef: "m1", ConversationRef: "conv-1", SenderRef: "alice", Text: "hi"}

	if err := n.Inject(context.Background(), account, msg); err != nil {
		t.Fatalf("Inject: %v", err)
	}
	sink.mu.Lock()
	last := sink.events[len(sink.events)-1]
	sink.mu.Unlock()
	var payload network.MessagePayload
	if err := json.Unmarshal(last.Payload, &payload); err != nil {
		t.Fatalf("payload: %v", err)
	}
	if payload.Direction != network.DirectionIncoming || payload.MessageRef != "m1" || payload.SenderRef != "alice" || payload.Text != "hi" {
		t.Fatalf("payload = %+v", payload)
	}
	if payload.SentAtMs <= 0 || payload.RequestID != "" || payload.Placeholder != network.PlaceholderNone {
		t.Fatalf("payload fields = %+v", payload)
	}
	if err := n.Inject(context.Background(), "fake-missing", msg); !errors.Is(err, ErrUnknownAccount) {
		t.Fatalf("Inject unknown account = %v", err)
	}
	if err := n.Inject(context.Background(), account, InboundMessage{MessageRef: "m2", ConversationRef: "c", SenderRef: "s"}); !errors.Is(err, ErrBadInput) {
		t.Fatalf("empty text = %v", err)
	}
}

// conversationEvents returns the conversation events the sink has seen, in order.
func (s *recordingSink) conversationEvents() []network.Event {
	s.mu.Lock()
	defer s.mu.Unlock()
	var out []network.Event
	for _, ev := range s.events {
		if ev.Kind == network.EventConversation {
			out = append(out, ev)
		}
	}
	return out
}

func TestConversationEventPrecedesFirstMessageOnly(t *testing.T) {
	sink := newSink()
	n := startFake(t, testStore{t.TempDir()}, sink)
	account := signIn(t, n, sink)
	ctx := context.Background()

	msg := func(ref, conv string) InboundMessage {
		return InboundMessage{MessageRef: ref, ConversationRef: conv, SenderRef: "alice", Text: "hi"}
	}
	for _, m := range []InboundMessage{msg("m1", "conv-a"), msg("m2", "conv-a"), msg("m3", "conv-b")} {
		if err := n.Inject(ctx, account, m); err != nil {
			t.Fatalf("Inject %s: %v", m.MessageRef, err)
		}
	}
	req, err := network.NewSendRequest(uuid.NewString(), NetworkID, account, "conv-a", "reply", "")
	if err != nil {
		t.Fatalf("NewSendRequest: %v", err)
	}
	if got := n.Send(ctx, req); got.Outcome != network.SendSent {
		t.Fatalf("Send = %+v", got)
	}

	convs := sink.conversationEvents()
	if len(convs) != 2 {
		t.Fatalf("conversation events = %d, want 2 (one per conversation)", len(convs))
	}
	var first network.ConversationPayload
	if err := json.Unmarshal(convs[0].Payload, &first); err != nil {
		t.Fatalf("conversation payload: %v", err)
	}
	if first.ConversationRef != "conv-a" || first.Type != network.ConversationDirect || len(first.Participants) != 1 || first.Participants[0].Ref != "alice" {
		t.Fatalf("first conversation = %+v", first)
	}

	// Every message must follow the conversation event for its conversation.
	announced := map[string]bool{}
	sink.mu.Lock()
	defer sink.mu.Unlock()
	for i, ev := range sink.events {
		if err := ev.Validate(); err != nil {
			t.Fatalf("event %d invalid: %v", i, err)
		}
		var ref struct {
			ConversationRef string `json:"conversationRef"`
		}
		if err := json.Unmarshal(ev.Payload, &ref); err != nil {
			t.Fatalf("event %d payload: %v", i, err)
		}
		switch ev.Kind {
		case network.EventConversation:
			announced[ref.ConversationRef] = true
		case network.EventMessage:
			if !announced[ref.ConversationRef] {
				t.Fatalf("event %d: message in %q before its conversation event", i, ref.ConversationRef)
			}
		}
	}
}

type chunkSink struct{ chunks [][]byte }

func (c *chunkSink) WriteChunk(_ context.Context, data []byte) error {
	c.chunks = append(c.chunks, data)
	return nil
}

func TestFetchMediaStreamsFixedPNGWithinCap(t *testing.T) {
	sink := newSink()
	n := startFake(t, testStore{t.TempDir()}, sink)
	account := signIn(t, n, sink)
	media := &chunkSink{}
	req, err := network.NewMediaRequest(uuid.NewString(), NetworkID, account, "media-1", 1<<20)
	if err != nil {
		t.Fatalf("NewMediaRequest: %v", err)
	}
	if err := n.FetchMedia(context.Background(), req, media); err != nil {
		t.Fatalf("FetchMedia: %v", err)
	}
	if len(media.chunks) != 1 || !bytes.Equal(media.chunks[0], fixedPNG) {
		t.Fatalf("chunks = %d", len(media.chunks))
	}
	if !bytes.HasPrefix(media.chunks[0], []byte("\x89PNG\r\n\x1a\n")) {
		t.Fatal("fixed media is not a PNG")
	}

	small, err := network.NewMediaRequest(uuid.NewString(), NetworkID, account, "media-1", 8)
	if err != nil {
		t.Fatalf("NewMediaRequest: %v", err)
	}
	if err := n.FetchMedia(context.Background(), small, &chunkSink{}); !errors.Is(err, ErrMediaTooLarge) {
		t.Fatalf("cap of 8 bytes = %v", err)
	}
}

func TestPauseAndResumeReportAccountStates(t *testing.T) {
	sink := newSink()
	n := startFake(t, testStore{t.TempDir()}, sink)
	account := signIn(t, n, sink)
	ctx := context.Background()

	if err := n.Pause(ctx); err != nil {
		t.Fatalf("Pause: %v", err)
	}
	if got := sink.lastState(t); got.AccountID != account || got.State != network.AccountPaused {
		t.Fatalf("paused state = %+v", got)
	}
	if err := n.Resume(ctx); err != nil {
		t.Fatalf("Resume: %v", err)
	}
	if got := sink.lastState(t); got.State != network.AccountConnected {
		t.Fatalf("resumed state = %+v", got)
	}
}

func TestLogoutErasesAccountAndReportsLoggedOut(t *testing.T) {
	dir := t.TempDir()
	store := testStore{dir}
	sink := newSink()
	n := startFake(t, store, sink)
	account := signIn(t, n, sink)
	ctx := context.Background()

	if err := n.Logout(ctx, account); err != nil {
		t.Fatalf("Logout: %v", err)
	}
	if got := sink.lastState(t); got.State != network.AccountLoggedOut || got.AccountID != account {
		t.Fatalf("logout state = %+v", got)
	}
	if _, err := os.Stat(store.path("account", account)); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("account store still present: %v", err)
	}
	if err := n.Logout(ctx, account); !errors.Is(err, ErrUnknownAccount) {
		t.Fatalf("second Logout = %v", err)
	}
	if err := n.Stop(ctx); err != nil {
		t.Fatalf("Stop: %v", err)
	}
	reloaded := newSink()
	startFake(t, store, reloaded)
	if len(reloaded.states) != 0 {
		t.Fatalf("logged-out account reloaded: %+v", reloaded.states)
	}
}

func TestStopIsIdempotentAndBlocksFurtherCalls(t *testing.T) {
	n := startFake(t, testStore{t.TempDir()}, newSink())
	ctx := context.Background()
	if err := n.Stop(ctx); err != nil {
		t.Fatalf("Stop: %v", err)
	}
	if err := n.Stop(ctx); err != nil {
		t.Fatalf("second Stop: %v", err)
	}
	if err := n.LoginStart(ctx, newLoginID(t), "qr"); !errors.Is(err, ErrNotStarted) {
		t.Fatalf("LoginStart after Stop = %v", err)
	}
	if err := n.Pause(ctx); !errors.Is(err, ErrNotStarted) {
		t.Fatalf("Pause after Stop = %v", err)
	}
}

func TestFakeRunsThroughScopedWrappers(t *testing.T) {
	store := testStore{t.TempDir()}
	sink := newSink()
	scopedSink, scopedStore := network.Scope(NetworkID, sink, store)
	n := startFake(t, scopedStore, scopedSink)
	loginID := newLoginID(t)
	ctx := context.Background()

	if err := n.LoginStart(ctx, loginID, "qr"); err != nil {
		t.Fatalf("LoginStart through scope: %v", err)
	}
	if err := n.LoginInput(ctx, loginID, nil); err != nil {
		t.Fatalf("LoginInput through scope: %v", err)
	}
	accountID := "fake-" + loginID
	if got := sink.lastState(t); got.AccountID != accountID || got.State != network.AccountConnected {
		t.Fatalf("state through scope = %+v", got)
	}
	if err := n.Logout(ctx, accountID); err != nil {
		t.Fatalf("Logout through scope: %v", err)
	}
	if got := sink.lastState(t); got.AccountID != accountID || got.State != network.AccountLoggedOut {
		t.Fatalf("logout state through scope = %+v", got)
	}
}
