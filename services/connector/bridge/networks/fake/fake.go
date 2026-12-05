// Package fake is a deterministic network for tests and the dev stack. It needs no egress.
//
// Sign-in: "qr" shows a QR and completes on LoginInput or after the QR timer; "code" shows a
// pairing code and completes on LoginInput; "input" asks for a phone number and completes on
// LoginInput. Send echoes: it returns "sent" with a remote id derived from the request id and
// emits an outgoing message event.
package fake

import (
	"context"
	"database/sql"
	"encoding/base64"
	"errors"
	"maps"
	"slices"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/google/uuid"
	"github.com/mattv8/peppy/services/connector/bridge/network"
	"github.com/mattv8/peppy/services/connector/bridge/protocol"
)

// NetworkID is the registry id of the fake network.
const NetworkID = "fake"

const (
	networkName    = "Fake network"
	indexAccountID = "_index"
	qrExpiresAt    = "2030-01-01T00:00:00Z"
	pairingCode    = "FAKE-1234"
	phoneField     = "phone"
	fixedPNGBase64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="
)

// fixedPNG is the 1x1 PNG that FetchMedia streams.
var fixedPNG = mustDecode(fixedPNGBase64)

// Errors returned by the fake. Each one names the failed rule.
var (
	ErrNotStarted      = errors.New("fake network not started")
	ErrAlreadyStarted  = errors.New("fake network already started")
	ErrUnknownLogin    = errors.New("fake network: unknown login")
	ErrLoginExists     = errors.New("fake network: login already open")
	ErrLoginLimit      = errors.New("fake network: too many active logins")
	ErrUnsupportedFlow = errors.New("fake network: unsupported login flow")
	ErrUnknownAccount  = network.ErrUnknownAccount
	ErrMediaTooLarge   = errors.New("fake network: media exceeds the requested cap")
	ErrBadInput        = errors.New("fake network: input rejected")
)

// InboundMessage is a message the fake receives from a remote contact, delivered by Inject.
// Attachments are optional; Inject validates them with the payload rules.
type InboundMessage struct {
	MessageRef      string
	ConversationRef string
	SenderRef       string
	Text            string
	Attachments     []network.Attachment
}

// Option configures a Network.
type Option func(*Network)

// WithQRCompleteAfter completes a qr login by itself after d. Zero (the default) disables the
// timer, so a qr login completes only on LoginInput.
func WithQRCompleteAfter(d time.Duration) Option {
	return func(n *Network) { n.qrCompleteAfter = d }
}

// Network is the fake network. It is safe for concurrent use.
type Network struct {
	qrCompleteAfter time.Duration

	mu       sync.Mutex
	running  bool
	paused   bool
	sink     network.EventSink
	store    network.AccountStore
	index    *sql.DB
	accounts map[string]string // account id -> display name
	logins   map[string]*login
	seen     map[string]map[string]bool // account id -> conversation refs already emitted
	emitMu   sync.Mutex                 // keeps a conversation event ahead of its first message
}

type login struct {
	kind  network.LoginFlowKind
	timer *time.Timer
}

// session is the host wiring captured under the lock, so no call holds the lock while it
// talks to the sink or the store.
type session struct {
	sink  network.EventSink
	store network.AccountStore
	index *sql.DB
}

// New returns a stopped fake network.
func New(opts ...Option) *Network {
	n := &Network{accounts: map[string]string{}, logins: map[string]*login{}, seen: map[string]map[string]bool{}}
	for _, opt := range opts {
		opt(n)
	}
	return n
}

// Descriptor advertises the three login flows and send support.
func (n *Network) Descriptor() network.NetworkDescriptor {
	flows := []network.LoginFlow{
		mustFlow("qr", "QR code", network.LoginFlowQR),
		mustFlow("code", "Pairing code", network.LoginFlowCode),
		mustFlow("input", "Phone number", network.LoginFlowInput),
	}
	d, err := network.NewNetworkDescriptor(NetworkID, networkName, flows, true)
	if err != nil {
		panic(err)
	}
	return d
}

// Start loads the account list from the store and reports each account as connected.
func (n *Network) Start(ctx context.Context, sink network.EventSink, store network.AccountStore) error {
	if sink == nil || store == nil {
		return errors.New("fake network: sink and store are required")
	}
	n.mu.Lock()
	if n.running {
		n.mu.Unlock()
		return ErrAlreadyStarted
	}
	index, err := store.OpenAccount(ctx, NetworkID, indexAccountID)
	if err != nil {
		n.mu.Unlock()
		return err
	}
	accounts, err := loadAccounts(ctx, index)
	if err != nil {
		_ = index.Close()
		n.mu.Unlock()
		return err
	}
	n.running, n.paused = true, false
	n.sink, n.store, n.index = sink, store, index
	n.accounts = accounts
	n.mu.Unlock()

	for _, id := range slices.Sorted(maps.Keys(accounts)) {
		if err := emitState(ctx, sink, id, accounts[id], network.AccountConnected); err != nil {
			return err
		}
	}
	return nil
}

// LoginStart opens a sign-in and emits its first step.
func (n *Network) LoginStart(ctx context.Context, loginID, flow string) error {
	if err := checkLoginID(loginID); err != nil {
		return err
	}
	kind, ok := flowKind(flow)
	if !ok {
		return ErrUnsupportedFlow
	}
	n.mu.Lock()
	if !n.running {
		n.mu.Unlock()
		return ErrNotStarted
	}
	if _, open := n.logins[loginID]; open {
		n.mu.Unlock()
		return ErrLoginExists
	}
	if len(n.logins) >= protocol.MaxActiveLogins {
		n.mu.Unlock()
		return ErrLoginLimit
	}
	n.logins[loginID] = &login{kind: kind}
	sink := n.sink
	n.mu.Unlock()

	step, err := firstStep(loginID, kind)
	if err == nil {
		err = sink.LoginStep(ctx, loginID, step)
	}
	if err != nil {
		n.dropLogin(loginID)
		return err
	}
	n.armQRTimer(loginID, kind)
	return nil
}

// LoginInput submits values and completes the login.
func (n *Network) LoginInput(ctx context.Context, loginID string, fields map[string]string) error {
	if err := checkLoginID(loginID); err != nil {
		return err
	}
	if err := checkFields(fields); err != nil {
		return err
	}
	n.mu.Lock()
	l, ok := n.logins[loginID]
	kind := network.LoginFlowKind("")
	if ok {
		kind = l.kind
	}
	n.mu.Unlock()
	if !ok {
		return ErrUnknownLogin
	}
	if kind == network.LoginFlowInput && fields[phoneField] == "" {
		return ErrBadInput
	}
	return n.finish(ctx, loginID)
}

// LoginCancel ends an open sign-in and emits a cancelled step.
func (n *Network) LoginCancel(ctx context.Context, loginID string) error {
	if err := checkLoginID(loginID); err != nil {
		return err
	}
	st, err := n.session()
	if err != nil {
		return err
	}
	if !n.dropLogin(loginID) {
		return ErrUnknownLogin
	}
	if err := st.store.DeletePending(ctx, NetworkID, loginID); err != nil {
		return err
	}
	return st.sink.LoginStep(ctx, loginID, network.NewCancelled())
}

// Send echoes the message. The remote id is "fake-" plus the request id, and the outgoing
// message is emitted as an event. A failed event write reports unknown, since the host cannot
// confirm the ledger.
func (n *Network) Send(ctx context.Context, req network.SendRequest) network.SendResult {
	result := network.SendResult{RequestID: req.RequestID}
	if err := req.Validate(); err != nil {
		result.Outcome, result.ErrorCode = network.SendFailed, "invalid_request"
		return result
	}
	st, err := n.session()
	if err != nil {
		result.Outcome, result.ErrorCode = network.SendFailed, "not_started"
		return result
	}
	n.mu.Lock()
	_, known := n.accounts[req.AccountID]
	paused := n.paused
	n.mu.Unlock()
	switch {
	case paused:
		result.Outcome, result.ErrorCode = network.SendFailed, "paused"
		return result
	case !known:
		result.Outcome, result.ErrorCode = network.SendFailed, "unknown_account"
		return result
	}

	remoteID := "fake-" + req.RequestID
	payload := network.MessagePayload{
		MessageRef:      remoteID,
		ConversationRef: req.ConversationRef,
		Direction:       network.DirectionOutgoing,
		SenderRef:       req.AccountID,
		RequestID:       req.RequestID,
		Text:            req.Text,
		ReplyToRef:      req.ReplyToRef,
		SentAtMs:        nowMs(),
		Attachments:     []network.Attachment{},
		Placeholder:     network.PlaceholderNone,
	}
	if err := n.emitMessage(ctx, st.sink, req.AccountID, payload); err != nil {
		result.Outcome = network.SendUnknown
		return result
	}
	result.Outcome, result.RemoteID = network.SendSent, remoteID
	return result
}

// FetchMedia streams the fixed PNG in one chunk, if it fits the requested cap.
func (n *Network) FetchMedia(ctx context.Context, req network.MediaRequest, media network.MediaSink) error {
	if err := req.Validate(); err != nil {
		return err
	}
	if media == nil {
		return errors.New("fake network: media sink is required")
	}
	if _, err := n.session(); err != nil {
		return err
	}
	n.mu.Lock()
	_, known := n.accounts[req.AccountID]
	n.mu.Unlock()
	if !known {
		return ErrUnknownAccount
	}
	if uint64(len(fixedPNG)) > req.MaxBytes {
		return ErrMediaTooLarge
	}
	return media.WriteChunk(ctx, slices.Clone(fixedPNG))
}

// Inject delivers an inbound message on an account as a message event. Tests and the e2e
// control hook call it.
func (n *Network) Inject(ctx context.Context, accountID string, msg InboundMessage) error {
	if err := checkInbound(msg); err != nil {
		return err
	}
	st, err := n.session()
	if err != nil {
		return err
	}
	n.mu.Lock()
	_, known := n.accounts[accountID]
	n.mu.Unlock()
	if !known {
		return ErrUnknownAccount
	}
	attachments := slices.Clone(msg.Attachments)
	if attachments == nil {
		attachments = []network.Attachment{}
	}
	payload := network.MessagePayload{
		MessageRef:      msg.MessageRef,
		ConversationRef: msg.ConversationRef,
		Direction:       network.DirectionIncoming,
		SenderRef:       msg.SenderRef,
		Text:            msg.Text,
		SentAtMs:        nowMs(),
		Attachments:     attachments,
		Placeholder:     network.PlaceholderNone,
	}
	if err := payload.Validate(); err != nil {
		return ErrBadInput
	}
	return n.emitMessage(ctx, st.sink, accountID, payload)
}

// Logout erases the account from the store and the index, and reports it logged out.
func (n *Network) Logout(ctx context.Context, accountID string) error {
	st, err := n.session()
	if err != nil {
		return err
	}
	n.mu.Lock()
	name, known := n.accounts[accountID]
	n.mu.Unlock()
	if !known {
		return ErrUnknownAccount
	}
	if err := st.store.DeleteAccount(ctx, NetworkID, accountID); err != nil {
		return err
	}
	if _, err := st.index.ExecContext(ctx, `DELETE FROM accounts WHERE id = ?`, accountID); err != nil {
		return err
	}
	n.mu.Lock()
	delete(n.accounts, accountID)
	delete(n.seen, accountID)
	n.mu.Unlock()
	return emitState(ctx, st.sink, accountID, name, network.AccountLoggedOut)
}

// Pause stops sends and reports every account paused.
func (n *Network) Pause(ctx context.Context) error {
	return n.setPaused(ctx, true)
}

// Resume allows sends again and reports every account connected.
func (n *Network) Resume(ctx context.Context) error {
	return n.setPaused(ctx, false)
}

// Stop cancels open logins, closes the index and forgets the session. It is idempotent.
func (n *Network) Stop(ctx context.Context) error {
	n.mu.Lock()
	if !n.running {
		n.mu.Unlock()
		return nil
	}
	open := slices.Collect(maps.Keys(n.logins))
	for _, l := range n.logins {
		if l.timer != nil {
			l.timer.Stop()
		}
	}
	store, index := n.store, n.index
	n.running, n.paused = false, false
	n.sink, n.store, n.index = nil, nil, nil
	n.logins = map[string]*login{}
	n.accounts = map[string]string{}
	n.seen = map[string]map[string]bool{}
	n.mu.Unlock()

	var errs []error
	for _, id := range open {
		errs = append(errs, store.DeletePending(ctx, NetworkID, id))
	}
	errs = append(errs, index.Close())
	return errors.Join(errs...)
}

func (n *Network) session() (session, error) {
	n.mu.Lock()
	defer n.mu.Unlock()
	if !n.running {
		return session{}, ErrNotStarted
	}
	return session{sink: n.sink, store: n.store, index: n.index}, nil
}

// dropLogin removes an open login and stops its timer. It reports whether the login existed.
func (n *Network) dropLogin(loginID string) bool {
	n.mu.Lock()
	defer n.mu.Unlock()
	l, ok := n.logins[loginID]
	if !ok {
		return false
	}
	if l.timer != nil {
		l.timer.Stop()
	}
	delete(n.logins, loginID)
	return true
}

// armQRTimer starts the optional QR completion timer once display_qr has been emitted, so
// complete never precedes it.
func (n *Network) armQRTimer(loginID string, kind network.LoginFlowKind) {
	if kind != network.LoginFlowQR || n.qrCompleteAfter <= 0 {
		return
	}
	n.mu.Lock()
	defer n.mu.Unlock()
	if l, ok := n.logins[loginID]; ok {
		l.timer = time.AfterFunc(n.qrCompleteAfter, func() {
			_ = n.finish(context.Background(), loginID)
		})
	}
}

// finish persists the account, reports complete, and reports the account connected.
func (n *Network) finish(ctx context.Context, loginID string) error {
	if !n.dropLogin(loginID) {
		return ErrUnknownLogin
	}
	st, err := n.session()
	if err != nil {
		return err
	}
	accountID := "fake-" + loginID
	const displayName = "Fake account"
	if err := persistAccount(ctx, st, loginID, accountID, displayName); err != nil {
		return err
	}
	n.mu.Lock()
	n.accounts[accountID] = displayName
	n.mu.Unlock()

	complete, err := network.NewComplete(accountID, displayName)
	if err != nil {
		return err
	}
	if err := st.sink.LoginStep(ctx, loginID, complete); err != nil {
		return err
	}
	return emitState(ctx, st.sink, accountID, displayName, network.AccountConnected)
}

func (n *Network) setPaused(ctx context.Context, paused bool) error {
	n.mu.Lock()
	if !n.running {
		n.mu.Unlock()
		return ErrNotStarted
	}
	n.paused = paused
	accounts := maps.Clone(n.accounts)
	sink := n.sink
	n.mu.Unlock()

	state := network.AccountConnected
	if paused {
		state = network.AccountPaused
	}
	for _, id := range slices.Sorted(maps.Keys(accounts)) {
		if err := emitState(ctx, sink, id, accounts[id], state); err != nil {
			return err
		}
	}
	return nil
}

func persistAccount(ctx context.Context, st session, loginID, accountID, displayName string) error {
	pending, err := st.store.OpenPending(ctx, NetworkID, loginID)
	if err != nil {
		return err
	}
	if _, err := pending.ExecContext(ctx, `CREATE TABLE IF NOT EXISTS account (id TEXT PRIMARY KEY, display_name TEXT NOT NULL)`); err != nil {
		_ = pending.Close()
		return err
	}
	if _, err := pending.ExecContext(ctx, `INSERT INTO account (id, display_name) VALUES (?, ?)`, accountID, displayName); err != nil {
		_ = pending.Close()
		return err
	}
	if err := pending.Close(); err != nil {
		return err
	}
	if err := st.store.PromotePending(ctx, NetworkID, loginID, accountID); err != nil {
		return err
	}
	_, err = st.index.ExecContext(ctx, `INSERT OR REPLACE INTO accounts (id, display_name) VALUES (?, ?)`, accountID, displayName)
	return err
}

// loadAccounts creates the index table if needed and reads the account list.
func loadAccounts(ctx context.Context, index *sql.DB) (map[string]string, error) {
	if _, err := index.ExecContext(ctx, `CREATE TABLE IF NOT EXISTS accounts (id TEXT PRIMARY KEY, display_name TEXT NOT NULL)`); err != nil {
		return nil, err
	}
	rows, err := index.QueryContext(ctx, `SELECT id, display_name FROM accounts ORDER BY id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	accounts := map[string]string{}
	for rows.Next() {
		var id, name string
		if err := rows.Scan(&id, &name); err != nil {
			return nil, err
		}
		accounts[id] = name
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	return accounts, nil
}

func emitState(ctx context.Context, sink network.EventSink, accountID, displayName string, state network.AccountStatus) error {
	s, err := network.NewAccountState(NetworkID, accountID, state, displayName)
	if err != nil {
		return err
	}
	return sink.AccountState(ctx, s)
}

// emitMessage emits the conversation event the first time the account's conversation is seen,
// then the message event. emitMu keeps the two in order for concurrent callers.
func (n *Network) emitMessage(ctx context.Context, sink network.EventSink, accountID string, payload network.MessagePayload) error {
	n.emitMu.Lock()
	defer n.emitMu.Unlock()
	if n.markConversation(accountID, payload.ConversationRef) {
		if err := emitConversation(ctx, sink, accountID, payload); err != nil {
			n.unmarkConversation(accountID, payload.ConversationRef)
			return err
		}
	}
	ev, err := network.NewMessageEvent(NetworkID, accountID, payload)
	if err != nil {
		return err
	}
	return sink.Event(ctx, ev)
}

// markConversation records the conversation as emitted and reports whether it was new.
func (n *Network) markConversation(accountID, conversationRef string) bool {
	n.mu.Lock()
	defer n.mu.Unlock()
	convs := n.seen[accountID]
	if convs == nil {
		convs = map[string]bool{}
		n.seen[accountID] = convs
	}
	if convs[conversationRef] {
		return false
	}
	convs[conversationRef] = true
	return true
}

func (n *Network) unmarkConversation(accountID, conversationRef string) {
	n.mu.Lock()
	defer n.mu.Unlock()
	delete(n.seen[accountID], conversationRef)
}

// emitConversation reports a direct conversation named after its ref. The sender of an inbound
// message is its only participant; an outgoing message has none.
func emitConversation(ctx context.Context, sink network.EventSink, accountID string, msg network.MessagePayload) error {
	conv := network.ConversationPayload{
		ConversationRef: msg.ConversationRef,
		Type:            network.ConversationDirect,
		Title:           msg.ConversationRef,
		UpdatedAtMs:     msg.SentAtMs,
	}
	if msg.Direction == network.DirectionIncoming {
		conv.Participants = []network.Participant{{Ref: msg.SenderRef}}
	}
	ev, err := network.NewConversationEvent(NetworkID, accountID, conv)
	if err != nil {
		return err
	}
	return sink.Event(ctx, ev)
}

func nowMs() int64 {
	return time.Now().UnixMilli()
}

func firstStep(loginID string, kind network.LoginFlowKind) (network.LoginStep, error) {
	switch kind {
	case network.LoginFlowQR:
		return network.NewDisplayQR("fake-qr:"+loginID, qrExpiresAt)
	case network.LoginFlowCode:
		return network.NewDisplayCode(pairingCode, "")
	default:
		field, err := network.NewInputField(phoneField, "Phone number", network.FieldPhone, "+1 555 0100", 32, false)
		if err != nil {
			return nil, err
		}
		return network.NewUserInput([]network.InputField{field}, "Continue")
	}
}

func flowKind(flow string) (network.LoginFlowKind, bool) {
	switch flow {
	case "qr":
		return network.LoginFlowQR, true
	case "code":
		return network.LoginFlowCode, true
	case "input":
		return network.LoginFlowInput, true
	}
	return "", false
}

func checkLoginID(loginID string) error {
	id, err := uuid.Parse(loginID)
	if err != nil || id.String() != loginID {
		return ErrBadInput
	}
	return nil
}

func checkFields(fields map[string]string) error {
	if len(fields) > protocol.LoginFieldsMax {
		return ErrBadInput
	}
	for _, value := range fields {
		if utf8.RuneCountInString(value) > protocol.LoginFieldValueMaxChars {
			return ErrBadInput
		}
	}
	return nil
}

func checkInbound(msg InboundMessage) error {
	for _, ref := range []string{msg.MessageRef, msg.ConversationRef, msg.SenderRef} {
		if len(ref) < 1 || len(ref) > 256 {
			return ErrBadInput
		}
	}
	if n := utf8.RuneCountInString(msg.Text); n < 1 || n > protocol.SendTextMaxChars {
		return ErrBadInput
	}
	return nil
}

func mustFlow(id, label string, kind network.LoginFlowKind) network.LoginFlow {
	flow, err := network.NewLoginFlow(id, label, kind)
	if err != nil {
		panic(err)
	}
	return flow
}

func mustDecode(value string) []byte {
	data, err := base64.StdEncoding.DecodeString(value)
	if err != nil {
		panic(err)
	}
	return data
}
