package network

import (
	"bytes"
	"errors"
	"strings"
	"testing"

	"github.com/google/uuid"
)

const validUUID = "0f8fad5b-d9cb-469f-a165-70867728950e"

func wantInvalid(t *testing.T, name string, err error) {
	t.Helper()
	if !errors.Is(err, ErrInvalid) {
		t.Fatalf("%s: err = %v, want ErrInvalid", name, err)
	}
}

func TestNewNetworkDescriptorBounds(t *testing.T) {
	qr := mustFlow(t, "qr", "QR code", LoginFlowQR)
	if _, err := NewNetworkDescriptor("fake", "Fake", []LoginFlow{qr}, true); err != nil {
		t.Fatalf("valid descriptor: %v", err)
	}
	cases := map[string]struct {
		id, name string
		flows    []LoginFlow
	}{
		"empty id":      {"", "Fake", nil},
		"upper id":      {"Fake", "Fake", nil},
		"long id":       {strings.Repeat("a", 33), "Fake", nil},
		"empty name":    {"fake", "", nil},
		"long name":     {"fake", strings.Repeat("n", 65), nil},
		"nul in name":   {"fake", "a\x00b", nil},
		"too many":      {"fake", "Fake", make([]LoginFlow, LoginFlowsMax+1)},
		"bad flow":      {"fake", "Fake", []LoginFlow{{ID: "QR", Label: "x", Kind: LoginFlowQR}}},
		"bad flow kind": {"fake", "Fake", []LoginFlow{{ID: "qr", Label: "x", Kind: "sms"}}},
	}
	for name, c := range cases {
		_, err := NewNetworkDescriptor(c.id, c.name, c.flows, false)
		wantInvalid(t, name, err)
	}
}

func TestNewNetworkDescriptorCopiesFlows(t *testing.T) {
	flows := []LoginFlow{mustFlow(t, "qr", "QR", LoginFlowQR)}
	d, err := NewNetworkDescriptor("fake", "Fake", flows, true)
	if err != nil {
		t.Fatalf("descriptor: %v", err)
	}
	flows[0].Label = "changed"
	if d.LoginFlows[0].Label != "QR" {
		t.Fatal("descriptor shares the caller's flow slice")
	}
}

func TestNewLoginFlowBounds(t *testing.T) {
	if _, err := NewLoginFlow("pair_code", "Pairing", LoginFlowCode); err != nil {
		t.Fatalf("valid flow: %v", err)
	}
	wantInvalid(t, "long id", mustErr(NewLoginFlow(strings.Repeat("a", 33), "x", LoginFlowQR)))
	wantInvalid(t, "dash id", mustErr(NewLoginFlow("pair-code", "x", LoginFlowQR)))
	wantInvalid(t, "empty label", mustErr(NewLoginFlow("qr", "", LoginFlowQR)))
	wantInvalid(t, "long label", mustErr(NewLoginFlow("qr", strings.Repeat("l", 65), LoginFlowQR)))
	wantInvalid(t, "bad kind", mustErr(NewLoginFlow("qr", "x", "push")))
}

func TestNewAccountStateBounds(t *testing.T) {
	ok, err := NewAccountState("whatsapp", "acct-1", AccountConnected, "Alice")
	if err != nil || ok.DisplayName != "Alice" {
		t.Fatalf("valid state = %+v, %v", ok, err)
	}
	if _, err := NewAccountState("whatsapp", "acct-1", AccountConnected, ""); err != nil {
		t.Fatalf("absent display name rejected: %v", err)
	}
	wantInvalid(t, "bad network", mustErr(NewAccountState("Bad", "acct-1", AccountConnected, "")))
	wantInvalid(t, "empty account", mustErr(NewAccountState("fake", "", AccountConnected, "")))
	wantInvalid(t, "long account", mustErr(NewAccountState("fake", strings.Repeat("a", 129), AccountConnected, "")))
	wantInvalid(t, "bad state", mustErr(NewAccountState("fake", "a", "online", "")))
	wantInvalid(t, "long name", mustErr(NewAccountState("fake", "a", AccountConnected, strings.Repeat("n", 129))))
}

func TestNewEventBoundsAndPayloadCopy(t *testing.T) {
	payload := []byte(`{"text":"hi"}`)
	ev, err := NewEvent("fake", "acct-1", EventMessage, payload)
	if err != nil {
		t.Fatalf("valid event: %v", err)
	}
	payload[1] = 'X'
	if !bytes.Equal(ev.Payload, []byte(`{"text":"hi"}`)) {
		t.Fatal("event shares the caller's payload")
	}
	wantInvalid(t, "bad kind", mustErr(NewEvent("fake", "a", "typing", []byte(`{}`))))
	wantInvalid(t, "array payload", mustErr(NewEvent("fake", "a", EventRead, []byte(`[]`))))
	wantInvalid(t, "invalid json", mustErr(NewEvent("fake", "a", EventRead, []byte(`{`))))
	wantInvalid(t, "scalar", mustErr(NewEvent("fake", "a", EventRead, []byte(`"x"`))))
	wantInvalid(t, "nil payload", mustErr(NewEvent("fake", "a", EventRead, nil)))
	wantInvalid(t, "empty account", mustErr(NewEvent("fake", "", EventRead, []byte(`{}`))))

	atLimit := []byte(`{"x":"` + strings.Repeat("a", 512*1024-8) + `"}`)
	if len(atLimit) != 512*1024 {
		t.Fatalf("fixture is %d bytes", len(atLimit))
	}
	if _, err := NewEvent("fake", "a", EventMessage, atLimit); err != nil {
		t.Fatalf("512 KiB payload rejected: %v", err)
	}
	over := append([]byte(`{"x":"`), append(bytes.Repeat([]byte("a"), 512*1024), []byte(`"}`)...)...)
	wantInvalid(t, "over 512 KiB", mustErr(NewEvent("fake", "a", EventMessage, over)))
}

func TestNewSendRequestBounds(t *testing.T) {
	ok, err := NewSendRequest(validUUID, "fake", "acct-1", "conv-1", "hello", "reply-1")
	if err != nil || ok.ReplyToRef != "reply-1" {
		t.Fatalf("valid send = %+v, %v", ok, err)
	}
	if _, err := NewSendRequest(validUUID, "fake", "acct-1", "conv-1", "hello", ""); err != nil {
		t.Fatalf("absent reply rejected: %v", err)
	}
	upper := strings.ToUpper(validUUID)
	wantInvalid(t, "upper uuid", mustErr(NewSendRequest(upper, "fake", "a", "c", "t", "")))
	wantInvalid(t, "braced uuid", mustErr(NewSendRequest("{"+validUUID+"}", "fake", "a", "c", "t", "")))
	wantInvalid(t, "empty text", mustErr(NewSendRequest(validUUID, "fake", "a", "c", "", "")))
	wantInvalid(t, "text 4097", mustErr(NewSendRequest(validUUID, "fake", "a", "c", strings.Repeat("t", 4097), "")))
	wantInvalid(t, "long conv", mustErr(NewSendRequest(validUUID, "fake", "a", strings.Repeat("c", 257), "t", "")))
	wantInvalid(t, "long reply", mustErr(NewSendRequest(validUUID, "fake", "a", "c", "t", strings.Repeat("r", 257))))
	if _, err := NewSendRequest(validUUID, "fake", "a", "c", strings.Repeat("t", 4096), ""); err != nil {
		t.Fatalf("4096 characters rejected: %v", err)
	}
	if _, err := NewSendRequest(uuid.NewString(), "fake", "a", "c", "t", ""); err != nil {
		t.Fatalf("generated uuid rejected: %v", err)
	}
}

func TestNewSendResultBounds(t *testing.T) {
	ok, err := NewSendResult(validUUID, SendSent, "fake-1", "")
	if err != nil || ok.RemoteID != "fake-1" {
		t.Fatalf("valid result = %+v, %v", ok, err)
	}
	if _, err := NewSendResult(validUUID, SendFailed, "", "network_down"); err != nil {
		t.Fatalf("failed result rejected: %v", err)
	}
	wantInvalid(t, "bad outcome", mustErr(NewSendResult(validUUID, "queued", "", "")))
	wantInvalid(t, "bad uuid", mustErr(NewSendResult("nope", SendSent, "r", "")))
	wantInvalid(t, "long remote", mustErr(NewSendResult(validUUID, SendSent, strings.Repeat("r", 257), "")))
	wantInvalid(t, "upper code", mustErr(NewSendResult(validUUID, SendFailed, "", "Network")))
}

func TestNewMediaRequestBounds(t *testing.T) {
	if _, err := NewMediaRequest(validUUID, "fake", "acct-1", "media-1", 1<<20); err != nil {
		t.Fatalf("valid media request: %v", err)
	}
	if _, err := NewMediaRequest(validUUID, "fake", "acct-1", "media-1", 32<<20); err != nil {
		t.Fatalf("32 MiB cap rejected: %v", err)
	}
	wantInvalid(t, "zero cap", mustErr(NewMediaRequest(validUUID, "fake", "a", "m", 0)))
	wantInvalid(t, "over cap", mustErr(NewMediaRequest(validUUID, "fake", "a", "m", 32<<20+1)))
	wantInvalid(t, "long ref", mustErr(NewMediaRequest(validUUID, "fake", "a", strings.Repeat("m", 513), 1)))
	wantInvalid(t, "bad fetch id", mustErr(NewMediaRequest("x", "fake", "a", "m", 1)))
}

func TestLoginStepVariantBounds(t *testing.T) {
	if _, err := NewDisplayQR("data", "2030-01-01T00:00:00Z"); err != nil {
		t.Fatalf("display_qr: %v", err)
	}
	wantInvalid(t, "qr empty data", mustErr(NewDisplayQR("", "x")))
	wantInvalid(t, "qr no expiry", mustErr(NewDisplayQR("d", "")))
	if _, err := NewDisplayCode("ABCD-1234", ""); err != nil {
		t.Fatalf("display_code without expiry: %v", err)
	}
	wantInvalid(t, "code too long", mustErr(NewDisplayCode(strings.Repeat("c", 33), "")))
	if _, err := NewWait(""); err != nil {
		t.Fatalf("wait without message: %v", err)
	}
	wantInvalid(t, "wait long", mustErr(NewWait(strings.Repeat("w", 257))))
	if _, err := NewComplete("fake-1", "Alice"); err != nil {
		t.Fatalf("complete: %v", err)
	}
	wantInvalid(t, "complete empty name", mustErr(NewComplete("fake-1", "")))
	if _, err := NewFailed("bad_credentials", ""); err != nil {
		t.Fatalf("failed without message: %v", err)
	}
	wantInvalid(t, "failed upper code", mustErr(NewFailed("Bad", "")))
	wantInvalid(t, "failed long message", mustErr(NewFailed("bad", strings.Repeat("m", 513))))
	_ = NewCancelled()
}

func TestUserInputBounds(t *testing.T) {
	field, err := NewInputField("phone", "Phone", FieldPhone, "", 32, false)
	if err != nil {
		t.Fatalf("valid field: %v", err)
	}
	if _, err := NewUserInput([]InputField{field}, "Continue"); err != nil {
		t.Fatalf("valid user_input: %v", err)
	}
	wantInvalid(t, "no fields", mustErr(NewUserInput(nil, "Continue")))
	wantInvalid(t, "nine fields", mustErr(NewUserInput(make([]InputField, 9), "Continue")))
	wantInvalid(t, "empty submit", mustErr(NewUserInput([]InputField{field}, "")))
	wantInvalid(t, "bad field id", mustErr(NewInputField("Phone", "x", FieldText, "", 1, false)))
	wantInvalid(t, "bad field kind", mustErr(NewInputField("a", "x", "email", "", 1, false)))
	wantInvalid(t, "zero max length", mustErr(NewInputField("a", "x", FieldText, "", 0, false)))
	wantInvalid(t, "max length 257", mustErr(NewInputField("a", "x", FieldText, "", 257, false)))
	wantInvalid(t, "long placeholder", mustErr(NewInputField("a", "x", FieldText, strings.Repeat("p", 65), 1, false)))
	if _, err := NewInputField("a", "x", FieldCode, "", 256, true); err != nil {
		t.Fatalf("max length 256 rejected: %v", err)
	}
}

func mustFlow(t *testing.T, id, label string, kind LoginFlowKind) LoginFlow {
	t.Helper()
	flow, err := NewLoginFlow(id, label, kind)
	if err != nil {
		t.Fatalf("NewLoginFlow: %v", err)
	}
	return flow
}

// mustErr returns only the error from a constructor, for table-style rejection checks.
func mustErr[T any](_ T, err error) error {
	return err
}
