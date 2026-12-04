package server

import (
	"errors"

	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

var errUnknownStep = errors.New("network produced an unknown login step")

// The network package's DTOs are the host's contract with networks. These helpers map them to
// the §5.2.1 bodies that cross the socket. Each produced body is validated when it is encoded.

func descriptorOf(module Network) protocol.NetworkDescriptor {
	descriptor := module.Descriptor()
	flows := make([]protocol.LoginFlow, 0, len(descriptor.LoginFlows))
	for _, flow := range descriptor.LoginFlows {
		flows = append(flows, protocol.LoginFlow{ID: flow.ID, Label: flow.Label, Kind: string(flow.Kind)})
	}
	return protocol.NetworkDescriptor{
		ID:            descriptor.ID,
		Name:          descriptor.Name,
		LoginFlows:    flows,
		SendSupported: descriptor.SendSupported,
	}
}

func eventOf(ev network.Event) protocol.Event {
	return protocol.Event{
		Network:   ev.Network,
		AccountID: ev.AccountID,
		Kind:      string(ev.Kind),
		Payload:   ev.Payload,
	}
}

func accountStateOf(state network.AccountState) protocol.AccountState {
	return protocol.AccountState{
		Network:     state.Network,
		AccountID:   state.AccountID,
		State:       string(state.State),
		DisplayName: optionalString(state.DisplayName),
	}
}

func loginStepOf(step network.LoginStep) (protocol.LoginStep, error) {
	switch value := step.(type) {
	case network.DisplayQR:
		return protocol.DisplayQR{Type: "display_qr", Data: value.Data, ExpiresAt: value.ExpiresAt}, nil
	case network.DisplayCode:
		return protocol.DisplayCode{Type: "display_code", Code: value.Code, ExpiresAt: optionalString(value.ExpiresAt)}, nil
	case network.UserInput:
		fields := make([]protocol.LoginField, 0, len(value.Fields))
		for _, field := range value.Fields {
			fields = append(fields, protocol.LoginField{
				ID:          field.ID,
				Label:       field.Label,
				Kind:        string(field.Kind),
				Placeholder: optionalString(field.Placeholder),
				MaxLength:   field.MaxLength,
				Secret:      field.Secret,
			})
		}
		return protocol.UserInput{Type: "user_input", Fields: fields, SubmitLabel: value.SubmitLabel}, nil
	case network.Wait:
		return protocol.Wait{Type: "wait", Message: optionalString(value.Message)}, nil
	case network.Complete:
		return protocol.Complete{Type: "complete", AccountID: value.AccountID, DisplayName: value.DisplayName}, nil
	case network.Failed:
		return protocol.Failed{Type: "failed", Code: value.Code, Message: optionalString(value.Message)}, nil
	case network.Cancelled:
		return protocol.Cancelled{Type: "cancelled"}, nil
	default:
		return nil, errUnknownStep
	}
}

func sendRequestOf(body protocol.Send) network.SendRequest {
	return network.SendRequest{
		RequestID:       string(body.RequestID),
		Network:         body.Network,
		AccountID:       body.AccountID,
		ConversationRef: body.ConversationRef,
		Text:            body.Text,
		ReplyToRef:      derefString(body.ReplyToRef),
	}
}

func sendResultOf(requestID protocol.WireUUID, result network.SendResult) protocol.SendResult {
	return protocol.SendResult{
		RequestID: requestID,
		Outcome:   string(result.Outcome),
		RemoteID:  optionalString(result.RemoteID),
		ErrorCode: optionalString(result.ErrorCode),
	}
}

func mediaRequestOf(body protocol.MediaFetch) network.MediaRequest {
	return network.MediaRequest{
		FetchID:   string(body.FetchID),
		Network:   body.Network,
		AccountID: body.AccountID,
		MediaRef:  body.MediaRef,
		MaxBytes:  body.MaxBytes,
	}
}

// optionalString maps the empty string to an absent optional field.
func optionalString(value string) *string {
	if value == "" {
		return nil
	}
	return &value
}

func derefString(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}
