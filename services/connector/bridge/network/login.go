package network

import (
	"slices"

	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// LoginStep is one sign-in step. The concrete types are the seven variants of §5.2. The
// method is unexported, so only this package defines variants.
type LoginStep interface {
	Validate() error
	loginStep()
}

// FieldKind is the kind of one user_input field.
type FieldKind string

// Field kinds.
const (
	FieldText  FieldKind = "text"
	FieldPhone FieldKind = "phone"
	FieldCode  FieldKind = "code"
)

// DisplayQR shows a QR payload until ExpiresAt (RFC 3339).
type DisplayQR struct {
	Data      string
	ExpiresAt string
}

// NewDisplayQR validates and builds a display_qr step.
func NewDisplayQR(data, expiresAt string) (DisplayQR, error) {
	return checked(DisplayQR{Data: data, ExpiresAt: expiresAt})
}

// Validate checks the payload and the expiry.
func (s DisplayQR) Validate() error {
	if err := checkText("qr data", s.Data, 1, 4096); err != nil {
		return err
	}
	return checkText("qr expiry", s.ExpiresAt, 1, 64)
}

func (DisplayQR) loginStep() {}

// DisplayCode shows a pairing code. ExpiresAt is empty when absent.
type DisplayCode struct {
	Code      string
	ExpiresAt string
}

// NewDisplayCode validates and builds a display_code step.
func NewDisplayCode(code, expiresAt string) (DisplayCode, error) {
	return checked(DisplayCode{Code: code, ExpiresAt: expiresAt})
}

// Validate checks the code and the optional expiry.
func (s DisplayCode) Validate() error {
	if err := checkText("pairing code", s.Code, 1, 32); err != nil {
		return err
	}
	return checkOptionalText("code expiry", s.ExpiresAt, 64)
}

func (DisplayCode) loginStep() {}

// InputField is one input of a user_input step.
type InputField struct {
	ID          string
	Label       string
	Kind        FieldKind
	Placeholder string
	MaxLength   uint16
	Secret      bool
}

// NewInputField validates and builds one input field. Placeholder is empty when absent.
func NewInputField(id, label string, kind FieldKind, placeholder string, maxLength uint16, secret bool) (InputField, error) {
	return checked(InputField{ID: id, Label: label, Kind: kind, Placeholder: placeholder, MaxLength: maxLength, Secret: secret})
}

// Validate checks every field property against its bound.
func (f InputField) Validate() error {
	if err := checkSnakeID("field id", f.ID, 32); err != nil {
		return err
	}
	if err := checkText("field label", f.Label, 1, 64); err != nil {
		return err
	}
	if !oneOf(f.Kind, FieldText, FieldPhone, FieldCode) {
		return invalid("field kind")
	}
	if err := checkOptionalText("field placeholder", f.Placeholder, 64); err != nil {
		return err
	}
	if f.MaxLength == 0 || f.MaxLength > 256 {
		return invalid("field max length")
	}
	return nil
}

// UserInput asks the user for values. Fields are copied on construction.
type UserInput struct {
	Fields      []InputField
	SubmitLabel string
}

// NewUserInput validates and builds a user_input step.
func NewUserInput(fields []InputField, submitLabel string) (UserInput, error) {
	return checked(UserInput{Fields: slices.Clone(fields), SubmitLabel: submitLabel})
}

// Validate checks the field count, every field and the submit label.
func (s UserInput) Validate() error {
	if len(s.Fields) == 0 || len(s.Fields) > protocol.LoginFieldsMax {
		return invalid("login fields")
	}
	for _, field := range s.Fields {
		if err := field.Validate(); err != nil {
			return err
		}
	}
	return checkText("submit label", s.SubmitLabel, 1, 32)
}

func (UserInput) loginStep() {}

// Wait shows a waiting state. Message is empty when absent.
type Wait struct {
	Message string
}

// NewWait validates and builds a wait step.
func NewWait(message string) (Wait, error) {
	return checked(Wait{Message: message})
}

// Validate checks the optional message.
func (s Wait) Validate() error {
	return checkOptionalText("wait message", s.Message, 256)
}

func (Wait) loginStep() {}

// Complete reports a finished sign-in.
type Complete struct {
	AccountID   string
	DisplayName string
}

// NewComplete validates and builds a complete step.
func NewComplete(accountID, displayName string) (Complete, error) {
	return checked(Complete{AccountID: accountID, DisplayName: displayName})
}

// Validate checks the account id and display name.
func (s Complete) Validate() error {
	if err := checkText("account id", s.AccountID, 1, 128); err != nil {
		return err
	}
	return checkText("display name", s.DisplayName, 1, 128)
}

func (Complete) loginStep() {}

// Failed reports a failed sign-in. Message is empty when absent.
type Failed struct {
	Code    string
	Message string
}

// NewFailed validates and builds a failed step.
func NewFailed(code, message string) (Failed, error) {
	return checked(Failed{Code: code, Message: message})
}

// Validate checks the code and the optional message.
func (s Failed) Validate() error {
	if err := checkSnakeID("failure code", s.Code, 64); err != nil {
		return err
	}
	return checkOptionalText("failure message", s.Message, 512)
}

func (Failed) loginStep() {}

// Cancelled reports a cancelled sign-in. It has no fields.
type Cancelled struct{}

// NewCancelled builds a cancelled step.
func NewCancelled() Cancelled { return Cancelled{} }

// Validate always succeeds.
func (Cancelled) Validate() error { return nil }

func (Cancelled) loginStep() {}
