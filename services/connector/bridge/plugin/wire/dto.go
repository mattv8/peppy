package wire

import (
	"encoding/json"
	"fmt"
	"path/filepath"
	"regexp"
	"strings"

	"github.com/mattv8/peppy/services/connector/bridge/internal/validate"
	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// Store kinds of a store_close body.
const (
	StoreKindAccount = "account"
	StoreKindPending = "pending"
)

const (
	leaseKeyBytes = 32
	dtoPathMax    = 4096
)

var (
	dtoPluginIDPattern = regexp.MustCompile(`^[a-z0-9.-]{1,128}$`)
	dtoVersionPattern  = regexp.MustCompile(`^(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$`)
)

// InitRequest is the init body: the host's handshake with a plugin process.
type InitRequest struct {
	API         int    `json:"api"`
	PluginID    string `json:"pluginId"`
	Version     string `json:"version"`
	Network     string `json:"network"`
	AccountsDir string `json:"accountsDir"`
}

// Validate checks the API version, the identifiers and the accounts directory.
func (r InitRequest) Validate() error {
	if r.API != Version {
		return dtoInvalid("init api")
	}
	if !dtoPluginIDPattern.MatchString(r.PluginID) {
		return dtoInvalid("plugin id")
	}
	if !dtoVersionPattern.MatchString(r.Version) {
		return dtoInvalid("plugin version")
	}
	if !validate.NetworkID(r.Network) {
		return dtoInvalid("network id")
	}
	return checkDTOAbsPath("accounts dir", r.AccountsDir)
}

// InitReply is the init reply: the plugin's API version and its network descriptor.
type InitReply struct {
	API        int                        `json:"api"`
	Descriptor protocol.NetworkDescriptor `json:"descriptor"`
}

// Validate checks the API version and converts the descriptor, which validates it.
func (r InitReply) Validate() error {
	if r.API != Version {
		return dtoInvalid("init api")
	}
	_, err := DescriptorFromWire(r.Descriptor)
	return err
}

// LoginStartRequest opens a sign-in with one of the network's flows.
type LoginStartRequest struct {
	LoginID string `json:"loginId"`
	Flow    string `json:"flow"`
}

// Validate checks the login id and the flow id.
func (r LoginStartRequest) Validate() error {
	if err := checkDTOUUID("login id", r.LoginID); err != nil {
		return err
	}
	if !validate.SnakeID(r.Flow, 32) {
		return dtoInvalid("login flow")
	}
	return nil
}

// LoginInputRequest submits values for a user_input step.
type LoginInputRequest struct {
	LoginID string            `json:"loginId"`
	Fields  map[string]string `json:"fields"`
}

// Validate checks the login id, the field count, the keys and the value lengths.
func (r LoginInputRequest) Validate() error {
	if err := checkDTOUUID("login id", r.LoginID); err != nil {
		return err
	}
	if len(r.Fields) == 0 || len(r.Fields) > protocol.LoginFieldsMax {
		return dtoInvalid("login fields")
	}
	for key, value := range r.Fields {
		if !validate.SnakeID(key, 32) {
			return dtoInvalid("field id")
		}
		if err := checkDTOText("field value", value, 0, protocol.LoginFieldValueMaxChars); err != nil {
			return err
		}
	}
	return nil
}

// LoginCancelRequest cancels an open sign-in.
type LoginCancelRequest struct {
	LoginID string `json:"loginId"`
}

// Validate checks the login id.
func (r LoginCancelRequest) Validate() error {
	return checkDTOUUID("login id", r.LoginID)
}

// SendRequest is the send body. It is the worker protocol's Send.
type SendRequest = protocol.Send

// SendResult is the send reply. It is the worker protocol's SendResult.
type SendResult = protocol.SendResult

// FetchMediaRequest is the fetch_media body. It is the worker protocol's MediaFetch.
type FetchMediaRequest = protocol.MediaFetch

// MediaChunk is one media_chunk body: a contiguous piece of the object. Call is the fetchId of the
// fetch_media request the chunk belongs to.
type MediaChunk struct {
	Call string `json:"call"`
	Data []byte `json:"data"`
}

// Validate checks the call id and the size of the chunk before base64.
func (c MediaChunk) Validate() error {
	if err := checkDTOUUID("call", c.Call); err != nil {
		return err
	}
	if len(c.Data) > MaxChunk {
		return dtoInvalid("media chunk size")
	}
	return nil
}

// LogoutRequest erases one account.
type LogoutRequest struct {
	AccountID string `json:"accountId"`
}

// Validate checks the account id.
func (r LogoutRequest) Validate() error {
	return checkDTOAccountID("account id", r.AccountID)
}

// StoreCloseRequest asks the plugin to close one database handle. Kind is StoreKindAccount
// (ID is an account id) or StoreKindPending (ID is a login id).
type StoreCloseRequest struct {
	Kind    string `json:"kind"`
	Network string `json:"network"`
	ID      string `json:"id"`
}

// Validate checks the kind, the network and the id that the kind implies.
func (r StoreCloseRequest) Validate() error {
	if !validate.NetworkID(r.Network) {
		return dtoInvalid("network id")
	}
	switch r.Kind {
	case StoreKindAccount:
		return checkDTOAccountID("account id", r.ID)
	case StoreKindPending:
		return checkDTOUUID("login id", r.ID)
	default:
		return dtoInvalid("store kind")
	}
}

// LoginStepNotice is the sink_login_step body. Step is the login step's wire encoding.
type LoginStepNotice struct {
	LoginID string          `json:"loginId"`
	Step    json.RawMessage `json:"step"`
}

// Validate checks the login id and converts the step, which validates it.
func (n LoginStepNotice) Validate() error {
	if err := checkDTOUUID("login id", n.LoginID); err != nil {
		return err
	}
	_, err := LoginStepFromWire(n.Step)
	return err
}

// LeaseAccountRequest asks for the lease of one account database (store_lease_account).
type LeaseAccountRequest struct {
	Network   string `json:"network"`
	AccountID string `json:"accountId"`
}

// Validate checks the network and the account id.
func (r LeaseAccountRequest) Validate() error {
	if !validate.NetworkID(r.Network) {
		return dtoInvalid("network id")
	}
	return checkDTOAccountID("account id", r.AccountID)
}

// LeasePendingRequest asks for the lease of one pending login database (store_lease_pending).
type LeasePendingRequest struct {
	Network string `json:"network"`
	LoginID string `json:"loginId"`
}

// Validate checks the network and the login id.
func (r LeasePendingRequest) Validate() error {
	if !validate.NetworkID(r.Network) {
		return dtoInvalid("network id")
	}
	return checkDTOUUID("login id", r.LoginID)
}

// LeaseReply is the lease reply: the database path and its key. The receiver zeroizes Key.
type LeaseReply struct {
	Path string `json:"path"`
	Key  []byte `json:"key"`
}

// Validate checks that the path is absolute and the key has the store key length.
func (r LeaseReply) Validate() error {
	if err := checkDTOAbsPath("lease path", r.Path); err != nil {
		return err
	}
	if len(r.Key) != leaseKeyBytes {
		return dtoInvalid("lease key")
	}
	return nil
}

// PromotePendingRequest moves a pending login database to an account (store_promote_pending).
type PromotePendingRequest struct {
	Network   string `json:"network"`
	LoginID   string `json:"loginId"`
	AccountID string `json:"accountId"`
}

// Validate checks the network, the login id and the account id.
func (r PromotePendingRequest) Validate() error {
	if !validate.NetworkID(r.Network) {
		return dtoInvalid("network id")
	}
	if err := checkDTOUUID("login id", r.LoginID); err != nil {
		return err
	}
	return checkDTOAccountID("account id", r.AccountID)
}

// DeleteAccountRequest deletes one account database (store_delete_account).
type DeleteAccountRequest struct {
	Network   string `json:"network"`
	AccountID string `json:"accountId"`
}

// Validate checks the network and the account id.
func (r DeleteAccountRequest) Validate() error {
	if !validate.NetworkID(r.Network) {
		return dtoInvalid("network id")
	}
	return checkDTOAccountID("account id", r.AccountID)
}

// DeletePendingRequest deletes one pending login database (store_delete_pending).
type DeletePendingRequest struct {
	Network string `json:"network"`
	LoginID string `json:"loginId"`
}

// Validate checks the network and the login id.
func (r DeletePendingRequest) Validate() error {
	if !validate.NetworkID(r.Network) {
		return dtoInvalid("network id")
	}
	return checkDTOUUID("login id", r.LoginID)
}

// dtoInvalid reports a DTO field that breaks its bound.
func dtoInvalid(field string) error {
	return fmt.Errorf("wire: %s: %w", field, network.ErrInvalid)
}

// checkDTOText requires valid UTF-8 without NUL whose length in characters lies in min..max.
func checkDTOText(field, value string, min, max int) error {
	if !validate.Text(value, min, max) {
		return dtoInvalid(field)
	}
	return nil
}

// checkDTOAccountID requires a valid account identifier: 1..validate.AccountIDMaxRunes characters
// and 1..validate.AccountIDMaxBytes bytes, without NUL. The byte cap matches the store's
// identifier budget, so any ID accepted here is also accepted by every store path.
func checkDTOAccountID(field, value string) error {
	if !validate.AccountID(value) {
		return dtoInvalid(field)
	}
	return nil
}

// checkDTOUUID requires the canonical lowercase hyphenated form.
func checkDTOUUID(field, value string) error {
	if !validate.UUID(value) {
		return dtoInvalid(field)
	}
	return nil
}

// checkDTOAbsPath requires an absolute path of at most dtoPathMax bytes without NUL.
func checkDTOAbsPath(field, value string) error {
	if len(value) > dtoPathMax || !filepath.IsAbs(value) || strings.IndexByte(value, 0) >= 0 {
		return dtoInvalid(field)
	}
	return nil
}
