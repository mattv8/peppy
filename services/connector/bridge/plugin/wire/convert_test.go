package wire

import (
	"encoding/json"
	"errors"
	"reflect"
	"strings"
	"testing"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

const (
	testUUID    = "0b7e2c1a-4d8f-4a6b-9c3e-1f2a3b4c5d6e"
	testUUIDTwo = "5f1e8d2c-7a9b-4c3d-8e2f-6a5b4c3d2e1f"
)

// must unwraps a constructor result in a table, so a fixture that fails to build stops the test.
func must[T any](value T, err error) T {
	if err != nil {
		panic(err)
	}
	return value
}

func TestDescriptorRoundTrip(t *testing.T) {
	flows := []network.LoginFlow{
		must(network.NewLoginFlow("qr_scan", "Scan QR", network.LoginFlowQR)),
		must(network.NewLoginFlow("phone_code", "Phone code", network.LoginFlowCode)),
	}
	want := must(network.NewNetworkDescriptor("whatsapp", "WhatsApp", flows, true))
	got, err := DescriptorFromWire(DescriptorToWire(want))
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("descriptor changed: %+v", got)
	}
}

func TestDescriptorFromWireRejectsBadValues(t *testing.T) {
	bad := []protocol.NetworkDescriptor{
		{ID: "Bad_ID", Name: "X"},
		{ID: "whatsapp", Name: ""},
		{ID: "whatsapp", Name: "X", LoginFlows: []protocol.LoginFlow{{ID: "qr", Label: "QR", Kind: "teleport"}}},
	}
	for _, d := range bad {
		if _, err := DescriptorFromWire(d); !errors.Is(err, network.ErrInvalid) {
			t.Errorf("descriptor %+v: err = %v, want ErrInvalid", d, err)
		}
	}
}

func TestLoginStepRoundTrip(t *testing.T) {
	fields := []network.InputField{
		must(network.NewInputField("phone", "Phone", network.FieldPhone, "+1 555", 32, false)),
		must(network.NewInputField("pin", "PIN", network.FieldCode, "", 6, true)),
	}
	steps := []struct {
		name     string
		step     network.LoginStep
		wantType string
	}{
		{"display_qr", must(network.NewDisplayQR("2@qr-data", "2026-12-06T10:00:00Z")), "display_qr"},
		{"display_code with expiry", must(network.NewDisplayCode("123-456", "2026-12-06T10:00:00Z")), "display_code"},
		{"display_code without expiry", must(network.NewDisplayCode("123456", "")), "display_code"},
		{"user_input", must(network.NewUserInput(fields, "Send")), "user_input"},
		{"wait with message", must(network.NewWait("Please wait")), "wait"},
		{"wait without message", must(network.NewWait("")), "wait"},
		{"complete", must(network.NewComplete("acct-1", "Alice")), "complete"},
		{"failed with message", must(network.NewFailed("bad_credentials", "wrong code")), "failed"},
		{"failed without message", must(network.NewFailed("timeout", "")), "failed"},
		{"cancelled", network.NewCancelled(), "cancelled"},
	}
	for _, tc := range steps {
		t.Run(tc.name, func(t *testing.T) {
			raw, err := LoginStepToWire(tc.step)
			if err != nil {
				t.Fatal(err)
			}
			var head struct {
				Type string `json:"type"`
			}
			if err := json.Unmarshal(raw, &head); err != nil || head.Type != tc.wantType {
				t.Fatalf("wire type = %q (%v), want %q", head.Type, err, tc.wantType)
			}
			got, err := LoginStepFromWire(raw)
			if err != nil {
				t.Fatal(err)
			}
			if !reflect.DeepEqual(got, tc.step) {
				t.Fatalf("step changed: %#v", got)
			}
		})
	}
}

func TestLoginStepFromWireRejectsBadValues(t *testing.T) {
	long := strings.Repeat("a", 4097)
	bad := map[string]string{
		"unknown step type": `{"type":"teleport"}`,
		"not an object":     `["display_qr"]`,
		"missing type":      `{"data":"x","expiresAt":"y"}`,
		"unknown key":       `{"type":"wait","extra":1}`,
		"oversized qr data": `{"type":"display_qr","data":"` + long + `","expiresAt":"2026-12-06T10:00:00Z"}`,
		"empty code":        `{"type":"display_code","code":""}`,
		"bad field kind":    `{"type":"user_input","fields":[{"id":"x","label":"X","kind":"email","maxLength":8,"secret":false}],"submitLabel":"Go"}`,
		"bad failure code":  `{"type":"failed","code":"Bad Code"}`,
		"trailing data":     `{"type":"wait"} {}`,
	}
	for name, raw := range bad {
		if _, err := LoginStepFromWire(json.RawMessage(raw)); !errors.Is(err, network.ErrInvalid) {
			t.Errorf("%s: err = %v, want ErrInvalid", name, err)
		}
	}
}

func TestAccountStateRoundTrip(t *testing.T) {
	states := []network.AccountState{
		must(network.NewAccountState("whatsapp", "acct-1", network.AccountConnected, "Alice")),
		must(network.NewAccountState("whatsapp", "acct-2", network.AccountLoggedOut, "")),
	}
	for _, want := range states {
		got, err := AccountStateFromWire(AccountStateToWire(want))
		if err != nil {
			t.Fatal(err)
		}
		if got != want {
			t.Fatalf("account state changed: %+v", got)
		}
	}
}

func TestAccountStateFromWireRejectsBadValues(t *testing.T) {
	bad := []protocol.AccountState{
		{Network: "whatsapp", AccountID: "", State: "connected"},
		{Network: "whatsapp", AccountID: "bad\x00id", State: "connected"},
		{Network: "Bad Net", AccountID: "acct", State: "connected"},
		{Network: "whatsapp", AccountID: "acct", State: "exploded"},
	}
	for _, state := range bad {
		if _, err := AccountStateFromWire(state); !errors.Is(err, network.ErrInvalid) {
			t.Errorf("state %+v: err = %v, want ErrInvalid", state, err)
		}
	}
}

func TestEventRoundTrip(t *testing.T) {
	timer := uint32(86400)
	edit := "edited text"
	events := map[string]network.Event{
		"conversation": must(network.NewConversationEvent("whatsapp", "acct-1", network.ConversationPayload{
			ConversationRef: "chat-1",
			Type:            network.ConversationGroup,
			Title:           "Team",
			Participants:    []network.Participant{{Ref: "p1", Name: "Ann"}, {Ref: "p2"}},
			EphemeralTimerS: &timer,
			UpdatedAtMs:     1767607200000,
		})),
		"message incoming": must(network.NewMessageEvent("whatsapp", "acct-1", network.MessagePayload{
			MessageRef:      "m1",
			ConversationRef: "chat-1",
			Direction:       network.DirectionIncoming,
			SenderRef:       "p1",
			SenderName:      "Ann",
			Text:            "hello",
			SentAtMs:        1767607200000,
			Attachments: []network.Attachment{
				{Slot: 0, MediaRef: "media-1", MediaType: "image/jpeg", Name: "photo.jpg", ByteSize: 1234},
			},
			Placeholder: network.PlaceholderNone,
		})),
		"message outgoing echo": must(network.NewMessageEvent("whatsapp", "acct-1", network.MessagePayload{
			MessageRef:      "m2",
			ConversationRef: "chat-1",
			Direction:       network.DirectionOutgoing,
			SenderRef:       "me",
			RequestID:       testUUID,
			Text:            "reply",
			ReplyToRef:      "m1",
			SentAtMs:        1767607300000,
			Placeholder:     network.PlaceholderNone,
		})),
		"message placeholder": must(network.NewMessageEvent("whatsapp", "acct-1", network.MessagePayload{
			MessageRef:      "m3",
			ConversationRef: "chat-1",
			Direction:       network.DirectionIncoming,
			SenderRef:       "p2",
			SentAtMs:        1767607400000,
			Placeholder:     network.PlaceholderViewOnce,
		})),
		"message_update edit": must(network.NewMessageUpdateEvent("whatsapp", "acct-1", network.MessageUpdatePayload{
			MessageRef:      "m1",
			ConversationRef: "chat-1",
			Text:            &edit,
			UpdatedAtMs:     1767607500000,
		})),
		"message_update delete": must(network.NewMessageUpdateEvent("whatsapp", "acct-1", network.MessageUpdatePayload{
			MessageRef:      "m1",
			ConversationRef: "chat-1",
			Deleted:         true,
			UpdatedAtMs:     1767607600000,
		})),
		"reactions": must(network.NewReactionsEvent("whatsapp", "acct-1", network.ReactionsPayload{
			MessageRef:      "m1",
			ConversationRef: "chat-1",
			Reactions:       []network.Reaction{{SenderRef: "p2", SenderName: "Bo", Emoji: "👍"}},
			ObservedAtMs:    1767607700000,
		})),
		"reactions cleared": must(network.NewReactionsEvent("whatsapp", "acct-1", network.ReactionsPayload{
			MessageRef:      "m1",
			ConversationRef: "chat-1",
			ObservedAtMs:    1767607800000,
		})),
		"read": must(network.NewReadEvent("whatsapp", "acct-1", network.ReadPayload{
			ConversationRef: "chat-1",
			ReadThroughRef:  "m1",
			ReadAtMs:        1767607900000,
		})),
	}
	for name, want := range events {
		t.Run(name, func(t *testing.T) {
			got, err := EventFromWire(EventToWire(want))
			if err != nil {
				t.Fatal(err)
			}
			if !reflect.DeepEqual(got, want) {
				t.Fatalf("event changed: %s", got.Payload)
			}
			// The same event also survives the JSON encoding that crosses the socket.
			raw, err := json.Marshal(EventToWire(want))
			if err != nil {
				t.Fatal(err)
			}
			var body protocol.Event
			if err := json.Unmarshal(raw, &body); err != nil {
				t.Fatal(err)
			}
			again, err := EventFromWire(body)
			if err != nil {
				t.Fatal(err)
			}
			if !reflect.DeepEqual(again, want) {
				t.Fatalf("event changed after JSON: %s", again.Payload)
			}
		})
	}
}

func TestEventFromWireRejectsBadValues(t *testing.T) {
	payload := json.RawMessage(`{"messageRef":"m1","conversationRef":"c1","direction":"incoming","senderRef":"p1","text":"hi","sentAtMs":1,"attachments":[],"placeholder":"none","imported":false}`)
	bad := map[string]protocol.Event{
		"unknown payload type":  {Network: "whatsapp", AccountID: "acct-1", Kind: "teleport", Payload: json.RawMessage(`{}`)},
		"bad account id":        {Network: "whatsapp", AccountID: "", Kind: "read", Payload: json.RawMessage(`{}`)},
		"bad network id":        {Network: "Bad Net", AccountID: "acct-1", Kind: "read", Payload: json.RawMessage(`{}`)},
		"payload not object":    {Network: "whatsapp", AccountID: "acct-1", Kind: "read", Payload: json.RawMessage(`[1]`)},
		"payload of other kind": {Network: "whatsapp", AccountID: "acct-1", Kind: "read", Payload: payload},
		"oversized text": {Network: "whatsapp", AccountID: "acct-1", Kind: "message", Payload: json.RawMessage(
			`{"messageRef":"m1","conversationRef":"c1","direction":"incoming","senderRef":"p1","text":"` +
				strings.Repeat("a", 65537) + `","sentAtMs":1,"attachments":[],"placeholder":"none","imported":false}`)},
	}
	for name, body := range bad {
		if _, err := EventFromWire(body); !errors.Is(err, network.ErrInvalid) {
			t.Errorf("%s: err = %v, want ErrInvalid", name, err)
		}
	}
}

func TestSendRequestRoundTrip(t *testing.T) {
	requests := []network.SendRequest{
		must(network.NewSendRequest(testUUID, "whatsapp", "acct-1", "chat-1", "hello", "")),
		must(network.NewSendRequest(testUUID, "whatsapp", "acct-1", "chat-1", "reply", "m1")),
	}
	for _, want := range requests {
		got, err := SendRequestFromWire(SendRequestToWire(want))
		if err != nil {
			t.Fatal(err)
		}
		if got != want {
			t.Fatalf("send request changed: %+v", got)
		}
	}
	long := strings.Repeat("a", 4097)
	if _, err := SendRequestFromWire(SendRequest{RequestID: testUUID, Network: "whatsapp", AccountID: "acct-1", ConversationRef: "c", Text: long}); !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("oversized text: err = %v, want ErrInvalid", err)
	}
	if _, err := SendRequestFromWire(SendRequest{RequestID: "not-a-uuid", Network: "whatsapp", AccountID: "acct-1", ConversationRef: "c", Text: "t"}); !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("bad request id: err = %v, want ErrInvalid", err)
	}
}

func TestSendResultRoundTrip(t *testing.T) {
	results := []network.SendResult{
		must(network.NewSendResult(testUUID, network.SendSent, "remote-1", "")),
		must(network.NewSendResult(testUUID, network.SendFailed, "", "send_failed")),
		must(network.NewSendResult(testUUID, network.SendUnknown, "", "")),
	}
	for _, want := range results {
		got, err := SendResultFromWire(SendResultToWire(want))
		if err != nil {
			t.Fatal(err)
		}
		if got != want {
			t.Fatalf("send result changed: %+v", got)
		}
	}
}

func TestSendResultFromWireRejectsBadValues(t *testing.T) {
	bad := []SendResult{
		{RequestID: testUUID, Outcome: "maybe"},
		{RequestID: testUUID, Outcome: "sent", ErrorCode: strPtr("Bad Code")},
		{RequestID: "NOT-A-UUID", Outcome: "sent"},
	}
	for _, result := range bad {
		if _, err := SendResultFromWire(result); !errors.Is(err, network.ErrInvalid) {
			t.Errorf("result %+v: err = %v, want ErrInvalid", result, err)
		}
	}
}

func TestMediaRequestRoundTrip(t *testing.T) {
	want := must(network.NewMediaRequest(testUUID, "whatsapp", "acct-1", "media-1", 1<<20))
	got, err := MediaRequestFromWire(MediaRequestToWire(want))
	if err != nil {
		t.Fatal(err)
	}
	if got != want {
		t.Fatalf("media request changed: %+v", got)
	}
	if _, err := MediaRequestFromWire(FetchMediaRequest{FetchID: testUUID, Network: "whatsapp", AccountID: "acct-1", MediaRef: "m", MaxBytes: 0}); !errors.Is(err, network.ErrInvalid) {
		t.Fatalf("zero max bytes: err = %v, want ErrInvalid", err)
	}
}

func TestInitDTOValidate(t *testing.T) {
	good := InitRequest{API: Version, PluginID: "pro.peppy.whatsapp", Version: "0.2.0", Network: "whatsapp", AccountsDir: "/var/lib/accounts"}
	if err := good.Validate(); err != nil {
		t.Fatal(err)
	}
	bad := map[string]InitRequest{
		"api":          {API: 2, PluginID: good.PluginID, Version: good.Version, Network: good.Network, AccountsDir: good.AccountsDir},
		"plugin id":    {API: 1, PluginID: "Bad Plugin", Version: good.Version, Network: good.Network, AccountsDir: good.AccountsDir},
		"version":      {API: 1, PluginID: good.PluginID, Version: "1.0", Network: good.Network, AccountsDir: good.AccountsDir},
		"network":      {API: 1, PluginID: good.PluginID, Version: good.Version, Network: "Bad_Net", AccountsDir: good.AccountsDir},
		"relative dir": {API: 1, PluginID: good.PluginID, Version: good.Version, Network: good.Network, AccountsDir: "accounts"},
	}
	for name, req := range bad {
		if err := req.Validate(); !errors.Is(err, network.ErrInvalid) {
			t.Errorf("%s: err = %v, want ErrInvalid", name, err)
		}
	}
	if err := (InitReply{API: 2}).Validate(); err == nil {
		t.Error("init reply with API 2 accepted")
	}
	validReply := InitReply{API: 1, Descriptor: DescriptorToWire(must(network.NewNetworkDescriptor("whatsapp", "WhatsApp", nil, false)))}
	if err := validReply.Validate(); err != nil {
		t.Fatal(err)
	}
	if err := (InitReply{API: 1, Descriptor: protocol.NetworkDescriptor{ID: "Bad_ID", Name: "X"}}).Validate(); err == nil {
		t.Error("init reply with a bad descriptor accepted")
	}
}

func TestLoginDTOValidate(t *testing.T) {
	if err := (LoginStartRequest{LoginID: testUUID, Flow: "qr_scan"}).Validate(); err != nil {
		t.Fatal(err)
	}
	if err := (LoginStartRequest{LoginID: "x", Flow: "qr_scan"}).Validate(); err == nil {
		t.Error("login start with a bad id accepted")
	}
	if err := (LoginStartRequest{LoginID: testUUID, Flow: "Bad-Flow"}).Validate(); err == nil {
		t.Error("login start with a bad flow accepted")
	}
	if err := (LoginInputRequest{LoginID: testUUID, Fields: map[string]string{"phone": "+1555"}}).Validate(); err != nil {
		t.Fatal(err)
	}
	inputs := map[string]LoginInputRequest{
		"no fields":    {LoginID: testUUID, Fields: map[string]string{}},
		"too many":     {LoginID: testUUID, Fields: manyFields(protocol.LoginFieldsMax + 1)},
		"bad key":      {LoginID: testUUID, Fields: map[string]string{"Bad-Key": "x"}},
		"long value":   {LoginID: testUUID, Fields: map[string]string{"pin": strings.Repeat("1", protocol.LoginFieldValueMaxChars+1)}},
		"bad login id": {LoginID: "nope", Fields: map[string]string{"pin": "1"}},
	}
	for name, req := range inputs {
		if err := req.Validate(); err == nil {
			t.Errorf("login input %s accepted", name)
		}
	}
	if err := (LoginCancelRequest{LoginID: testUUID}).Validate(); err != nil {
		t.Fatal(err)
	}
	if err := (LoginCancelRequest{LoginID: "nope"}).Validate(); err == nil {
		t.Error("login cancel with a bad id accepted")
	}
}

func TestMediaChunkValidate(t *testing.T) {
	if err := (MediaChunk{Call: testUUID, Data: make([]byte, MaxChunk)}).Validate(); err != nil {
		t.Fatal(err)
	}
	if err := (MediaChunk{Call: testUUID, Data: make([]byte, MaxChunk+1)}).Validate(); err == nil {
		t.Error("oversized chunk accepted")
	}
	if err := (MediaChunk{Call: "nope", Data: nil}).Validate(); err == nil {
		t.Error("chunk with a bad call accepted")
	}
}

func TestStoreAndLeaseDTOValidate(t *testing.T) {
	key := make([]byte, leaseKeyBytes)
	valid := []interface{ Validate() error }{
		LogoutRequest{AccountID: "acct-1"},
		StoreCloseRequest{Kind: StoreKindAccount, Network: "whatsapp", ID: "acct-1"},
		StoreCloseRequest{Kind: StoreKindPending, Network: "whatsapp", ID: testUUID},
		LeaseAccountRequest{Network: "whatsapp", AccountID: "acct-1"},
		LeasePendingRequest{Network: "whatsapp", LoginID: testUUID},
		LeaseReply{Path: "/var/lib/accounts/a.db", Key: key},
		PromotePendingRequest{Network: "whatsapp", LoginID: testUUID, AccountID: "acct-1"},
		DeleteAccountRequest{Network: "whatsapp", AccountID: "acct-1"},
		DeletePendingRequest{Network: "whatsapp", LoginID: testUUID},
	}
	for _, v := range valid {
		if err := v.Validate(); err != nil {
			t.Errorf("%T rejected a valid value: %v", v, err)
		}
	}
	invalid := []interface{ Validate() error }{
		LogoutRequest{AccountID: ""},
		StoreCloseRequest{Kind: "other", Network: "whatsapp", ID: "acct-1"},
		StoreCloseRequest{Kind: StoreKindPending, Network: "whatsapp", ID: "acct-1"},
		StoreCloseRequest{Kind: StoreKindAccount, Network: "Bad Net", ID: "acct-1"},
		LeaseAccountRequest{Network: "whatsapp", AccountID: ""},
		LeasePendingRequest{Network: "whatsapp", LoginID: "nope"},
		LeaseReply{Path: "relative/a.db", Key: key},
		LeaseReply{Path: "/var/lib/accounts/a.db", Key: make([]byte, 31)},
		PromotePendingRequest{Network: "whatsapp", LoginID: testUUID, AccountID: ""},
		DeleteAccountRequest{Network: "", AccountID: "acct-1"},
		DeletePendingRequest{Network: "whatsapp", LoginID: testUUIDTwo[:10]},
	}
	for _, v := range invalid {
		if err := v.Validate(); err == nil {
			t.Errorf("%T accepted an invalid value: %+v", v, v)
		}
	}
}

func TestLoginStepNoticeValidate(t *testing.T) {
	ok := LoginStepNotice{LoginID: testUUID, Step: json.RawMessage(`{"type":"wait"}`)}
	if err := ok.Validate(); err != nil {
		t.Fatal(err)
	}
	bad := []LoginStepNotice{
		{LoginID: testUUID, Step: json.RawMessage(`{"type":"teleport"}`)},
		{LoginID: "nope", Step: json.RawMessage(`{"type":"wait"}`)},
		{LoginID: testUUID},
	}
	for _, notice := range bad {
		if err := notice.Validate(); err == nil {
			t.Errorf("notice %+v accepted", notice)
		}
	}
}

func manyFields(count int) map[string]string {
	fields := make(map[string]string, count)
	for i := 0; i < count; i++ {
		fields["f"+string(rune('a'+i))] = "v"
	}
	return fields
}

func strPtr(value string) *string { return &value }
