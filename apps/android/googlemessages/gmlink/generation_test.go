package gmlink

import (
	"testing"
	"time"

	"go.mau.fi/mautrix-gmessages/pkg/libgm"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/events"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

func TestRetiredEventIsRejectedBeforeAndAfterQueueing(t *testing.T) {
	link, _ := openSafetyLink(t, nil)
	link.mu.Lock()
	old := link.generation
	link.revokeLocked()
	current, epoch, source := link.generation, link.streamEpoch, link.streamSource
	link.mu.Unlock()
	link.queueEventFor(old, &events.NoDataReceived{})
	if got := len(link.changes); got != 0 {
		t.Fatalf("retired event queued: %d", got)
	}
	settings := &libgm.WrappedSettings{Settings: &gmproto.Settings{SIMCards: []*gmproto.SIMCard{{}}}}
	event := queuedEvent{generation: old, streamEpoch: epoch, streamSource: source, receivedAt: time.Now(), event: settings}
	link.consumeQueuedEvent(event)
	if link.settings != nil {
		t.Fatal("retired event mutated settings")
	}
	event.generation = current
	link.consumeQueuedEvent(event)
	if link.settings != settings.Settings {
		t.Fatal("current event did not update settings")
	}
}
