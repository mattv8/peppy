package protocol

import (
	"encoding/json"
	"fmt"
)

// LoginStep is one sign-in step. The concrete types are the seven variants of §5.2 and
// hosted-api's LoginStep. Each carries its own Type, which Validate checks.
type LoginStep interface {
	Validate() error
}

// LoginStepFrame is the login_step body: any number of steps per login, in stepSeq order.
type LoginStepFrame struct {
	LoginID WireUUID  `json:"loginId"`
	StepSeq uint32    `json:"stepSeq"`
	Step    LoginStep `json:"step"`
}

// WireType is "login_step".
func (LoginStepFrame) WireType() string { return "login_step" }

// Validate checks the step.
func (b LoginStepFrame) Validate() error {
	if b.Step == nil {
		return invalid("missing step")
	}
	return b.Step.Validate()
}

// UnmarshalJSON decodes the frame with the same exact-key rules, then selects the step variant
// by its type.
func (b *LoginStepFrame) UnmarshalJSON(raw []byte) error {
	var wire struct {
		LoginID WireUUID        `json:"loginId"`
		StepSeq uint32          `json:"stepSeq"`
		Step    json.RawMessage `json:"step"`
	}
	if err := decodeStrict(raw, &wire); err != nil {
		return err
	}
	step, err := decodeLoginStep(wire.Step)
	if err != nil {
		return err
	}
	*b = LoginStepFrame{LoginID: wire.LoginID, StepSeq: wire.StepSeq, Step: step}
	return nil
}

// LoginField is one input of a user_input step.
type LoginField struct {
	ID          string  `json:"id"`
	Label       string  `json:"label"`
	Kind        string  `json:"kind"`
	Placeholder *string `json:"placeholder,omitempty"`
	MaxLength   uint16  `json:"maxLength"`
	Secret      bool    `json:"secret"`
}

// DisplayQR shows a QR payload until it expires.
type DisplayQR struct {
	Type      string `json:"type"`
	Data      string `json:"data"`
	ExpiresAt string `json:"expiresAt"`
}

// Validate checks the payload and expiry.
func (s DisplayQR) Validate() error {
	if s.Type != "display_qr" {
		return invalid("step type")
	}
	if err := checkText(s.Data, 1, 4096); err != nil {
		return err
	}
	return checkText(s.ExpiresAt, 1, 64)
}

// DisplayCode shows a pairing code.
type DisplayCode struct {
	Type      string  `json:"type"`
	Code      string  `json:"code"`
	ExpiresAt *string `json:"expiresAt,omitempty"`
}

// Validate checks the code and optional expiry.
func (s DisplayCode) Validate() error {
	if s.Type != "display_code" {
		return invalid("step type")
	}
	if err := checkText(s.Code, 1, 32); err != nil {
		return err
	}
	return checkOptionalText(s.ExpiresAt, 1, 64)
}

// UserInput asks the user for values.
type UserInput struct {
	Type        string       `json:"type"`
	Fields      []LoginField `json:"fields"`
	SubmitLabel string       `json:"submitLabel"`
}

// Validate checks the fields and the submit label.
func (s UserInput) Validate() error {
	if s.Type != "user_input" {
		return invalid("step type")
	}
	if len(s.Fields) == 0 || len(s.Fields) > LoginFieldsMax {
		return invalid("login fields")
	}
	for _, field := range s.Fields {
		if err := checkSnakeID(field.ID, 32); err != nil {
			return err
		}
		if err := checkText(field.Label, 1, 64); err != nil {
			return err
		}
		if err := checkOptionalText(field.Placeholder, 1, 64); err != nil {
			return err
		}
		if field.MaxLength == 0 || int(field.MaxLength) > LoginFieldValueMaxChars {
			return invalid("field max length")
		}
		if !oneOf(field.Kind, "text", "phone", "code") {
			return invalid("field kind")
		}
	}
	return checkText(s.SubmitLabel, 1, 32)
}

// Wait shows a waiting state with an optional message.
type Wait struct {
	Type    string  `json:"type"`
	Message *string `json:"message,omitempty"`
}

// Validate checks the optional message.
func (s Wait) Validate() error {
	if s.Type != "wait" {
		return invalid("step type")
	}
	return checkOptionalText(s.Message, 1, 256)
}

// Complete reports a finished sign-in.
type Complete struct {
	Type        string `json:"type"`
	AccountID   string `json:"accountId"`
	DisplayName string `json:"displayName"`
}

// Validate checks the account and display name.
func (s Complete) Validate() error {
	if s.Type != "complete" {
		return invalid("step type")
	}
	if err := checkText(s.AccountID, 1, 128); err != nil {
		return err
	}
	return checkText(s.DisplayName, 1, 128)
}

// Failed reports a failed sign-in.
type Failed struct {
	Type    string  `json:"type"`
	Code    string  `json:"code"`
	Message *string `json:"message,omitempty"`
}

// Validate checks the code and optional message.
func (s Failed) Validate() error {
	if s.Type != "failed" {
		return invalid("step type")
	}
	if err := checkSnakeID(s.Code, 64); err != nil {
		return err
	}
	return checkOptionalText(s.Message, 1, 512)
}

// Cancelled reports a cancelled sign-in. Its only key is type.
type Cancelled struct {
	Type string `json:"type"`
}

// Validate checks the type.
func (s Cancelled) Validate() error {
	if s.Type != "cancelled" {
		return invalid("step type")
	}
	return nil
}

// decodeLoginStep selects the variant by its type, then decodes it with exact keys.
func decodeLoginStep(raw json.RawMessage) (LoginStep, error) {
	var head map[string]json.RawMessage
	if err := json.Unmarshal(raw, &head); err != nil || head == nil {
		return nil, invalid("step must be an object")
	}
	var kind string
	if err := json.Unmarshal(head["type"], &kind); err != nil {
		return nil, invalid("step type")
	}
	switch kind {
	case "display_qr":
		return decodeStep[DisplayQR](raw)
	case "display_code":
		return decodeStep[DisplayCode](raw)
	case "user_input":
		return decodeStep[UserInput](raw)
	case "wait":
		return decodeStep[Wait](raw)
	case "complete":
		return decodeStep[Complete](raw)
	case "failed":
		return decodeStep[Failed](raw)
	case "cancelled":
		return decodeStep[Cancelled](raw)
	default:
		return nil, fmt.Errorf("%w: unknown step type", ErrInvalid)
	}
}

// decodeStep decodes the chosen variant and returns it populated. The error is checked before
// the value is returned, so a failed decode never yields a step.
func decodeStep[T LoginStep](raw json.RawMessage) (LoginStep, error) {
	var step T
	if err := decodeStrict(raw, &step); err != nil {
		return nil, err
	}
	return step, nil
}
