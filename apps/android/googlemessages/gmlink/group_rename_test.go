package gmlink

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/google/uuid"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

const groupRenameRequestID = "rename-request"

// groupRenameRequestJSON encodes a rename request with json.Marshal, so names with control characters stay valid JSON.
func groupRenameRequestJSON(t *testing.T, generation int64, name string) string {
	t.Helper()
	raw, err := json.Marshal(map[string]any{
		"request_id": groupRenameRequestID, "google_conversation_id": groupMemberGroupID, "name": name, "owner_generation": generation,
	})
	if err != nil {
		t.Fatal(err)
	}
	return string(raw)
}

func prepareGroupRename(t *testing.T, link *Link, request string) string {
	t.Helper()
	return groupMemberCode(t, link, (*Link).PrepareGroupRename, request)
}

func commitGroupRename(t *testing.T, link *Link, request string) string {
	t.Helper()
	return groupMemberCode(t, link, (*Link).CommitPreparedGroupRename, request)
}

// renameCounter replaces the rename RPC with fake and counts what reaches it.
func renameCounter(link *Link, rename func(context.Context, string, string) (*gmproto.UpdateConversationResponse, error)) *int {
	calls := new(int)
	link.renameRCSGroup = func(ctx context.Context, conversationID, name string) (*gmproto.UpdateConversationResponse, error) {
		*calls++
		return rename(ctx, conversationID, name)
	}
	return calls
}

func unexpectedRename(t *testing.T) func(context.Context, string, string) (*gmproto.UpdateConversationResponse, error) {
	return func(context.Context, string, string) (*gmproto.UpdateConversationResponse, error) {
		t.Error("unexpected rename RPC")
		return nil, errors.New("unexpected")
	}
}

func TestGroupRenameCommitsOnceAndMapsReplies(t *testing.T) {
	for _, test := range []struct {
		name     string
		response *gmproto.UpdateConversationResponse
		err      error
		want     string
	}{
		{"success", &gmproto.UpdateConversationResponse{Success: true}, nil, "done"},
		{"success false", &gmproto.UpdateConversationResponse{Success: false}, nil, "outcome_unknown"},
		{"transport error", nil, errors.New("synthetic"), "outcome_unknown"},
		{"timeout", nil, context.DeadlineExceeded, "outcome_unknown"},
		{"nil response", nil, nil, "outcome_unknown"},
	} {
		t.Run(test.name, func(t *testing.T) {
			group := groupMemberConversation(groupMemberNumbers...)
			link, _, cleanup := groupMemberFixture(t, group)
			defer cleanup()
			request := groupRenameRequestJSON(t, link.OwnerGeneration(), "Weekend plans")
			if got := prepareGroupRename(t, link, request); got != "prepared" {
				t.Fatalf("prepare = %q", got)
			}
			calls := renameCounter(link, func(ctx context.Context, conversationID, name string) (*gmproto.UpdateConversationResponse, error) {
				if conversationID != groupMemberGroupID || name != "Weekend plans" {
					t.Errorf("rename RPC got (%q, %q)", conversationID, name)
				}
				return test.response, test.err
			})
			if got := commitGroupRename(t, link, request); got != test.want {
				t.Fatalf("commit = %q, want %q", got, test.want)
			}
			if *calls != 1 {
				t.Fatalf("rename RPCs = %d, want 1", *calls)
			}
			if got := commitGroupRename(t, link, request); got != "rejected" || *calls != 1 {
				t.Fatalf("replay = %q, calls = %d", got, *calls)
			}
		})
	}
}

func TestGroupRenameAcceptsCanonicalNamesAndRefusesMalformedOnes(t *testing.T) {
	group := groupMemberConversation(groupMemberNumbers...)
	for _, name := range []string{"Weekend", "Team A B", "Café ☕", strings.Repeat("a", 100), "a\u00e9" + strings.Repeat("b", 98)} {
		t.Run("accepts "+name, func(t *testing.T) {
			link, _, cleanup := groupMemberFixture(t, group)
			defer cleanup()
			if got := prepareGroupRename(t, link, groupRenameRequestJSON(t, link.OwnerGeneration(), name)); got != "prepared" {
				t.Fatalf("prepare = %q", got)
			}
		})
	}
	link, _, cleanup := groupMemberFixture(t, group)
	defer cleanup()
	for _, name := range []string{
		"",
		" ",
		"   ",
		" Weekend",
		"Weekend ",
		"Week  end",
		"a\tb",
		"a\nb",
		"a\u00a0b",
		"a\u2003b",
		strings.Repeat("a", 101),
		strings.Repeat("😀", 65),
		"bad\u0007name",
		"bad\u0085name",
		"a\u202eb",
		"a\u061cb",
		"a\u2066b",
		"a\u200bb",
		"a\u200db",
		"a\ufeffb",
	} {
		if got := prepareGroupRename(t, link, groupRenameRequestJSON(t, link.OwnerGeneration(), name)); got != "invalid_request" {
			t.Fatalf("prepare %q = %q, want invalid_request", name, got)
		}
	}
	if got := prepareGroupRename(t, link, `{"request_id":"r","google_conversation_id":"`+groupMemberGroupID+`","name":"Weekend","owner_generation":0}`); got != "invalid_request" {
		t.Fatalf("zero generation = %q", got)
	}
	if got := prepareGroupRename(t, link, `{"request_id":"r","google_conversation_id":"`+groupMemberGroupID+`","name":"Weekend","owner_generation":1,"extra":true}`); got != "invalid_request" {
		t.Fatalf("unknown field = %q", got)
	}
}

func TestGroupRenamePrepareRefusesNonLiveRCSGroups(t *testing.T) {
	for _, test := range []struct {
		name   string
		mutate func(*gmproto.Conversation)
	}{
		{"not a group", func(c *gmproto.Conversation) { c.IsGroupChat = false }},
		{"not rcs", func(c *gmproto.Conversation) { c.Type = gmproto.ConversationType_SMS }},
		{"read only", func(c *gmproto.Conversation) { c.ReadOnly = true }},
		{"not active", func(c *gmproto.Conversation) { c.Status = gmproto.ConversationStatus_ARCHIVED }},
		{"send mode not auto", func(c *gmproto.Conversation) { c.SendMode = gmproto.ConversationSendMode_SEND_MODE_XMS }},
	} {
		t.Run(test.name, func(t *testing.T) {
			group := groupMemberConversation(groupMemberNumbers...)
			test.mutate(group)
			link, _, cleanup := groupMemberFixture(t, group)
			defer cleanup()
			if got := prepareGroupRename(t, link, groupRenameRequestJSON(t, link.OwnerGeneration(), "Weekend")); got != "rejected" {
				t.Fatalf("prepare = %q, want rejected", got)
			}
		})
	}
}

func TestGroupRenamePrepareRefusesStaleGeneration(t *testing.T) {
	link, _, cleanup := groupMemberFixture(t, groupMemberConversation(groupMemberNumbers...))
	defer cleanup()
	if got := prepareGroupRename(t, link, groupRenameRequestJSON(t, link.OwnerGeneration()+1, "Weekend")); got != "rejected" {
		t.Fatalf("prepare = %q, want rejected", got)
	}
}

func TestGroupRenameTicketIsExclusiveWithSendAndMembershipTickets(t *testing.T) {
	group := groupMemberConversation(groupMemberNumbers...)
	rename := func(link *Link) string { return groupRenameRequestJSON(t, link.OwnerGeneration(), "Weekend") }

	t.Run("a held rename blocks rcs send, reaction, native and membership prepares", func(t *testing.T) {
		link, _, cleanup := groupMemberFixture(t, group)
		defer cleanup()
		if got := prepareGroupRename(t, link, rename(link)); got != "prepared" {
			t.Fatalf("rename prepare = %q", got)
		}
		rcs := `{"tmp_id":"00000000-0000-4000-8000-000000000000","google_conversation_id":"synthetic-conversation","snapshot_token":"synthetic-token","content":"synthetic-content"}`
		if got := decodeSendCode(t, link.PrepareRcs(rcs)); got != "busy" {
			t.Fatalf("rcs prepare = %q", got)
		}
		if got := prepareReaction(t, link, reactionRequestJSON(link.OwnerGeneration())); got != "busy" {
			t.Fatalf("reaction prepare = %q", got)
		}
		native := `{"command_id":"` + uuid.NewString() + `","canonicalizer_revision":1,"identity_region":"US","carrier_binding":{"carrier_route_id":"android-subscription-1","android_subscription_id":1,"own_number_raw":"+12025550101","own_number_source":"SubscriptionManagerPhoneNumber","route_observed_at_ms":1}}`
		if got := decodeSendCode(t, link.PrepareNativeRcs(native)); got != "busy" {
			t.Fatalf("native prepare = %q", got)
		}
		if got := prepareGroupMember(t, link, groupMemberRequestWith(link.OwnerGeneration(), "add", groupMemberAddTarget, groupMemberDigest(group))); got != "busy" {
			t.Fatalf("membership prepare = %q", got)
		}
		if got := prepareGroupRename(t, link, rename(link)); got != "busy" {
			t.Fatalf("second rename prepare = %q", got)
		}
	})
	t.Run("a held membership ticket blocks a rename prepare", func(t *testing.T) {
		link, _, cleanup := groupMemberFixture(t, group)
		defer cleanup()
		if got := prepareGroupMember(t, link, groupMemberRequestWith(link.OwnerGeneration(), "add", groupMemberAddTarget, groupMemberDigest(group))); got != "prepared" {
			t.Fatalf("membership prepare = %q", got)
		}
		if got := prepareGroupRename(t, link, rename(link)); got != "busy" {
			t.Fatalf("rename prepare = %q", got)
		}
	})
	t.Run("a native ticket blocks a rename prepare", func(t *testing.T) {
		link, _, cleanup := groupMemberFixture(t, group)
		defer cleanup()
		link.mu.Lock()
		link.nativeTicket = &nativeRcsTicket{}
		link.mu.Unlock()
		if got := prepareGroupRename(t, link, rename(link)); got != "busy" {
			t.Fatalf("rename prepare = %q", got)
		}
	})
	t.Run("an expired rename ticket does not block the next prepare", func(t *testing.T) {
		link, _, cleanup := groupMemberFixture(t, group)
		defer cleanup()
		now := time.Now()
		link.mu.Lock()
		link.ticketNow = func() time.Time { return now }
		link.mu.Unlock()
		if got := prepareGroupRename(t, link, rename(link)); got != "prepared" {
			t.Fatalf("prepare = %q", got)
		}
		now = now.Add(preparedRcsTicketTTL)
		if got := prepareGroupRename(t, link, rename(link)); got != "prepared" {
			t.Fatalf("prepare after expiry = %q", got)
		}
	})
}

// TestGroupRenameSendsOneUpdateConversationThroughTheRealClient leaves the rename hook unset, so the real
// libgm client sends the request to the fake phone. The phone must see exactly one RENAME_GROUP request.
func TestGroupRenameSendsOneUpdateConversationThroughTheRealClient(t *testing.T) {
	group := groupMemberConversation(groupMemberNumbers...)
	link, phone, cleanup := groupMemberFixture(t, group)
	defer cleanup()
	request := groupRenameRequestJSON(t, link.OwnerGeneration(), "Weekend plans")
	if got := prepareGroupRename(t, link, request); got != "prepared" {
		t.Fatalf("prepare = %q", got)
	}
	if got := commitGroupRename(t, link, request); got != "done" {
		t.Fatalf("commit = %q, want done", got)
	}
	if posts := phone.countAction(gmproto.ActionType_UPDATE_CONVERSATION.String()); posts != 1 {
		t.Fatalf("UPDATE_CONVERSATION requests = %d, want exactly 1", posts)
	}
	sent := phone.updateConversationRequests()
	if len(sent) != 1 {
		t.Fatalf("decoded UPDATE_CONVERSATION payloads = %d, want 1", len(sent))
	}
	update := sent[0]
	if update.GetAction() != gmproto.ConversationActionStatus_RENAME_GROUP || update.GetConversationID() != groupMemberGroupID || update.Action5 != nil {
		t.Fatalf("update = %v, want RENAME_GROUP on %q with no action5", update, groupMemberGroupID)
	}
	rename, ok := update.Data.(*gmproto.UpdateConversationRequest_RenameData)
	if !ok || rename.RenameData.GetName() != "Weekend plans" {
		t.Fatalf("data = %T %v, want RenameData{Name: \"Weekend plans\"} and no other oneof", update.Data, update.Data)
	}
	if got := commitGroupRename(t, link, request); got != "rejected" {
		t.Fatalf("replay = %q, want rejected", got)
	}
	if posts := phone.countAction(gmproto.ActionType_UPDATE_CONVERSATION.String()); posts != 1 {
		t.Fatalf("UPDATE_CONVERSATION requests after replay = %d, want 1", posts)
	}
}

func TestGroupRenameCommitRefusesBeforeTheRPC(t *testing.T) {
	group := groupMemberConversation(groupMemberNumbers...)
	for _, test := range []struct {
		name string
		// drift changes the world after prepare and returns the request to commit.
		drift func(link *Link, phone *phoneFixture, now *time.Time, prepared string) string
		want  string
	}{
		{"request differs from the ticket", func(link *Link, _ *phoneFixture, _ *time.Time, _ string) string {
			return groupRenameRequestJSON(t, link.OwnerGeneration(), "Other name")
		}, "rejected"},
		{"expired ticket", func(_ *Link, _ *phoneFixture, now *time.Time, prepared string) string {
			*now = now.Add(preparedRcsTicketTTL)
			return prepared
		}, "expired"},
		{"index revision moved", func(link *Link, _ *phoneFixture, _ *time.Time, prepared string) string {
			link.mu.Lock()
			link.indexRevision++
			link.mu.Unlock()
			return prepared
		}, "rejected"},
		{"generation moved", func(link *Link, _ *phoneFixture, _ *time.Time, prepared string) string {
			link.mu.Lock()
			link.generation++
			link.mu.Unlock()
			return prepared
		}, "rejected"},
		{"stream epoch moved", func(link *Link, _ *phoneFixture, _ *time.Time, prepared string) string {
			link.mu.Lock()
			link.streamEpoch++
			link.mu.Unlock()
			return prepared
		}, "rejected"},
		{"conversation event pending", func(link *Link, _ *phoneFixture, _ *time.Time, prepared string) string {
			link.mu.Lock()
			link.pendingConversationEvents++
			link.mu.Unlock()
			return prepared
		}, "rejected"},
		{"fresh read fails", func(_ *Link, phone *phoneFixture, _ *time.Time, prepared string) string {
			phone.configure(func(knobs *fixtureKnobs) {
				knobs.failAction = gmproto.ActionType_GET_CONVERSATION
				knobs.failStatus = http.StatusInternalServerError
			})
			return prepared
		}, "rejected"},
		{"fresh record became read only", func(_ *Link, phone *phoneFixture, _ *time.Time, prepared string) string {
			changed := groupMemberConversation(groupMemberNumbers...)
			changed.ReadOnly = true
			phone.configure(func(knobs *fixtureKnobs) {
				knobs.getOverride = changed
				knobs.getOverrideSet = true
			})
			return prepared
		}, "rejected"},
	} {
		t.Run(test.name, func(t *testing.T) {
			link, phone, cleanup := groupMemberFixture(t, group)
			defer cleanup()
			now := time.Now()
			link.mu.Lock()
			link.ticketNow = func() time.Time { return now }
			link.mu.Unlock()
			prepared := groupRenameRequestJSON(t, link.OwnerGeneration(), "Weekend")
			if got := prepareGroupRename(t, link, prepared); got != "prepared" {
				t.Fatalf("prepare = %q", got)
			}
			calls := renameCounter(link, unexpectedRename(t))
			toCommit := test.drift(link, phone, &now, prepared)
			if got := commitGroupRename(t, link, toCommit); got != test.want || *calls != 0 {
				t.Fatalf("commit = %q, rename RPCs = %d, want %q and 0", got, *calls, test.want)
			}
		})
	}
}

func TestGroupRenameCommitRefusesAfterAdmissionRevoked(t *testing.T) {
	group := groupMemberConversation(groupMemberNumbers...)
	link, phone, cleanup := groupMemberFixture(t, group)
	defer cleanup()
	request := groupRenameRequestJSON(t, link.OwnerGeneration(), "Weekend")
	if got := prepareGroupRename(t, link, request); got != "prepared" {
		t.Fatalf("prepare = %q", got)
	}
	reached, release := make(chan struct{}), make(chan struct{})
	unblock := sync.OnceFunc(func() { close(release) })
	defer unblock()
	send := link.client.RenameRCSGroup
	link.renameRCSGroup = func(ctx context.Context, conversationID, name string) (*gmproto.UpdateConversationResponse, error) {
		close(reached)
		<-release
		return send(ctx, conversationID, name)
	}
	done := make(chan string, 1)
	go func() {
		result, _ := link.CommitPreparedGroupRename(request)
		done <- decodeSendCode(t, result)
	}()
	select {
	case <-reached:
	case <-time.After(5 * time.Second):
		t.Fatal("rename admission was not reached")
	}
	link.mu.Lock()
	link.invalidateEvidenceLocked()
	link.mu.Unlock()
	unblock()
	if got := recvWithin(t, done, 5*time.Second); got != "rejected" {
		t.Fatalf("admission revoked = %q", got)
	}
	if calls := phone.countAction(gmproto.ActionType_UPDATE_CONVERSATION.String()); calls != 0 {
		t.Fatalf("revoked rename reached the phone %d times", calls)
	}
}

func TestGroupRenameTicketsRefuseExpiredPrepares(t *testing.T) {
	group := groupMemberConversation(groupMemberNumbers...)
	link, _, cleanup := groupMemberFixture(t, group)
	defer cleanup()
	now := time.Now()
	link.mu.Lock()
	link.ticketNow = func() time.Time { return now }
	link.mu.Unlock()
	request := groupRenameRequestJSON(t, link.OwnerGeneration(), "Weekend")
	if got := prepareGroupRename(t, link, request); got != "prepared" {
		t.Fatalf("prepare = %q", got)
	}
	now = now.Add(preparedRcsTicketTTL)
	calls := renameCounter(link, unexpectedRename(t))
	if got := commitGroupRename(t, link, request); got != "expired" || *calls != 0 {
		t.Fatalf("commit after TTL = %q, rename RPCs = %d", got, *calls)
	}
}
