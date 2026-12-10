package gmlink

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
	"testing"
	"time"

	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

// TestFetchRcsGapRefusalAndRPCEnteredPerBranch pins the refusal word and rpc_entered for every non-ok gap page
// branch, and rpc_entered on an ok page. The code strings are unchanged.
func TestFetchRcsGapRefusalAndRPCEnteredPerBranch(t *testing.T) {
	okPage := func(context.Context, string, int64, *gmproto.Cursor) (*gmproto.ListMessagesResponse, error) {
		return &gmproto.ListMessagesResponse{
			Messages: []*gmproto.Message{textMessage(gmproto.MessageStatusType_INCOMING_COMPLETE).Message},
			Cursor:   &gmproto.Cursor{LastItemID: "next", LastItemTimestamp: 1},
		}, nil
	}
	// fetchThen builds a link whose fetch runs mutate under link.mu before it answers.
	fetchThen := func(mutate func(*Link), answer func(context.Context, string, int64, *gmproto.Cursor) (*gmproto.ListMessagesResponse, error)) *Link {
		var link *Link
		link = fetchGapTestLink(func(ctx context.Context, id string, count int64, cursor *gmproto.Cursor) (*gmproto.ListMessagesResponse, error) {
			link.mu.Lock()
			mutate(link)
			link.mu.Unlock()
			return answer(ctx, id, count, cursor)
		})
		return link
	}
	nothing := func(*Link) {}

	t.Run("ok page", func(t *testing.T) {
		link := fetchGapTestLink(okPage)
		encoded := link.FetchRcsGap("conversation-1", "")
		got := decodeGapResult(t, encoded)
		if got.Code != "ok" || got.Refusal != "" || got.RPCEntered {
			t.Fatalf("ok page = %+v", got)
		}
		if strings.Contains(encoded, `"rpc_entered"`) || strings.Contains(encoded, `"refusal"`) {
			t.Fatalf("ok page JSON carries a refusal or rpc_entered key: %s", encoded)
		}
	})

	t.Run("invalid page token", func(t *testing.T) {
		assertGapBranch(t, fetchGapTestLink(okPage).FetchRcsGap("", ""), "invalid_page_token", "other", false)
	})

	t.Run("runtime not running", func(t *testing.T) {
		link := fetchGapTestLink(okPage)
		link.running = false
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "gap_unavailable", "runtime_unavailable", false)
	})

	t.Run("rpc lock held past the page deadline", func(t *testing.T) {
		previous := rcsGapPageTimeout
		rcsGapPageTimeout = 5 * time.Millisecond
		t.Cleanup(func() { rcsGapPageTimeout = previous })
		link := fetchGapTestLink(okPage)
		link.rpcMu.Lock()
		defer link.rpcMu.Unlock()
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "gap_deadline", "rpc_busy", false)
	})

	t.Run("runtime cancelled while waiting for the rpc lock", func(t *testing.T) {
		link := fetchGapTestLink(okPage)
		ctx, cancel := context.WithCancel(context.Background())
		link.runCtx = ctx
		link.rpcMu.Lock()
		defer link.rpcMu.Unlock()
		cancel()
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "gap_cancelled", "runtime_unavailable", false)
	})

	t.Run("receive verification missing before the call", func(t *testing.T) {
		link := fetchGapTestLink(okPage)
		link.ownerVerification.Capabilities = []string{verificationCapabilityIndex}
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "conversation_unproven", "verification_unavailable", false)
	})

	t.Run("conversation not in the index", func(t *testing.T) {
		link := fetchGapTestLink(okPage)
		delete(link.conversationRecords, "conversation-1")
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "conversation_unsupported", "conversation_missing", false)
	})

	t.Run("conversation not supported", func(t *testing.T) {
		link := fetchGapTestLink(okPage)
		link.conversationRecords["conversation-1"].Status = gmproto.ConversationStatus_ARCHIVED
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "conversation_unsupported", "conversation_unsupported_type", false)
	})

	t.Run("group without groups verification before the call", func(t *testing.T) {
		link := fetchGapTestLink(okPage)
		link.conversationRecords["conversation-1"] = typingGroup("conversation-1")
		link.ownerVerification.Capabilities = []string{verificationCapabilityReceive, verificationCapabilityIndex}
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "conversation_unsupported", "verification_unavailable", false)
	})

	t.Run("index incomplete", func(t *testing.T) {
		link := fetchGapTestLink(okPage)
		link.conversationIndexComplete = false
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "conversation_unsupported", "index_incomplete", false)
	})

	t.Run("conversation events pending", func(t *testing.T) {
		link := fetchGapTestLink(okPage)
		link.pendingConversationEvents = 1
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "conversation_unsupported", "pending_events", false)
	})

	t.Run("rpc deadline", func(t *testing.T) {
		previous := rcsGapPageTimeout
		rcsGapPageTimeout = 5 * time.Millisecond
		t.Cleanup(func() { rcsGapPageTimeout = previous })
		link := fetchThen(nothing, func(ctx context.Context, _ string, _ int64, _ *gmproto.Cursor) (*gmproto.ListMessagesResponse, error) {
			<-ctx.Done()
			return nil, ctx.Err()
		})
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "gap_deadline", "rpc_failed", true)
	})

	t.Run("rpc cancelled", func(t *testing.T) {
		link := fetchThen(nothing, func(context.Context, string, int64, *gmproto.Cursor) (*gmproto.ListMessagesResponse, error) {
			return nil, context.Canceled
		})
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "gap_cancelled", "runtime_unavailable", true)
	})

	t.Run("rpc error", func(t *testing.T) {
		link := fetchThen(nothing, func(context.Context, string, int64, *gmproto.Cursor) (*gmproto.ListMessagesResponse, error) {
			return nil, errors.New("synthetic rpc failure")
		})
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "gap_failed", "rpc_failed", true)
	})

	t.Run("rpc returned no page", func(t *testing.T) {
		link := fetchThen(nothing, func(context.Context, string, int64, *gmproto.Cursor) (*gmproto.ListMessagesResponse, error) {
			return nil, nil
		})
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "page_missing", "rpc_failed", true)
	})

	t.Run("page without a usable cursor", func(t *testing.T) {
		link := fetchThen(nothing, func(context.Context, string, int64, *gmproto.Cursor) (*gmproto.ListMessagesResponse, error) {
			message := textMessage(gmproto.MessageStatusType_INCOMING_COMPLETE).Message
			message.MessageID = ""
			return &gmproto.ListMessagesResponse{Messages: []*gmproto.Message{message}}, nil
		})
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "cursor_missing", "other", true)
	})

	t.Run("generation moved during the call", func(t *testing.T) {
		link := fetchThen(func(link *Link) { link.generation++ }, okPage)
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "stale_generation", "runtime_unavailable", true)
	})

	t.Run("receive verification removed during the call", func(t *testing.T) {
		link := fetchThen(func(link *Link) { link.ownerVerification.Capabilities = nil }, okPage)
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "stale_generation", "verification_unavailable", true)
	})

	t.Run("conversation removed during the call", func(t *testing.T) {
		link := fetchThen(func(link *Link) { delete(link.conversationRecords, "conversation-1") }, okPage)
		assertGapBranch(t, link.FetchRcsGap("conversation-1", ""), "conversation_unsupported", "conversation_missing", true)
	})
}

// assertGapBranch decodes one encoded gap page and checks its code, refusal and rpc_entered. It also checks the
// raw keys: refusal is present exactly on a non-ok page, and rpc_entered exactly when it is true.
func assertGapBranch(t *testing.T, encoded string, code, refusal string, rpcEntered bool) {
	t.Helper()
	got := decodeGapResult(t, encoded)
	if got.Code != code || got.Refusal != refusal || got.RPCEntered != rpcEntered {
		t.Fatalf("page code=%q refusal=%q rpc_entered=%v, want code=%q refusal=%q rpc_entered=%v (%s)",
			got.Code, got.Refusal, got.RPCEntered, code, refusal, rpcEntered, encoded)
	}
	var raw map[string]json.RawMessage
	if err := json.Unmarshal([]byte(encoded), &raw); err != nil {
		t.Fatal(err)
	}
	if _, present := raw["refusal"]; !present {
		t.Fatalf("non-ok page has no refusal key: %s", encoded)
	}
	_, present := raw["rpc_entered"]
	if present != rpcEntered {
		t.Fatalf("rpc_entered key present=%v, want %v: %s", present, rpcEntered, encoded)
	}
}
