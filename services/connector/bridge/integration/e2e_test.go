//go:build linux

package integration

import (
	"bytes"
	"context"
	"encoding/base64"
	"os"
	"path/filepath"
	"slices"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/plugin/host"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// fakePNG is the object networks/fake serves from FetchMedia. The fake keeps it unexported, so
// the test carries the same bytes.
const fakePNGBase64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="

// TestHelloListsPluginNetwork: the network list comes from the plugin process's descriptor.
func TestHelloListsPluginNetwork(t *testing.T) {
	b := newBridge(t)
	b.start(t)
	w := b.connect(nil)

	if w.hello.BridgeVersion != "test" {
		t.Fatalf("bridge version %q", w.hello.BridgeVersion)
	}
	if len(w.hello.Networks) != 1 {
		t.Fatalf("hello_ok lists %d networks, want 1", len(w.hello.Networks))
	}
	got := w.hello.Networks[0]
	if got.ID != fakeNetwork || got.Name != "Fake network" || !got.SendSupported {
		t.Fatalf("descriptor %+v", got)
	}
	want := []protocol.LoginFlow{
		{ID: "qr", Label: "QR code", Kind: "qr"},
		{ID: "code", Label: "Pairing code", Kind: "code"},
		{ID: "input", Label: "Phone number", Kind: "input"},
	}
	if !slices.Equal(got.LoginFlows, want) {
		t.Fatalf("login flows %+v, want %+v", got.LoginFlows, want)
	}
}

// TestQRLoginCompletesIntoPluginAccountDir: the login's steps, the connected state, and the
// account files under the plugin's accounts directory, never in the state root.
func TestQRLoginCompletesIntoPluginAccountDir(t *testing.T) {
	b := newBridge(t)
	b.start(t)
	w := b.connect(nil)

	accountID := loginFake(t, w)

	accounts := b.accountsDir()
	if !fileExists(t, filepath.Join(accounts, dbFile("account", fakeNetwork, accountID))) {
		t.Fatalf("no account database for %s under %s", accountID, accounts)
	}
	if !fileExists(t, filepath.Join(accounts, dbFile("account", fakeNetwork, "_index"))) {
		t.Fatal("no index database under the plugin accounts directory")
	}
	for _, pattern := range []string{"account-*", "pending-*"} {
		matches, err := filepath.Glob(filepath.Join(b.state, pattern))
		if err != nil {
			t.Fatal(err)
		}
		if len(matches) != 0 {
			t.Fatalf("account files in the state root: %v", matches)
		}
	}
	pending, err := filepath.Glob(filepath.Join(accounts, "pending-*"))
	if err != nil {
		t.Fatal(err)
	}
	if len(pending) != 0 {
		t.Fatalf("a finished login left pending files: %v", pending)
	}
}

// TestEventsDeliverAckAndNoRedelivery: events reach the worker; acknowledged events are not
// sent again on reconnect; unacknowledged events are (the control for the first claim).
func TestEventsDeliverAckAndNoRedelivery(t *testing.T) {
	b := newBridge(t)
	b.start(t)
	w := b.connect(nil)
	account := loginFake(t, w)

	if res := sendText(t, w, account, "chat-1", "first"); res.Outcome != "sent" {
		t.Fatalf("send outcome %q", res.Outcome)
	}
	first := gather[protocol.Event](w, time.Second, nil)
	if len(first) == 0 {
		t.Fatal("no event after a send")
	}
	if !hasKind(first, "message") {
		t.Fatalf("no message event among %d events", len(first))
	}
	acked := ackAll(w, first)
	b.endSession(w)

	// Session B: the acknowledged events do not come back.
	w = b.connect(&acked)
	if replayed := gather[protocol.Event](w, time.Second, nil); len(replayed) != 0 {
		t.Fatalf("%d acknowledged events were redelivered", len(replayed))
	}
	if res := sendText(t, w, account, "chat-1", "second"); res.Outcome != "sent" {
		t.Fatalf("second send outcome %q", res.Outcome)
	}
	unacked := gather[protocol.Event](w, time.Second, nil)
	if len(unacked) == 0 {
		t.Fatal("no event after the second send")
	}
	b.endSession(w)

	// Session C: the events left unacknowledged in session B come back, in order.
	w = b.connect(&acked)
	redelivered := gather[protocol.Event](w, 2*time.Second, nil)
	if !slices.Equal(seqsOf(redelivered), seqsOf(unacked)) {
		t.Fatalf("redelivered seqs %v, want the unacknowledged seqs %v", seqsOf(redelivered), seqsOf(unacked))
	}
	acked = ackAll(w, redelivered)
	b.endSession(w)

	// Session D: nothing is left to deliver.
	w = b.connect(&acked)
	if replayed := gather[protocol.Event](w, time.Second, nil); len(replayed) != 0 {
		t.Fatalf("%d events after everything was acknowledged", len(replayed))
	}
}

// ackAll acknowledges every event and returns the highest sequence acknowledged.
func ackAll(w *worker, events []framed[protocol.Event]) protocol.DecimalU64 {
	var highest protocol.DecimalU64
	for _, ev := range events {
		w.reply(ev.frame.ID, protocol.Ack{Seq: ev.body.Seq})
		highest = max(highest, ev.body.Seq)
	}
	return highest
}

func seqsOf(events []framed[protocol.Event]) []protocol.DecimalU64 {
	seqs := make([]protocol.DecimalU64, 0, len(events))
	for _, ev := range events {
		seqs = append(seqs, ev.body.Seq)
	}
	return seqs
}

func hasKind(events []framed[protocol.Event], kind string) bool {
	for _, ev := range events {
		if ev.body.Kind == kind {
			return true
		}
	}
	return false
}

// TestSendReturnsSent: a send reaches the fake and comes back as sent with its remote id.
func TestSendReturnsSent(t *testing.T) {
	b := newBridge(t)
	b.start(t)
	w := b.connect(nil)
	account := loginFake(t, w)

	requestID := newID()
	frameID := w.send(protocol.Send{
		RequestID:       requestID,
		Network:         fakeNetwork,
		AccountID:       account,
		ConversationRef: "chat-1",
		Text:            "hello",
	})
	result := await(w, replyTo[protocol.SendResult](frameID)).body
	if result.Outcome != "sent" {
		t.Fatalf("outcome %q, error %v", result.Outcome, result.ErrorCode)
	}
	if result.RemoteID == nil || *result.RemoteID != "fake-"+string(requestID) {
		t.Fatalf("remote id %v", result.RemoteID)
	}
}

// TestMediaFetchStreamsObject: media_chunk frames carry the fake's bytes in order, then Last.
func TestMediaFetchStreamsObject(t *testing.T) {
	b := newBridge(t)
	b.start(t)
	w := b.connect(nil)
	account := loginFake(t, w)

	want, err := base64.StdEncoding.DecodeString(fakePNGBase64)
	if err != nil {
		t.Fatal(err)
	}
	fetchID := newID()
	w.send(protocol.MediaFetch{
		FetchID:   fetchID,
		Network:   fakeNetwork,
		AccountID: account,
		MediaRef:  "media-1",
		MaxBytes:  1 << 20,
	})
	var got []byte
	for {
		chunk := await(w, func(f framed[protocol.MediaChunk]) bool { return f.body.FetchID == fetchID }).body
		if chunk.Offset != uint64(len(got)) {
			t.Fatalf("chunk at offset %d, want %d", chunk.Offset, len(got))
		}
		data, err := base64.StdEncoding.DecodeString(chunk.DataBase64)
		if err != nil {
			t.Fatal(err)
		}
		if chunk.Last {
			if len(data) != 0 {
				t.Fatal("the Last chunk carries data")
			}
			break
		}
		got = append(got, data...)
	}
	if !bytes.Equal(got, want) {
		t.Fatalf("streamed %d bytes, want the fake's %d bytes", len(got), len(want))
	}
}

// TestLogoutPurgesAccountFiles: logout reports logged_out, and the account's database files are
// gone from the plugin's accounts directory. The index database stays.
func TestLogoutPurgesAccountFiles(t *testing.T) {
	b := newBridge(t)
	b.start(t)
	w := b.connect(nil)
	account := loginFake(t, w)
	accountFile := filepath.Join(b.accountsDir(), dbFile("account", fakeNetwork, account))
	if !fileExists(t, accountFile) {
		t.Fatal("no account database before logout")
	}

	w.send(protocol.Logout{Network: fakeNetwork, AccountID: account})
	state := await(w, forAccount(account)).body
	if state.State != "logged_out" {
		t.Fatalf("state %q after logout, want logged_out", state.State)
	}
	left, err := filepath.Glob(accountFile + "*")
	if err != nil {
		t.Fatal(err)
	}
	if len(left) != 0 {
		t.Fatalf("account files survived logout: %v", left)
	}
	if !fileExists(t, filepath.Join(b.accountsDir(), dbFile("account", fakeNetwork, "_index"))) {
		t.Fatal("logout removed the index database")
	}
}

// TestCrashMidLoginFailsStepAndRestarts: SIGKILL on the plugin during a login fails that login
// with plugin_exited; the bridge launches a new process, and a new login works in the same session.
func TestCrashMidLoginFailsStepAndRestarts(t *testing.T) {
	b := newBridge(t)
	b.start(t)
	w := b.connect(nil)

	loginID := newID()
	w.send(protocol.LoginStart{LoginID: loginID, Network: fakeNetwork, Flow: fakeQRFlow})
	first := await[protocol.LoginStepFrame](w, forLogin(loginID))
	if _, ok := first.body.Step.(protocol.DisplayQR); !ok {
		t.Fatalf("first login step %T, want display_qr", first.body.Step)
	}

	old := b.currentPlugin()
	kill(t, old)
	failed := await[protocol.LoginStepFrame](w, forLogin(loginID))
	step, ok := failed.body.Step.(protocol.Failed)
	if !ok || step.Code != "plugin_exited" {
		t.Fatalf("login step after the crash is %#v, want failed with plugin_exited", failed.body.Step)
	}

	fresh := b.waitNewPlugin(old)
	if fresh == old {
		t.Fatal("the restarted plugin has the old pid")
	}
	time.Sleep(settleTime)
	loginFake(t, w)
}

// TestSessionEndLaunchesFreshProcess: ending the session ends its process; the next session runs
// on a new one, which lists the network and still sends.
func TestSessionEndLaunchesFreshProcess(t *testing.T) {
	b := newBridge(t)
	b.start(t)
	w := b.connect(nil)
	account := loginFake(t, w)
	old := b.currentPlugin()

	fresh := b.endSession(w)
	if fresh == old {
		t.Fatalf("session end kept process %d", old)
	}

	w2 := b.connect(nil)
	if len(w2.hello.Networks) != 1 || w2.hello.Networks[0].ID != fakeNetwork {
		t.Fatalf("the next session lists %+v", w2.hello.Networks)
	}
	if now := b.currentPlugin(); now != fresh {
		t.Fatalf("the next session runs process %d, want the fresh %d", now, fresh)
	}
	if res := sendText(t, w2, account, "chat-1", "after restart"); res.Outcome != "sent" {
		t.Fatalf("send in the next session: %q", res.Outcome)
	}
}

// TestPluginLoginLeavesOldHostIndex: current login and logout do not modify old host files.
func TestPluginLoginLeavesOldHostIndex(t *testing.T) {
	b := newBridge(t)
	b.seedLegacyIndex(map[string]string{"fake-legacy": "Legacy account"})
	legacy := filepath.Join(b.state, dbFile("account", fakeNetwork, "_index"))
	if !fileExists(t, legacy) {
		t.Fatal("the legacy index was not written")
	}
	oldFiles := make(map[string][]byte)
	for _, suffix := range []string{"", "-wal", "-shm", "-journal"} {
		path := legacy + suffix
		if suffix != "" {
			if err := os.WriteFile(path, []byte("old host sidecar "+suffix), 0o600); err != nil {
				t.Fatal(err)
			}
		}
		data, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		oldFiles[path] = data
	}

	b.start(t)
	w := b.connect(nil)
	account := loginFake(t, w)
	accountFile := filepath.Join(b.accountsDir(), dbFile("account", fakeNetwork, account))
	if !fileExists(t, accountFile) {
		t.Fatal("login did not promote the plugin account")
	}
	if !fileExists(t, filepath.Join(b.accountsDir(), dbFile("account", fakeNetwork, "_index"))) {
		t.Fatal("login did not create the plugin index")
	}
	w.send(protocol.Logout{Network: fakeNetwork, AccountID: account})
	if state := await(w, forAccount(account)).body; state.State != "logged_out" {
		t.Fatalf("state %q after logout, want logged_out", state.State)
	}
	if fileExists(t, accountFile) {
		t.Fatal("plugin account survived logout")
	}
	for path, want := range oldFiles {
		got, err := os.ReadFile(path)
		if err != nil || !bytes.Equal(got, want) {
			t.Fatalf("old host file %s changed: %v", path, err)
		}
	}
}

// TestNoPluginsFileIsNilHost: without a plugins file the host is nil and starts nothing.
func TestNoPluginsFileIsNilHost(t *testing.T) {
	dir := t.TempDir()
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	h, err := host.New(context.Background(), host.Options{
		PluginDir:   dir,
		PluginsFile: filepath.Join(dir, "plugins.json"),
		StateDir:    t.TempDir(),
		Executable:  exe,
		Logf:        t.Logf,
	})
	if err != nil {
		t.Fatalf("host.New: %v", err)
	}
	if h != nil {
		t.Fatal("host.New returned a host without a plugins file")
	}
}
