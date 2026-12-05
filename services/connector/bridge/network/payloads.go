package network

import (
	"encoding/json"
	"strings"
)

// Bounds of the bridge event payloads (decisions: "Bridge event payloads v1"). Lengths are in
// characters. Each constructor validates these before it builds an Event.
const (
	payloadRefMax         = 256
	payloadNameMax        = 128
	payloadTextMax        = 65536
	payloadParticipantMax = 256
	payloadAttachmentsMax = 16
	payloadAttachmentSlot = 15
	payloadMediaTypeMax   = 127
	payloadFileNameMax    = 255
	payloadReactionsMax   = 64
	payloadEmojiMax       = 16
	payloadByteSizeMax    = 4 << 30 // 4 GiB
)

// ConversationType names the kind of a conversation.
type ConversationType string

// Conversation types.
const (
	ConversationDirect ConversationType = "direct"
	ConversationGroup  ConversationType = "group"
)

// MessageDirection says whether a message came in from a contact or went out from the account.
type MessageDirection string

// Message directions.
const (
	DirectionIncoming MessageDirection = "incoming"
	DirectionOutgoing MessageDirection = "outgoing"
)

// MessagePlaceholder says why a message has no readable text. "none" means it is readable.
type MessagePlaceholder string

// Message placeholders.
const (
	PlaceholderNone         MessagePlaceholder = "none"
	PlaceholderDisappearing MessagePlaceholder = "disappearing"
	PlaceholderViewOnce     MessagePlaceholder = "view_once"
	PlaceholderUnsupported  MessagePlaceholder = "unsupported"
)

// Participant is one member of a conversation. Name is empty when absent.
type Participant struct {
	Ref  string `json:"ref"`
	Name string `json:"name,omitempty"`
}

// ConversationPayload is the payload of a conversation event. EphemeralTimerS is nil when the
// conversation has no disappearing-message timer.
type ConversationPayload struct {
	ConversationRef string           `json:"conversationRef"`
	Type            ConversationType `json:"type"`
	Title           string           `json:"title"`
	Participants    []Participant    `json:"participants"`
	EphemeralTimerS *uint32          `json:"ephemeralTimerS,omitempty"`
	UpdatedAtMs     int64            `json:"updatedAtMs"`
}

// Validate checks every bound of the conversation payload.
func (p ConversationPayload) Validate() error {
	if err := checkText("conversation ref", p.ConversationRef, 1, payloadRefMax); err != nil {
		return err
	}
	if !oneOf(p.Type, ConversationDirect, ConversationGroup) {
		return invalid("conversation type")
	}
	if err := checkText("conversation title", p.Title, 1, payloadRefMax); err != nil {
		return err
	}
	if err := checkTimestamp("conversation updated time", p.UpdatedAtMs); err != nil {
		return err
	}
	if p.Participants == nil || len(p.Participants) > payloadParticipantMax {
		return invalid("participants")
	}
	for _, member := range p.Participants {
		if err := checkText("participant ref", member.Ref, 1, payloadRefMax); err != nil {
			return err
		}
		if err := checkOptionalText("participant name", member.Name, payloadNameMax); err != nil {
			return err
		}
	}
	return nil
}

// Attachment is one media attachment of a message. Slot is unique within the message.
type Attachment struct {
	Slot      int    `json:"slot"`
	MediaRef  string `json:"mediaRef"`
	MediaType string `json:"mediaType"`
	Name      string `json:"name"`
	ByteSize  uint64 `json:"byteSize"`
}

// Validate checks the slot range, the references and the basename.
func (a Attachment) Validate() error {
	if a.Slot < 0 || a.Slot > payloadAttachmentSlot {
		return invalid("attachment slot")
	}
	if err := checkText("attachment media ref", a.MediaRef, 1, payloadRefMax); err != nil {
		return err
	}
	if err := checkText("attachment media type", a.MediaType, 1, payloadMediaTypeMax); err != nil {
		return err
	}
	if err := checkText("attachment name", a.Name, 1, payloadFileNameMax); err != nil {
		return err
	}
	if a.Name == "." || a.Name == ".." || strings.ContainsAny(a.Name, `/\`) {
		return invalid("attachment name")
	}
	if a.ByteSize > payloadByteSizeMax {
		return invalid("attachment byte size")
	}
	return nil
}

// MessagePayload is the payload of a message event. RequestID is set only on an outgoing echo of
// a Peppy send. ReplyToRef and SenderName are empty when absent.
type MessagePayload struct {
	MessageRef      string             `json:"messageRef"`
	ConversationRef string             `json:"conversationRef"`
	Direction       MessageDirection   `json:"direction"`
	SenderRef       string             `json:"senderRef"`
	SenderName      string             `json:"senderName,omitempty"`
	RequestID       string             `json:"requestId,omitempty"`
	Text            string             `json:"text"`
	ReplyToRef      string             `json:"replyToRef,omitempty"`
	SentAtMs        int64              `json:"sentAtMs"`
	Attachments     []Attachment       `json:"attachments"`
	Placeholder     MessagePlaceholder `json:"placeholder"`
	Imported        bool               `json:"imported"`
}

// Validate checks every bound of the message payload, including the text rule and the unique
// attachment slots.
func (p MessagePayload) Validate() error {
	if err := checkText("message ref", p.MessageRef, 1, payloadRefMax); err != nil {
		return err
	}
	if err := checkText("conversation ref", p.ConversationRef, 1, payloadRefMax); err != nil {
		return err
	}
	if err := checkText("sender ref", p.SenderRef, 1, payloadRefMax); err != nil {
		return err
	}
	if err := checkOptionalText("sender name", p.SenderName, payloadNameMax); err != nil {
		return err
	}
	if !oneOf(p.Direction, DirectionIncoming, DirectionOutgoing) {
		return invalid("message direction")
	}
	if p.RequestID != "" {
		if p.Direction != DirectionOutgoing {
			return invalid("request id on an incoming message")
		}
		if err := checkUUID("request id", p.RequestID); err != nil {
			return err
		}
	}
	if err := checkTimestamp("message sent time", p.SentAtMs); err != nil {
		return err
	}
	if err := checkText("message text", p.Text, 0, payloadTextMax); err != nil {
		return err
	}
	if !oneOf(p.Placeholder, PlaceholderNone, PlaceholderDisappearing, PlaceholderViewOnce, PlaceholderUnsupported) {
		return invalid("message placeholder")
	}
	if p.Placeholder != PlaceholderNone && (p.Text != "" || len(p.Attachments) > 0) {
		return invalid("placeholder message carries text or attachments")
	}
	if p.Text == "" && p.Placeholder == PlaceholderNone && len(p.Attachments) == 0 {
		return invalid("message text")
	}
	if err := checkOptionalText("reply ref", p.ReplyToRef, payloadRefMax); err != nil {
		return err
	}
	if p.Attachments == nil || len(p.Attachments) > payloadAttachmentsMax {
		return invalid("attachments")
	}
	seen := map[int]bool{}
	for _, a := range p.Attachments {
		if err := a.Validate(); err != nil {
			return err
		}
		if seen[a.Slot] {
			return invalid("attachment slot")
		}
		seen[a.Slot] = true
	}
	return nil
}

// MessageUpdatePayload is the payload of a message_update event. Exactly one of Text (an edit)
// and Deleted must be set. Text is a pointer so an empty edit is distinct from no edit.
type MessageUpdatePayload struct {
	MessageRef      string  `json:"messageRef"`
	ConversationRef string  `json:"conversationRef"`
	Text            *string `json:"text,omitempty"`
	Deleted         bool    `json:"deleted"`
	UpdatedAtMs     int64   `json:"updatedAtMs"`
}

// Validate checks the references, the text bound and the exactly-one rule.
func (p MessageUpdatePayload) Validate() error {
	if err := checkText("message ref", p.MessageRef, 1, payloadRefMax); err != nil {
		return err
	}
	if err := checkText("conversation ref", p.ConversationRef, 1, payloadRefMax); err != nil {
		return err
	}
	if err := checkTimestamp("message update time", p.UpdatedAtMs); err != nil {
		return err
	}
	if (p.Text != nil) == p.Deleted {
		return invalid("message update needs exactly one of text or deleted")
	}
	if p.Text != nil {
		return checkText("update text", *p.Text, 1, payloadTextMax)
	}
	return nil
}

// Reaction is one sender's emoji reaction on a message.
type Reaction struct {
	SenderRef  string `json:"senderRef"`
	SenderName string `json:"senderName,omitempty"`
	Emoji      string `json:"emoji"`
}

// ReactionsPayload carries the full current reaction set of one message.
type ReactionsPayload struct {
	MessageRef      string     `json:"messageRef"`
	ConversationRef string     `json:"conversationRef"`
	Reactions       []Reaction `json:"reactions"`
	ObservedAtMs    int64      `json:"observedAtMs"`
}

// Validate checks the references, the count and every reaction.
func (p ReactionsPayload) Validate() error {
	if err := checkText("message ref", p.MessageRef, 1, payloadRefMax); err != nil {
		return err
	}
	if err := checkText("conversation ref", p.ConversationRef, 1, payloadRefMax); err != nil {
		return err
	}
	if err := checkTimestamp("reactions observed time", p.ObservedAtMs); err != nil {
		return err
	}
	if p.Reactions == nil || len(p.Reactions) > payloadReactionsMax {
		return invalid("reactions")
	}
	for _, r := range p.Reactions {
		if err := checkText("reaction sender ref", r.SenderRef, 1, payloadRefMax); err != nil {
			return err
		}
		if err := checkOptionalText("reaction sender name", r.SenderName, payloadNameMax); err != nil {
			return err
		}
		if err := checkText("reaction emoji", r.Emoji, 1, payloadEmojiMax); err != nil {
			return err
		}
	}
	return nil
}

// ReadPayload moves the read watermark of a conversation through one message.
type ReadPayload struct {
	ConversationRef string `json:"conversationRef"`
	ReadThroughRef  string `json:"readThroughRef"`
	ReadAtMs        int64  `json:"readAtMs"`
}

// Validate checks the two references and that the read time is not before the epoch.
func (p ReadPayload) Validate() error {
	if err := checkText("conversation ref", p.ConversationRef, 1, payloadRefMax); err != nil {
		return err
	}
	if err := checkText("read through ref", p.ReadThroughRef, 1, payloadRefMax); err != nil {
		return err
	}
	return checkTimestamp("read time", p.ReadAtMs)
}

// checkTimestamp requires a Unix millisecond time at or after the epoch.
func checkTimestamp(field string, ms int64) error {
	if ms < 0 {
		return invalid(field)
	}
	return nil
}

// NewConversationEvent validates a conversation payload and builds its event. A nil participant
// list is sent as an empty array.
func NewConversationEvent(network, accountID string, p ConversationPayload) (Event, error) {
	if p.Participants == nil {
		p.Participants = []Participant{}
	}
	return newPayloadEvent(network, accountID, EventConversation, p)
}

// NewMessageEvent validates a message payload and builds its event. A nil attachment list is
// sent as an empty array.
func NewMessageEvent(network, accountID string, p MessagePayload) (Event, error) {
	if p.Attachments == nil {
		p.Attachments = []Attachment{}
	}
	return newPayloadEvent(network, accountID, EventMessage, p)
}

// NewMessageUpdateEvent validates a message_update payload and builds its event.
func NewMessageUpdateEvent(network, accountID string, p MessageUpdatePayload) (Event, error) {
	return newPayloadEvent(network, accountID, EventMessageUpdate, p)
}

// NewReactionsEvent validates a reactions payload and builds its event. A nil reaction list is
// sent as an empty array, which clears the message's reactions.
func NewReactionsEvent(network, accountID string, p ReactionsPayload) (Event, error) {
	if p.Reactions == nil {
		p.Reactions = []Reaction{}
	}
	return newPayloadEvent(network, accountID, EventReactions, p)
}

// NewReadEvent validates a read payload and builds its event.
func NewReadEvent(network, accountID string, p ReadPayload) (Event, error) {
	return newPayloadEvent(network, accountID, EventRead, p)
}

// newPayloadEvent validates the payload, marshals it as camelCase JSON and wraps it in an Event.
// It returns the zero Event with the error when validation fails.
func newPayloadEvent(network, accountID string, kind EventKind, p validator) (Event, error) {
	if err := p.Validate(); err != nil {
		return Event{}, err
	}
	raw, err := json.Marshal(p)
	if err != nil {
		return Event{}, err
	}
	return NewEvent(network, accountID, kind, raw)
}
