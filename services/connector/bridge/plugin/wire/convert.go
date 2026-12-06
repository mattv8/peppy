package wire

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// Converters between the network DTOs and the wire bodies. The *ToWire functions mirror
// server/convert.go. The *FromWire functions handle untrusted plugin input: they build every
// network value through the network constructors, so a rejected value wraps network.ErrInvalid.

var errUnknownLoginStep = errors.New("wire: unknown login step")

// DescriptorToWire converts a network descriptor to its wire body.
func DescriptorToWire(d network.NetworkDescriptor) protocol.NetworkDescriptor {
	flows := make([]protocol.LoginFlow, 0, len(d.LoginFlows))
	for _, flow := range d.LoginFlows {
		flows = append(flows, protocol.LoginFlow{ID: flow.ID, Label: flow.Label, Kind: string(flow.Kind)})
	}
	return protocol.NetworkDescriptor{
		ID:            d.ID,
		Name:          d.Name,
		LoginFlows:    flows,
		SendSupported: d.SendSupported,
	}
}

// DescriptorFromWire validates a wire descriptor and converts it to a network descriptor.
func DescriptorFromWire(d protocol.NetworkDescriptor) (network.NetworkDescriptor, error) {
	flows := make([]network.LoginFlow, 0, len(d.LoginFlows))
	for _, flow := range d.LoginFlows {
		converted, err := network.NewLoginFlow(flow.ID, flow.Label, network.LoginFlowKind(flow.Kind))
		if err != nil {
			return network.NetworkDescriptor{}, err
		}
		flows = append(flows, converted)
	}
	return network.NewNetworkDescriptor(d.ID, d.Name, flows, d.SendSupported)
}

// LoginStepToWire encodes a network login step as its wire JSON, the body of sink_login_step.
func LoginStepToWire(step network.LoginStep) (json.RawMessage, error) {
	if step == nil {
		return nil, errUnknownLoginStep
	}
	if err := step.Validate(); err != nil {
		return nil, err
	}
	var body any
	switch value := step.(type) {
	case network.DisplayQR:
		body = protocol.DisplayQR{Type: "display_qr", Data: value.Data, ExpiresAt: value.ExpiresAt}
	case network.DisplayCode:
		body = protocol.DisplayCode{Type: "display_code", Code: value.Code, ExpiresAt: optionalText(value.ExpiresAt)}
	case network.UserInput:
		fields := make([]protocol.LoginField, 0, len(value.Fields))
		for _, field := range value.Fields {
			fields = append(fields, protocol.LoginField{
				ID:          field.ID,
				Label:       field.Label,
				Kind:        string(field.Kind),
				Placeholder: optionalText(field.Placeholder),
				MaxLength:   field.MaxLength,
				Secret:      field.Secret,
			})
		}
		body = protocol.UserInput{Type: "user_input", Fields: fields, SubmitLabel: value.SubmitLabel}
	case network.Wait:
		body = protocol.Wait{Type: "wait", Message: optionalText(value.Message)}
	case network.Complete:
		body = protocol.Complete{Type: "complete", AccountID: value.AccountID, DisplayName: value.DisplayName}
	case network.Failed:
		body = protocol.Failed{Type: "failed", Code: value.Code, Message: optionalText(value.Message)}
	case network.Cancelled:
		body = protocol.Cancelled{Type: "cancelled"}
	default:
		return nil, errUnknownLoginStep
	}
	return json.Marshal(body)
}

// LoginStepFromWire decodes and validates a login step's wire JSON. The type selects the variant,
// and unknown keys are refused.
func LoginStepFromWire(raw json.RawMessage) (network.LoginStep, error) {
	var head map[string]json.RawMessage
	if err := json.Unmarshal(raw, &head); err != nil || head == nil {
		return nil, decodeRejected("login step must be an object")
	}
	var kind string
	if err := json.Unmarshal(head["type"], &kind); err != nil {
		return nil, decodeRejected("login step type")
	}
	switch kind {
	case "display_qr":
		var body protocol.DisplayQR
		if err := decodeWire(raw, &body); err != nil {
			return nil, err
		}
		return stepOrErr(network.NewDisplayQR(body.Data, body.ExpiresAt))
	case "display_code":
		var body protocol.DisplayCode
		if err := decodeWire(raw, &body); err != nil {
			return nil, err
		}
		return stepOrErr(network.NewDisplayCode(body.Code, textValue(body.ExpiresAt)))
	case "user_input":
		var body protocol.UserInput
		if err := decodeWire(raw, &body); err != nil {
			return nil, err
		}
		fields := make([]network.InputField, 0, len(body.Fields))
		for _, field := range body.Fields {
			converted, err := network.NewInputField(field.ID, field.Label, network.FieldKind(field.Kind), textValue(field.Placeholder), field.MaxLength, field.Secret)
			if err != nil {
				return nil, err
			}
			fields = append(fields, converted)
		}
		return stepOrErr(network.NewUserInput(fields, body.SubmitLabel))
	case "wait":
		var body protocol.Wait
		if err := decodeWire(raw, &body); err != nil {
			return nil, err
		}
		return stepOrErr(network.NewWait(textValue(body.Message)))
	case "complete":
		var body protocol.Complete
		if err := decodeWire(raw, &body); err != nil {
			return nil, err
		}
		return stepOrErr(network.NewComplete(body.AccountID, body.DisplayName))
	case "failed":
		var body protocol.Failed
		if err := decodeWire(raw, &body); err != nil {
			return nil, err
		}
		return stepOrErr(network.NewFailed(body.Code, textValue(body.Message)))
	case "cancelled":
		var body protocol.Cancelled
		if err := decodeWire(raw, &body); err != nil {
			return nil, err
		}
		return network.NewCancelled(), nil
	default:
		return nil, decodeRejected("login step type")
	}
}

// AccountStateToWire converts a network account state to its wire body.
func AccountStateToWire(state network.AccountState) protocol.AccountState {
	return protocol.AccountState{
		Network:     state.Network,
		AccountID:   state.AccountID,
		State:       string(state.State),
		DisplayName: optionalText(state.DisplayName),
	}
}

// AccountStateFromWire validates a wire account state and converts it.
func AccountStateFromWire(state protocol.AccountState) (network.AccountState, error) {
	return network.NewAccountState(state.Network, state.AccountID, network.AccountStatus(state.State), textValue(state.DisplayName))
}

// EventToWire converts a network event to its wire body. The host assigns the sequence number,
// so Seq is zero.
func EventToWire(ev network.Event) protocol.Event {
	return protocol.Event{
		Network:   ev.Network,
		AccountID: ev.AccountID,
		Kind:      string(ev.Kind),
		Payload:   ev.Payload,
	}
}

// EventFromWire validates a wire event and converts it. The kind selects the payload type, and
// the payload must decode strictly into that type and pass its validation. Seq is ignored.
func EventFromWire(e protocol.Event) (network.Event, error) {
	ev, err := network.NewEvent(e.Network, e.AccountID, network.EventKind(e.Kind), e.Payload)
	if err != nil {
		return network.Event{}, err
	}
	if err := checkEventPayload(ev.Kind, ev.Payload); err != nil {
		return network.Event{}, err
	}
	return ev, nil
}

// SendRequestToWire converts a network send request to its wire body.
func SendRequestToWire(req network.SendRequest) SendRequest {
	return SendRequest{
		RequestID:       protocol.WireUUID(req.RequestID),
		Network:         req.Network,
		AccountID:       req.AccountID,
		ConversationRef: req.ConversationRef,
		Text:            req.Text,
		ReplyToRef:      optionalText(req.ReplyToRef),
	}
}

// SendRequestFromWire validates a wire send request and converts it.
func SendRequestFromWire(req SendRequest) (network.SendRequest, error) {
	return network.NewSendRequest(string(req.RequestID), req.Network, req.AccountID, req.ConversationRef, req.Text, textValue(req.ReplyToRef))
}

// SendResultToWire converts a network send result to its wire body.
func SendResultToWire(result network.SendResult) SendResult {
	return SendResult{
		RequestID: protocol.WireUUID(result.RequestID),
		Outcome:   string(result.Outcome),
		RemoteID:  optionalText(result.RemoteID),
		ErrorCode: optionalText(result.ErrorCode),
	}
}

// SendResultFromWire validates a wire send result and converts it. The protocol validation runs
// first, so an explicit empty remoteId or errorCode is refused, not normalised to absent.
func SendResultFromWire(result SendResult) (network.SendResult, error) {
	if err := result.Validate(); err != nil {
		return network.SendResult{}, fmt.Errorf("%w: %w", network.ErrInvalid, err)
	}
	return network.NewSendResult(string(result.RequestID), network.SendOutcome(result.Outcome), textValue(result.RemoteID), textValue(result.ErrorCode))
}

// MediaRequestToWire converts a network media request to its wire body.
func MediaRequestToWire(req network.MediaRequest) FetchMediaRequest {
	return FetchMediaRequest{
		FetchID:   protocol.WireUUID(req.FetchID),
		Network:   req.Network,
		AccountID: req.AccountID,
		MediaRef:  req.MediaRef,
		MaxBytes:  req.MaxBytes,
	}
}

// MediaRequestFromWire validates a wire media request and converts it.
func MediaRequestFromWire(req FetchMediaRequest) (network.MediaRequest, error) {
	return network.NewMediaRequest(string(req.FetchID), req.Network, req.AccountID, req.MediaRef, req.MaxBytes)
}

// checkEventPayload decodes the payload strictly as the type its kind names and validates it.
func checkEventPayload(kind network.EventKind, payload json.RawMessage) error {
	switch kind {
	case network.EventMessage:
		return checkPayload[network.MessagePayload](payload)
	case network.EventMessageUpdate:
		return checkPayload[network.MessageUpdatePayload](payload)
	case network.EventReactions:
		return checkPayload[network.ReactionsPayload](payload)
	case network.EventRead:
		return checkPayload[network.ReadPayload](payload)
	case network.EventConversation:
		return checkPayload[network.ConversationPayload](payload)
	default:
		return decodeRejected("event kind")
	}
}

type payloadValidator interface {
	Validate() error
}

func checkPayload[T payloadValidator](payload json.RawMessage) error {
	var value T
	if err := decodeWire(payload, &value); err != nil {
		return err
	}
	return value.Validate()
}

// decodeWire decodes exactly one JSON value into v, refusing unknown keys and trailing data.
// Every failure wraps network.ErrInvalid.
func decodeWire(raw []byte, v any) error {
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(v); err != nil {
		return fmt.Errorf("%w: %w", network.ErrInvalid, err)
	}
	if _, err := decoder.Token(); !errors.Is(err, io.EOF) {
		return decodeRejected("trailing data")
	}
	return nil
}

// decodeRejected reports a wire value that does not decode as the expected body.
func decodeRejected(reason string) error {
	return fmt.Errorf("wire: %s: %w", reason, network.ErrInvalid)
}

// stepOrErr returns the step, or nil with the error, so a failed build never yields a step.
func stepOrErr[T network.LoginStep](step T, err error) (network.LoginStep, error) {
	if err != nil {
		return nil, err
	}
	return step, nil
}

// optionalText maps the empty string to an absent optional field.
func optionalText(value string) *string {
	if value == "" {
		return nil
	}
	return &value
}

// textValue maps an absent optional field to the empty string.
func textValue(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}
