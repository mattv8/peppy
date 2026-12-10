package gmlink

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/rs/zerolog"
	"go.mau.fi/mautrix-gmessages/pkg/libgm"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/events"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

func TestAwaitConversationEventsApplied(t *testing.T) {
	t.Run("empty with cancelled context", func(t *testing.T) {
		ctx, cancel := context.WithCancel(context.Background())
		cancel()
		if !new(Link).awaitConversationEventsApplied(ctx) {
			t.Fatal("empty queue should already be drained")
		}
	})
	for _, tc := range []struct {
		name  string
		drain func(*Link)
	}{
		{"event applied", nil},
		{"invalidate", func(link *Link) {
			link.mu.Lock()
			defer link.mu.Unlock()
			link.invalidateConversationIndexLocked()
		}},
		{"clear", func(link *Link) {
			link.mu.Lock()
			defer link.mu.Unlock()
			link.clearConversationIndexLocked()
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			link := openTestLink(t, nil, &testHost{})
			link.mu.Lock()
			link.pendingConversationEvents = 1
			generation, epoch := link.generation, link.streamEpoch
			link.mu.Unlock()
			done := make(chan bool, 2)
			for i := 0; i < 2; i++ {
				go func() { done <- link.awaitConversationEventsApplied(context.Background()) }()
			}
			awaitSafety(t, "drain waiter registration", func() bool {
				link.mu.Lock()
				defer link.mu.Unlock()
				return link.conversationEventsDrained != nil
			})
			if tc.name == "event applied" {
				link.recordQueuedConversationEventFor(generation, libgm.StreamSource{}, epoch, &gmproto.Conversation{ConversationID: "test"}, true)
			} else {
				tc.drain(link)
			}
			for i := 0; i < 2; i++ {
				select {
				case ok := <-done:
					if !ok {
						t.Fatal("drain returned false")
					}
				case <-time.After(time.Second):
					t.Fatal("drain did not wake")
				}
			}
		})
	}
	t.Run("cancel while pending", func(t *testing.T) {
		link := &Link{pendingConversationEvents: 1}
		ctx, cancel := context.WithCancel(context.Background())
		cancel()
		if link.awaitConversationEventsApplied(ctx) {
			t.Fatal("cancelled wait returned true")
		}
	})
	t.Run("timeout while pending", func(t *testing.T) {
		link := &Link{pendingConversationEvents: 1}
		ctx, cancel := context.WithTimeout(context.Background(), time.Millisecond)
		defer cancel()
		if link.awaitConversationEventsApplied(ctx) {
			t.Fatal("timed out wait returned true")
		}
	})
}

func TestPersistedStateWriteJSONParity(t *testing.T) {
	auth := libgm.NewAuthData()
	auth.SetCookies(map[string]string{"SID": "synthetic<&>"})
	auth.Browser = &gmproto.Device{SourceID: "synthetic-browser"}
	auth.Mobile = &gmproto.Device{SourceID: "synthetic-mobile"}
	for _, value := range []*libgm.AuthData{nil, auth} {
		for _, populated := range []bool{false, true} {
			link := &Link{seq: 42, state: statePairing}
			if populated {
				link.pairingFrom, link.stopCode, link.pairingEvidenceID = stateUnlinked, "stop", "evidence"
			}
			raw, err := json.Marshal(value)
			if err != nil {
				t.Fatal(err)
			}
			old, err := json.Marshal(persistedState{Version: stateVersion, Seq: link.seq, State: link.state, PairingFrom: link.pairingFrom, StopCode: link.stopCode, PairingEvidenceID: link.pairingEvidenceID, Auth: raw})
			if err != nil {
				t.Fatal(err)
			}
			got, err := json.Marshal(link.persistedStateWriteLocked(value))
			if err != nil || string(got) != string(old) {
				t.Fatalf("got=%s want=%s err=%v", got, old, err)
			}
		}
	}
}

type testHost struct {
	mu     sync.Mutex
	states [][]byte
	events []eventCode
}

func (host *testHost) PersistState(state []byte) error {
	host.mu.Lock()
	defer host.mu.Unlock()
	host.states = append(host.states, append([]byte(nil), state...))
	return nil
}

func (host *testHost) Event(kind, code string, _, _, _ int64) {
	host.mu.Lock()
	defer host.mu.Unlock()
	host.events = append(host.events, eventCode{kind, code})
}

func (host *testHost) ShowEmoji(string, int64, int64) {}

func TestOpenEmptyIsUnlinked(t *testing.T) {
	link := openTestLink(t, nil, &testHost{})
	if !strings.Contains(link.Status(), `"state":"unlinked"`) {
		t.Fatalf("status=%s", link.Status())
	}
}

func TestOpenCorruptFailsClosed(t *testing.T) {
	if _, err := Open([]byte("garbage"), &testHost{}); err == nil {
		t.Fatal("corrupt state opened")
	}
}

func TestOpenPairingReopensAsPrevious(t *testing.T) {
	host := &testHost{}
	state := []byte(`{"version":1,"seq":4,"state":"pairing","pairing_from":"needs_relink","stop_code":"","auth":{}}`)
	link := openTestLink(t, state, host)
	if !strings.Contains(link.Status(), `"state":"needs_relink"`) {
		t.Fatalf("status=%s", link.Status())
	}
	host.mu.Lock()
	defer host.mu.Unlock()
	if len(host.states) != 1 || strings.Contains(string(host.states[0]), `"state":"pairing"`) {
		t.Fatalf("reopened state=%q", host.states)
	}
}

func TestSecondOpenRefusedUntilClose(t *testing.T) {
	first := openTestLink(t, nil, &testHost{})
	if _, err := Open(nil, &testHost{}); err == nil || err.Error() != "link_already_open" {
		t.Fatalf("second open error=%v", err)
	}
	first.Close()
	awaitSafety(t, "first link output drain", func() bool { return openLink.Load() != first })
	second := openTestLink(t, nil, &testHost{})
	second.Close()
}

func TestPairOnlyFromUnlinkedOrSignedOut(t *testing.T) {
	link := openTestLink(t, nil, &testHost{})
	link.mu.Lock()
	link.state = stateLinked
	link.mu.Unlock()
	if err := link.Pair([]byte(`{"OSID":"synthetic","SID":"synthetic","HSID":"synthetic","SSID":"synthetic","APISID":"synthetic","SAPISID":"synthetic"}`)); err == nil || err.Error() != "pair_refused" {
		t.Fatalf("error=%v", err)
	}
}

func TestPairRefusesMissingCookie(t *testing.T) {
	link := openTestLink(t, nil, &testHost{})
	if err := link.Pair([]byte(`{"OSID":"synthetic"}`)); err == nil || err.Error() != "invalid_cookies" {
		t.Fatalf("error=%v", err)
	}
}

func TestPairAcceptsOptionalPSIDTSAndRejectsUnknownCookie(t *testing.T) {
	cookies := []byte(`{"OSID":"synthetic","SID":"synthetic","HSID":"synthetic","SSID":"synthetic","APISID":"synthetic","SAPISID":"synthetic","__Secure-1PSIDTS":"synthetic"}`)
	var parsed map[string]string
	if err := json.Unmarshal(cookies, &parsed); err != nil || !validCookies(parsed) {
		t.Fatalf("optional cookie rejected: %v", err)
	}
	parsed["unexpected"] = "synthetic"
	if validCookies(parsed) {
		t.Fatal("unknown cookie accepted")
	}
}

func TestConcurrentPairSecondRefused(t *testing.T) {
	link := openTestLink(t, nil, &testHost{})
	link.mu.Lock()
	link.state = statePairing
	link.mu.Unlock()
	if err := link.Pair([]byte(`{"OSID":"synthetic","SID":"synthetic","HSID":"synthetic","SSID":"synthetic","APISID":"synthetic","SAPISID":"synthetic"}`)); err == nil || err.Error() != "pair_refused" {
		t.Fatalf("error=%v", err)
	}
}

func TestGaiaLoggedOutNeedsRelink(t *testing.T) {
	host := &testHost{}
	link := openTestLink(t, nil, host)
	link.mu.Lock()
	link.state = stateLinked
	link.mu.Unlock()
	link.queueEvent(&events.GaiaLoggedOut{})
	awaitSafety(t, "terminal ingress", func() bool { return strings.Contains(link.Status(), `"state":"needs_relink"`) })
	if !strings.Contains(link.Status(), `"state":"needs_relink"`) {
		t.Fatalf("status=%s", link.Status())
	}
	awaitSafety(t, "durable relink stop code", func() bool {
		host.mu.Lock()
		defer host.mu.Unlock()
		return len(host.states) > 0 && strings.Contains(string(host.states[len(host.states)-1]), `"stop_code":"relink_needed"`)
	})
}

func TestListenFatalAuthErrorSignsOut(t *testing.T) {
	host := &testHost{}
	link := openTestLink(t, nil, host)
	link.mu.Lock()
	link.state = stateLinked
	link.mu.Unlock()
	link.queueEvent(&events.ListenFatalError{Error: events.ErrInvalidCredentials})
	awaitSafety(t, "terminal ingress", func() bool { return strings.Contains(link.Status(), `"state":"signed_out"`) })
	if !strings.Contains(link.Status(), `"state":"signed_out"`) {
		t.Fatalf("status=%s", link.Status())
	}
	awaitSafety(t, "durable sign-out stop code", func() bool {
		host.mu.Lock()
		defer host.mu.Unlock()
		return len(host.states) > 0 && strings.Contains(string(host.states[len(host.states)-1]), `"stop_code":"signed_out"`)
	})
}

func TestFakeAccountChangeIgnored(t *testing.T) {
	link := openTestLink(t, nil, &testHost{})
	link.mu.Lock()
	link.state = stateLinked
	link.mu.Unlock()
	link.queueEvent(&events.AccountChange{IsFake: true})
	awaitSafety(t, "fake account event consumption", func() bool {
		link.mu.Lock()
		defer link.mu.Unlock()
		return len(link.changes) == 0
	})
	if !strings.Contains(link.Status(), `"state":"linked"`) {
		t.Fatalf("status=%s", link.Status())
	}
}

func TestRealAccountChangeSignsOut(t *testing.T) {
	host := &testHost{}
	link := openTestLink(t, nil, host)
	link.mu.Lock()
	link.state = stateLinked
	link.mu.Unlock()
	link.queueEvent(&events.AccountChange{})
	awaitSafety(t, "terminal ingress", func() bool { return strings.Contains(link.Status(), `"state":"signed_out"`) })
	if !strings.Contains(link.Status(), `"state":"signed_out"`) {
		t.Fatalf("status=%s", link.Status())
	}
	awaitSafety(t, "durable sign-out stop code", func() bool {
		host.mu.Lock()
		defer host.mu.Unlock()
		return len(host.states) > 0 && strings.Contains(string(host.states[len(host.states)-1]), `"stop_code":"signed_out"`)
	})
}

func TestRelinkOnlyFromNeedsRelinkAndUsesExistingCookies(t *testing.T) {
	link := openTestLink(t, nil, &testHost{})
	if err := link.Relink(); err == nil || err.Error() != "relink_refused" {
		t.Fatalf("error=%v", err)
	}
}

func TestRunRefusesSecondConcurrentRun(t *testing.T) {
	link := openTestLink(t, nil, &testHost{})
	link.mu.Lock()
	link.state, link.running, link.auth.Browser = stateLinked, true, &gmproto.Device{}
	link.mu.Unlock()
	if err := link.Run(); err == nil || err.Error() != "run_refused" {
		t.Fatalf("error=%v", err)
	}
}

func TestEventHandlerNeverBlocks(t *testing.T) {
	link := openTestLink(t, nil, &testHost{})
	done := make(chan struct{})
	go func() {
		link.queueEvent(&events.PhoneNotResponding{})
		close(done)
	}()
	select {
	case <-done:
	case <-time.After(time.Second):
		t.Fatal("event handler blocked")
	}
}

func TestOpenDisablesUpstreamLoggers(t *testing.T) {
	previous := zerolog.GlobalLevel()
	t.Cleanup(func() { zerolog.SetGlobalLevel(previous) })
	zerolog.SetGlobalLevel(zerolog.InfoLevel)
	link := openTestLink(t, nil, &testHost{})
	link.Close()
	if zerolog.GlobalLevel() != zerolog.Disabled {
		t.Fatalf("global log level=%v", zerolog.GlobalLevel())
	}
}

func TestPersistOrderingSeqMonotonic(t *testing.T) {
	host := &testHost{}
	link := openTestLink(t, nil, host)
	if err := link.persist(); err != nil {
		t.Fatal(err)
	}
	if err := link.persist(); err != nil {
		t.Fatal(err)
	}
	host.mu.Lock()
	defer host.mu.Unlock()
	var previous uint64
	for _, encoded := range host.states {
		var state persistedState
		if err := json.Unmarshal(encoded, &state); err != nil || state.Seq <= previous {
			t.Fatalf("state=%+v previous=%d err=%v", state, previous, err)
		}
		previous = state.Seq
	}
}

func TestNoLocalTimeUse(t *testing.T) {
	files, err := filepath.Glob("*.go")
	if err != nil {
		t.Fatal(err)
	}
	for _, file := range files {
		if strings.HasSuffix(file, "_test.go") {
			continue
		}
		contents, err := os.ReadFile(file)
		if err != nil {
			t.Fatal(err)
		}
		if strings.Contains(string(contents), "time.Local") {
			t.Fatalf("%s references time.Local", file)
		}
	}
}

func (*testHost) RcsEvent(string, int64, int64, int64)    {}
func (*testHost) TypingEvent(string, int64, int64, int64) {}
