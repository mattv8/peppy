package network

import (
	"encoding/json"
	"slices"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// LoginFlowKind is the kind of a login flow: "qr", "code" or "input".
type LoginFlowKind string

// Login flow kinds.
const (
	LoginFlowQR    LoginFlowKind = "qr"
	LoginFlowCode  LoginFlowKind = "code"
	LoginFlowInput LoginFlowKind = "input"
)

// NetworkDescriptor describes one network in hello_ok. SendSupported is false when the network
// may not advertise sending (S5), so the composer stays read-only for it.
type NetworkDescriptor struct {
	ID            string
	Name          string
	LoginFlows    []LoginFlow
	SendSupported bool
}

// NewNetworkDescriptor validates and builds a descriptor. The flow slice is copied.
func NewNetworkDescriptor(id, name string, flows []LoginFlow, sendSupported bool) (NetworkDescriptor, error) {
	return checked(NetworkDescriptor{ID: id, Name: name, LoginFlows: slices.Clone(flows), SendSupported: sendSupported})
}

// Validate checks the id, name, flow count and every flow.
func (d NetworkDescriptor) Validate() error {
	if err := checkNetworkID("network id", d.ID); err != nil {
		return err
	}
	if err := checkText("network name", d.Name, 1, 64); err != nil {
		return err
	}
	if len(d.LoginFlows) > LoginFlowsMax {
		return invalid("login flows")
	}
	for _, flow := range d.LoginFlows {
		if err := flow.Validate(); err != nil {
			return err
		}
	}
	return nil
}

// LoginFlow is one sign-in method a network offers.
type LoginFlow struct {
	ID    string
	Label string
	Kind  LoginFlowKind
}

// NewLoginFlow validates and builds a login flow.
func NewLoginFlow(id, label string, kind LoginFlowKind) (LoginFlow, error) {
	return checked(LoginFlow{ID: id, Label: label, Kind: kind})
}

// Validate checks the id, label and kind.
func (f LoginFlow) Validate() error {
	if err := checkSnakeID("login flow id", f.ID, 32); err != nil {
		return err
	}
	if err := checkText("login flow label", f.Label, 1, 64); err != nil {
		return err
	}
	if !oneOf(f.Kind, LoginFlowQR, LoginFlowCode, LoginFlowInput) {
		return invalid("login flow kind")
	}
	return nil
}

// AccountStatus is an account's connection state.
type AccountStatus string

// Account states.
const (
	AccountConnected      AccountStatus = "connected"
	AccountConnecting     AccountStatus = "connecting"
	AccountLoggedOut      AccountStatus = "logged_out"
	AccountBadCredentials AccountStatus = "bad_credentials"
	AccountPaused         AccountStatus = "paused"
)

// AccountState reports one account's state. DisplayName is empty when absent.
type AccountState struct {
	Network     string
	AccountID   string
	State       AccountStatus
	DisplayName string
}

// NewAccountState validates and builds an account state.
func NewAccountState(network, accountID string, state AccountStatus, displayName string) (AccountState, error) {
	return checked(AccountState{Network: network, AccountID: accountID, State: state, DisplayName: displayName})
}

// Validate checks the identifiers, the state and the optional display name.
func (s AccountState) Validate() error {
	if err := checkNetworkID("network id", s.Network); err != nil {
		return err
	}
	if err := checkText("account id", s.AccountID, 1, 128); err != nil {
		return err
	}
	if !oneOf(s.State, AccountConnected, AccountConnecting, AccountLoggedOut, AccountBadCredentials, AccountPaused) {
		return invalid("account state")
	}
	return checkOptionalText("display name", s.DisplayName, 128)
}

// EventKind is the kind of a network event.
type EventKind string

// Event kinds.
const (
	EventMessage       EventKind = "message"
	EventMessageUpdate EventKind = "message_update"
	EventReactions     EventKind = "reactions"
	EventRead          EventKind = "read"
	EventConversation  EventKind = "conversation"
)

// Event is one network event. Payload is a JSON object, copied on construction. The host
// assigns the sequence number.
type Event struct {
	Network   string
	AccountID string
	Kind      EventKind
	Payload   json.RawMessage
}

// NewEvent validates and builds an event. The payload is copied.
func NewEvent(network, accountID string, kind EventKind, payload json.RawMessage) (Event, error) {
	return checked(Event{Network: network, AccountID: accountID, Kind: kind, Payload: slices.Clone(payload)})
}

// Validate checks the identifiers, the kind and the payload object and size.
func (e Event) Validate() error {
	if err := checkNetworkID("network id", e.Network); err != nil {
		return err
	}
	if err := checkText("account id", e.AccountID, 1, 128); err != nil {
		return err
	}
	if !oneOf(e.Kind, EventMessage, EventMessageUpdate, EventReactions, EventRead, EventConversation) {
		return invalid("event kind")
	}
	return checkJSONObject("event payload", e.Payload)
}

// SendRequest asks a network to send one text message. RequestID is a canonical UUID.
type SendRequest struct {
	RequestID       string
	Network         string
	AccountID       string
	ConversationRef string
	Text            string
	ReplyToRef      string
}

// NewSendRequest validates and builds a send request. replyToRef is empty when absent.
func NewSendRequest(requestID, network, accountID, conversationRef, text, replyToRef string) (SendRequest, error) {
	return checked(SendRequest{
		RequestID:       requestID,
		Network:         network,
		AccountID:       accountID,
		ConversationRef: conversationRef,
		Text:            text,
		ReplyToRef:      replyToRef,
	})
}

// Validate checks every field against its bound.
func (r SendRequest) Validate() error {
	if err := checkUUID("request id", r.RequestID); err != nil {
		return err
	}
	if err := checkNetworkID("network id", r.Network); err != nil {
		return err
	}
	if err := checkText("account id", r.AccountID, 1, 128); err != nil {
		return err
	}
	if err := checkText("conversation ref", r.ConversationRef, 1, 256); err != nil {
		return err
	}
	if err := checkText("text", r.Text, 1, protocol.SendTextMaxChars); err != nil {
		return err
	}
	return checkOptionalText("reply ref", r.ReplyToRef, 256)
}

// SendOutcome is the result of one send attempt.
type SendOutcome string

// Send outcomes.
const (
	SendSent    SendOutcome = "sent"
	SendFailed  SendOutcome = "failed"
	SendUnknown SendOutcome = "unknown"
)

// SendResult reports one send attempt. RemoteID and ErrorCode are empty when absent.
type SendResult struct {
	RequestID string
	Outcome   SendOutcome
	RemoteID  string
	ErrorCode string
}

// NewSendResult validates and builds a send result.
func NewSendResult(requestID string, outcome SendOutcome, remoteID, errorCode string) (SendResult, error) {
	return checked(SendResult{RequestID: requestID, Outcome: outcome, RemoteID: remoteID, ErrorCode: errorCode})
}

// Validate checks the request id, outcome, remote id and error code.
func (r SendResult) Validate() error {
	if err := checkUUID("request id", r.RequestID); err != nil {
		return err
	}
	if !oneOf(r.Outcome, SendSent, SendFailed, SendUnknown) {
		return invalid("send outcome")
	}
	if err := checkOptionalText("remote id", r.RemoteID, 256); err != nil {
		return err
	}
	if r.ErrorCode == "" {
		return nil
	}
	return checkSnakeID("error code", r.ErrorCode, 64)
}

// MediaRequest asks a network to stream one media object, at most MaxBytes long.
type MediaRequest struct {
	FetchID   string
	Network   string
	AccountID string
	MediaRef  string
	MaxBytes  uint64
}

// NewMediaRequest validates and builds a media request.
func NewMediaRequest(fetchID, network, accountID, mediaRef string, maxBytes uint64) (MediaRequest, error) {
	return checked(MediaRequest{FetchID: fetchID, Network: network, AccountID: accountID, MediaRef: mediaRef, MaxBytes: maxBytes})
}

// Validate checks the identifiers, the reference and the byte cap.
func (r MediaRequest) Validate() error {
	if err := checkUUID("fetch id", r.FetchID); err != nil {
		return err
	}
	if err := checkNetworkID("network id", r.Network); err != nil {
		return err
	}
	if err := checkText("account id", r.AccountID, 1, 128); err != nil {
		return err
	}
	if err := checkText("media ref", r.MediaRef, 1, 512); err != nil {
		return err
	}
	if r.MaxBytes == 0 || r.MaxBytes > protocol.MediaMaxBytes {
		return invalid("media max bytes")
	}
	return nil
}
