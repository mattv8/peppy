package protocol

import (
	"encoding/json"
	"fmt"
)

// Hello authenticates the connection. Its token and store key are base64 of 32 bytes.
type Hello struct {
	Token        string      `json:"token"`
	StoreKey     string      `json:"storeKey"`
	Networks     *[]string   `json:"networks,omitempty"`
	AckedThrough *DecimalU64 `json:"ackedThrough,omitempty"`
}

// WireType is "hello".
func (Hello) WireType() string { return "hello" }

// MarshalJSON writes an empty network list as [], never null.
func (b Hello) MarshalJSON() ([]byte, error) {
	type plain Hello
	if b.Networks != nil && *b.Networks == nil {
		networks := []string{}
		b.Networks = &networks
	}
	return json.Marshal(plain(b))
}

// Validate checks the token, store key and network list.
func (b Hello) Validate() error {
	if err := exactBase64(b.Token, 32); err != nil {
		return err
	}
	if err := exactBase64(b.StoreKey, 32); err != nil {
		return err
	}
	if b.Networks != nil {
		return validateNetworkIDs(*b.Networks)
	}
	return nil
}

// HelloOk advertises the networks the bridge can run.
type HelloOk struct {
	BridgeVersion string              `json:"bridgeVersion"`
	Networks      []NetworkDescriptor `json:"networks"`
}

// WireType is "hello_ok".
func (HelloOk) WireType() string { return "hello_ok" }

// MarshalJSON writes an empty network list as [], never null.
func (b HelloOk) MarshalJSON() ([]byte, error) {
	type plain HelloOk
	if b.Networks == nil {
		b.Networks = []NetworkDescriptor{}
	}
	return json.Marshal(plain(b))
}

// Validate checks the version and every descriptor.
func (b HelloOk) Validate() error {
	if err := checkText(b.BridgeVersion, 1, 32); err != nil {
		return err
	}
	if len(b.Networks) > NetworksMax {
		return invalid("networks")
	}
	for _, network := range b.Networks {
		if err := validateNetworkID(network.ID); err != nil {
			return err
		}
		if err := checkText(network.Name, 1, 64); err != nil {
			return err
		}
		if len(network.LoginFlows) > 8 {
			return invalid("login flows")
		}
		for _, flow := range network.LoginFlows {
			if err := checkSnakeID(flow.ID, 32); err != nil {
				return err
			}
			if err := checkText(flow.Label, 1, 64); err != nil {
				return err
			}
			if !oneOf(flow.Kind, "qr", "code", "input") {
				return invalid("flow kind")
			}
		}
	}
	return nil
}

// NetworkDescriptor is one network in hello_ok.
type NetworkDescriptor struct {
	ID            string      `json:"id"`
	Name          string      `json:"name"`
	LoginFlows    []LoginFlow `json:"loginFlows"`
	SendSupported bool        `json:"sendSupported"`
}

// MarshalJSON writes an empty login flow list as [], never null.
func (b NetworkDescriptor) MarshalJSON() ([]byte, error) {
	type plain NetworkDescriptor
	if b.LoginFlows == nil {
		b.LoginFlows = []LoginFlow{}
	}
	return json.Marshal(plain(b))
}

// LoginFlow is one sign-in method a network offers.
type LoginFlow struct {
	ID    string `json:"id"`
	Label string `json:"label"`
	Kind  string `json:"kind"`
}

// LoginStart opens a sign-in.
type LoginStart struct {
	LoginID WireUUID `json:"loginId"`
	Network string   `json:"network"`
	Flow    string   `json:"flow"`
}

// WireType is "login_start".
func (LoginStart) WireType() string { return "login_start" }

// Validate checks the network and flow ids.
func (b LoginStart) Validate() error {
	if err := validateNetworkID(b.Network); err != nil {
		return err
	}
	return checkSnakeID(b.Flow, 32)
}

// LoginInput submits values for a user_input step.
type LoginInput struct {
	LoginID WireUUID          `json:"loginId"`
	Fields  map[string]string `json:"fields"`
}

// WireType is "login_input".
func (LoginInput) WireType() string { return "login_input" }

// Validate checks the field count, keys and value lengths.
func (b LoginInput) Validate() error {
	if len(b.Fields) == 0 || len(b.Fields) > LoginFieldsMax {
		return invalid("login fields")
	}
	for key, value := range b.Fields {
		if err := checkSnakeID(key, 32); err != nil {
			return err
		}
		if err := checkText(value, 0, LoginFieldValueMaxChars); err != nil {
			return err
		}
	}
	return nil
}

// LoginCancel cancels an open sign-in.
type LoginCancel struct {
	LoginID WireUUID `json:"loginId"`
}

// WireType is "login_cancel".
func (LoginCancel) WireType() string { return "login_cancel" }

// Validate has no bounds beyond the id.
func (LoginCancel) Validate() error { return nil }

// AccountState reports one account's state.
type AccountState struct {
	Network     string  `json:"network"`
	AccountID   string  `json:"accountId"`
	State       string  `json:"state"`
	DisplayName *string `json:"displayName,omitempty"`
}

// WireType is "account_state".
func (AccountState) WireType() string { return "account_state" }

// Validate checks the identifiers, the state and the optional display name.
func (b AccountState) Validate() error {
	if err := validateNetworkID(b.Network); err != nil {
		return err
	}
	if err := checkText(b.AccountID, 1, 128); err != nil {
		return err
	}
	if !oneOf(b.State, "connected", "connecting", "logged_out", "bad_credentials", "paused") {
		return invalid("account state")
	}
	return checkOptionalText(b.DisplayName, 1, 128)
}

// Event carries one network event. Payload is a JSON object.
type Event struct {
	Seq       DecimalU64      `json:"seq"`
	Network   string          `json:"network"`
	AccountID string          `json:"accountId"`
	Kind      string          `json:"kind"`
	Payload   json.RawMessage `json:"payload"`
}

// WireType is "event".
func (Event) WireType() string { return "event" }

// Validate checks identifiers, the kind and the payload object and size.
func (b Event) Validate() error {
	if err := validateNetworkID(b.Network); err != nil {
		return err
	}
	if err := checkText(b.AccountID, 1, 128); err != nil {
		return err
	}
	if !oneOf(b.Kind, "message", "message_update", "reactions", "read", "conversation") {
		return invalid("event kind")
	}
	if !isJSONObject(b.Payload) {
		return invalid("event payload")
	}
	// The size is the payload as written on the wire, which is what RawMessage keeps.
	if len(b.Payload) > EventPayloadMaxBytes {
		return invalid("event payload size")
	}
	return nil
}

// Ack acknowledges one event sequence.
type Ack struct {
	Seq DecimalU64 `json:"seq"`
}

// WireType is "ack".
func (Ack) WireType() string { return "ack" }

// Validate has no bounds beyond the sequence type.
func (Ack) Validate() error { return nil }

// MediaFetch asks the bridge to stream one media object.
type MediaFetch struct {
	FetchID   WireUUID `json:"fetchId"`
	Network   string   `json:"network"`
	AccountID string   `json:"accountId"`
	MediaRef  string   `json:"mediaRef"`
	MaxBytes  uint64   `json:"maxBytes"`
}

// WireType is "media_fetch".
func (MediaFetch) WireType() string { return "media_fetch" }

// Validate checks identifiers, the reference and the byte cap.
func (b MediaFetch) Validate() error {
	if err := validateNetworkID(b.Network); err != nil {
		return err
	}
	if err := checkText(b.AccountID, 1, 128); err != nil {
		return err
	}
	if err := checkText(b.MediaRef, 1, 512); err != nil {
		return err
	}
	if b.MaxBytes == 0 || b.MaxBytes > MediaMaxBytes {
		return invalid("max bytes")
	}
	return nil
}

// MediaChunk carries one contiguous piece of a media object.
type MediaChunk struct {
	FetchID    WireUUID `json:"fetchId"`
	Offset     uint64   `json:"offset"`
	DataBase64 string   `json:"dataBase64"`
	Last       bool     `json:"last"`
}

// WireType is "media_chunk".
func (MediaChunk) WireType() string { return "media_chunk" }

// Validate checks the offset, then the decoded size against what remains of the object.
func (b MediaChunk) Validate() error {
	if b.Offset > MediaMaxBytes {
		return invalid("media offset")
	}
	decoded, err := decodeChunk(b.DataBase64)
	if err != nil {
		return err
	}
	if uint64(len(decoded)) > MediaMaxBytes-b.Offset {
		return invalid("media chunk size")
	}
	return nil
}

// MediaError ends a fetch with an error code.
type MediaError struct {
	FetchID WireUUID `json:"fetchId"`
	Code    string   `json:"code"`
}

// WireType is "media_error".
func (MediaError) WireType() string { return "media_error" }

// Validate checks the code.
func (b MediaError) Validate() error { return checkSnakeID(b.Code, 64) }

// MediaCancel aborts a fetch.
type MediaCancel struct {
	FetchID WireUUID `json:"fetchId"`
}

// WireType is "media_cancel".
func (MediaCancel) WireType() string { return "media_cancel" }

// Validate has no bounds beyond the id.
func (MediaCancel) Validate() error { return nil }

// Send asks the bridge to send one text message.
type Send struct {
	RequestID       WireUUID `json:"requestId"`
	Network         string   `json:"network"`
	AccountID       string   `json:"accountId"`
	ConversationRef string   `json:"conversationRef"`
	Text            string   `json:"text"`
	ReplyToRef      *string  `json:"replyToRef,omitempty"`
}

// WireType is "send".
func (Send) WireType() string { return "send" }

// Validate checks identifiers, the text and the optional reply reference.
func (b Send) Validate() error {
	if err := validateNetworkID(b.Network); err != nil {
		return err
	}
	if err := checkText(b.AccountID, 1, 128); err != nil {
		return err
	}
	if err := checkText(b.ConversationRef, 1, 256); err != nil {
		return err
	}
	if err := checkText(b.Text, 1, SendTextMaxChars); err != nil {
		return err
	}
	return checkOptionalText(b.ReplyToRef, 1, 256)
}

// SendResult reports the outcome of one send attempt.
type SendResult struct {
	RequestID WireUUID `json:"requestId"`
	Outcome   string   `json:"outcome"`
	RemoteID  *string  `json:"remoteId,omitempty"`
	ErrorCode *string  `json:"errorCode,omitempty"`
}

// WireType is "send_result".
func (SendResult) WireType() string { return "send_result" }

// Validate checks the outcome, the remote id and the error code.
func (b SendResult) Validate() error {
	if !oneOf(b.Outcome, "sent", "failed", "unknown") {
		return invalid("send outcome")
	}
	if err := checkOptionalText(b.RemoteID, 1, 256); err != nil {
		return err
	}
	if b.ErrorCode != nil {
		return checkSnakeID(*b.ErrorCode, 64)
	}
	return nil
}

// Logout erases one account.
type Logout struct {
	Network   string `json:"network"`
	AccountID string `json:"accountId"`
}

// WireType is "logout".
func (Logout) WireType() string { return "logout" }

// Validate checks identifiers.
func (b Logout) Validate() error {
	if err := validateNetworkID(b.Network); err != nil {
		return err
	}
	return checkText(b.AccountID, 1, 128)
}

// Pause pauses every network. Its body is empty.
type Pause struct{}

// WireType is "pause".
func (Pause) WireType() string { return "pause" }

// Validate has no bounds.
func (Pause) Validate() error { return nil }

// Resume resumes every network. Its body is empty.
type Resume struct{}

// WireType is "resume".
func (Resume) WireType() string { return "resume" }

// Validate has no bounds.
func (Resume) Validate() error { return nil }

// ErrorBody reports a refused frame or failed request.
type ErrorBody struct {
	Code    string `json:"code"`
	Message string `json:"message"`
}

// WireType is "error".
func (ErrorBody) WireType() string { return "error" }

// Validate checks the code and message.
func (b ErrorBody) Validate() error {
	if err := checkSnakeID(b.Code, 64); err != nil {
		return err
	}
	return checkText(b.Message, 0, 512)
}

// invalid reports a bounds failure with a fixed reason.
func invalid(reason string) error {
	return fmt.Errorf("%w: %s", ErrInvalid, reason)
}
