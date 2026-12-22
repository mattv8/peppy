package gmlink

import (
	"context"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"slices"
	"time"
	"unicode/utf8"

	"go.mau.fi/mautrix-gmessages/pkg/libgm"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

type rcsReceiveRecord struct {
	GoogleMessageID        string                `json:"google_message_id"`
	ReplyToGoogleMessageID string                `json:"reply_to_google_message_id,omitempty"`
	GoogleConversationID   string                `json:"google_conversation_id"`
	Direction              string                `json:"direction"`
	Body                   string                `json:"body"`
	SentAtMS               int64                 `json:"sent_at_ms"`
	Status                 string                `json:"status"`
	TmpID                  string                `json:"tmp_id,omitempty"`
	RcsReported            bool                  `json:"rcs_reported"`
	E2EEReported           *bool                 `json:"e2ee_reported,omitempty"`
	SenderAddress          string                `json:"sender_address,omitempty"`
	SenderUnknown          bool                  `json:"sender_unknown,omitempty"`
	SelfSent               bool                  `json:"self_sent,omitempty"`
	Attachments            *[]rcsMediaAttachment `json:"attachments,omitempty"`
	// The other ids Google gives this message. The copy of the message in the phone's
	// message store carries one of the message's ids.
	AlternateMessageIDs *[]string      `json:"alternate_message_ids,omitempty"`
	Reactions           *[]rcsReaction `json:"reactions,omitempty"`
}

type rcsReaction struct {
	Emoji            string   `json:"emoji"`
	IsSelf           bool     `json:"is_self"`
	Addresses        []string `json:"addresses"`
	UnresolvedActors uint32   `json:"unresolved_actors"`
}

type rcsMediaAttachment struct {
	Index    int    `json:"index"`
	MIME     string `json:"mime"`
	Size     int64  `json:"size"`
	Name     string `json:"name"`
	MediaRef string `json:"media_ref"`
	TooLarge bool   `json:"too_large"`
}

type rcsProjection struct {
	Code                 string            `json:"code"`
	GoogleConversationID string            `json:"google_conversation_id,omitempty"`
	SentAtMS             int64             `json:"sent_at_ms,omitempty"`
	Historical           bool              `json:"historical,omitempty"`
	Record               *rcsReceiveRecord `json:"record,omitempty"`
	Diagnostic           string            `json:"-"`
	InvalidReplyID       bool              `json:"-"`
}

type rcsPageProjection struct {
	Code       string             `json:"code"`
	Records    []rcsReceiveRecord `json:"records"`
	Signals    []rcsPageSignal    `json:"signals"`
	NextCursor string             `json:"next_cursor,omitempty"`
	HasMore    bool               `json:"has_more"`
	NewestMS   int64              `json:"newest_ms"`
	// Skipped counts history records withheld because they are not supported one-to-one text.
	Skipped int `json:"skipped"`
	// Refusal names why a non-ok gap page was refused, from a closed vocabulary. It is empty on an ok page.
	Refusal string `json:"refusal,omitempty"`
	// RPCEntered is true on a non-ok page once libgm FetchMessages was called for this attempt. It is omitted
	// otherwise, so an ok page is byte-identical to the page before it carried these fields.
	RPCEntered              bool `json:"rpc_entered,omitempty"`
	ReactionDiagnostics     int  `json:"-"`
	InvalidReplyDiagnostics int  `json:"-"`
}

type rcsPageSignal struct {
	Code                 string `json:"code"`
	GoogleConversationID string `json:"google_conversation_id"`
	SentAtMS             int64  `json:"sent_at_ms"`
}

const rcsMessageType int64 = 4

// maxMessageIDBytes matches the id bound the core accepts.
const maxMessageIDBytes = 512

func alternateMessageIDs(message *gmproto.Message) []string {
	another := message.GetAnotherMessageID()
	var alternates []string
	for _, id := range []string{another.GetMessageID(), another.GetAnotherID()} {
		if id == "" || len(id) > maxMessageIDBytes || id == message.GetMessageID() || slices.Contains(alternates, id) {
			continue
		}
		alternates = append(alternates, id)
	}
	return alternates
}

func projectRcsControlSignal(message *gmproto.Message) (rcsProjection, bool) {
	code := protocolSwitchCode(message.GetMessageStatus().GetStatus())
	if code == "" {
		return rcsProjection{}, false
	}
	if message.GetConversationID() == "" {
		return rcsProjection{Code: "conversation_missing"}, true
	}
	projection := rcsProjection{Code: code, GoogleConversationID: message.GetConversationID()}
	if message.GetTimestamp() > 0 {
		projection.SentAtMS = time.UnixMicro(message.GetTimestamp()).UnixMilli()
	}
	return projection, true
}

func projectRcsMessage(wrapped *libgm.WrappedMessage, conversation *gmproto.Conversation) rcsProjection {
	if wrapped == nil || wrapped.Message == nil {
		return rcsProjection{Code: "message_missing"}
	}
	message := wrapped.Message
	if signal, ok := projectRcsControlSignal(message); ok {
		return signal
	}
	if knownInformationalTombstone(message.GetMessageStatus().GetStatus()) {
		return rcsProjection{Code: "informational_tombstone"}
	}
	if message.GetMessageID() == "" || message.GetConversationID() == "" {
		return rcsProjection{Code: "identity_missing"}
	}
	if conversation == nil || conversation.GetConversationID() != message.GetConversationID() || conversation.GetType() != gmproto.ConversationType_RCS {
		return rcsProjection{Code: "conversation_unproven"}
	}
	if message.GetType() != rcsMessageType {
		return rcsProjection{Code: "message_unproven"}
	}
	direction, status, ok := projectRcsStatus(message.GetMessageStatus().GetStatus())
	if !ok {
		return rcsProjection{Code: "status_unproven"}
	}
	body, attachments, ok := projectRcsParts(message.GetMessageID(), message.GetMessageInfo(), message.GetConversationID())
	if !ok {
		return rcsProjection{Code: "unsupported_message"}
	}
	record := &rcsReceiveRecord{
		GoogleMessageID:      message.GetMessageID(),
		GoogleConversationID: message.GetConversationID(),
		Direction:            direction,
		Body:                 body,
		SentAtMS:             time.UnixMicro(message.GetTimestamp()).UnixMilli(),
		Status:               status,
		TmpID:                message.GetTmpID(),
		RcsReported:          true,
	}
	invalidReply := false
	if reply := message.GetReplyMessage(); reply != nil {
		if id := reply.GetMessageID(); validGoogleMessageID(id) {
			record.ReplyToGoogleMessageID = id
		} else {
			invalidReply = true
		}
	}
	if len(attachments) != 0 {
		record.Attachments = &attachments
	}
	if alternates := alternateMessageIDs(message); len(alternates) != 0 {
		record.AlternateMessageIDs = &alternates
	}
	if conversation.GetIsGroupChat() {
		if direction == "outgoing" {
			record.SelfSent = true
		} else if sender, ok := groupMessageSender(message, conversation); ok {
			record.SenderAddress = sender
		} else {
			record.SenderUnknown = true
		}
	}
	if reactions, ok := projectReceiveReactions(message, conversation); ok {
		record.Reactions = &reactions
	} else {
		return rcsProjection{Code: "ok", Record: record, Diagnostic: "reaction_projection_unverified", InvalidReplyID: invalidReply}
	}
	return rcsProjection{Code: "ok", Record: record, InvalidReplyID: invalidReply}
}

func projectReceiveReactions(message *gmproto.Message, conversation *gmproto.Conversation) ([]rcsReaction, bool) {
	entries := message.GetReactions()
	if len(entries) > 32 {
		return nil, false
	}
	participants := make(map[string]*gmproto.Participant, len(conversation.GetParticipants()))
	for _, participant := range conversation.GetParticipants() {
		if participant == nil || participant.GetID().GetParticipantID() == "" {
			continue
		}
		participants[participant.GetID().GetParticipantID()] = participant
	}
	reactions := make([]rcsReaction, 0, len(entries))
	emojis := make(map[string]struct{}, len(entries))
	for _, entry := range entries {
		data := entry.GetData()
		if entry == nil || data == nil {
			return nil, false
		}
		if data.GetCustomEmoji() != nil {
			continue
		}
		emoji := data.GetUnicode()
		if !validReactionEmoji(emoji) || !knownReactionEmoji(data.GetType()) || len(entry.GetParticipantIDs()) == 0 || len(entry.GetParticipantIDs()) > 100 {
			return nil, false
		}
		if _, duplicate := emojis[emoji]; duplicate {
			return nil, false
		}
		emojis[emoji] = struct{}{}
		reaction := rcsReaction{Emoji: emoji, Addresses: []string{}}
		actors := make(map[string]struct{}, len(entry.GetParticipantIDs()))
		addresses := make(map[string]struct{}, len(entry.GetParticipantIDs()))
		for _, participantID := range entry.GetParticipantIDs() {
			if participantID == "" || !utf8.ValidString(participantID) || len(participantID) > 256 {
				return nil, false
			}
			if _, duplicate := actors[participantID]; duplicate {
				return nil, false
			}
			actors[participantID] = struct{}{}
			participant := participants[participantID]
			if participant == nil {
				reaction.UnresolvedActors++
				continue
			}
			if participant.GetIsMe() {
				reaction.IsSelf = true
				continue
			}
			address, ok := canonicalGoogleNumber(participant.GetID().GetNumber(), participant.GetFormattedNumber())
			if !ok {
				reaction.UnresolvedActors++
				continue
			}
			if _, duplicate := addresses[address]; !duplicate {
				addresses[address] = struct{}{}
				reaction.Addresses = append(reaction.Addresses, address)
			}
		}
		reactions = append(reactions, reaction)
	}
	return reactions, true
}

func knownReactionEmoji(value gmproto.EmojiType) bool {
	_, known := gmproto.EmojiType_name[int32(value)]
	return known && value != gmproto.EmojiType_REACTION_TYPE_UNSPECIFIED
}

func groupMessageSender(message *gmproto.Message, conversation *gmproto.Conversation) (string, bool) {
	if message.GetSenderParticipant() != nil {
		participant := message.GetSenderParticipant()
		if participant.GetIsVisible() && !participant.GetIsMe() {
			return canonicalGoogleNumber(participant.GetID().GetNumber(), participant.GetFormattedNumber())
		}
	}
	participantID := message.GetParticipantID()
	for _, participant := range conversation.GetParticipants() {
		if participant != nil && participant.GetIsVisible() && !participant.GetIsMe() && participant.GetID().GetParticipantID() == participantID {
			return canonicalGoogleNumber(participant.GetID().GetNumber(), participant.GetFormattedNumber())
		}
	}
	return "", false
}

func projectRcsPage(page *gmproto.ListMessagesResponse, conversation *gmproto.Conversation) rcsPageProjection {
	if page == nil {
		return rcsPageFailure("page_missing", "rpc_failed")
	}
	messages := page.GetMessages()
	if len(messages) == 0 {
		return rcsPageProjection{Code: "ok", Records: []rcsReceiveRecord{}, Signals: []rcsPageSignal{}}
	}
	cursor := opaquePageToken(page.GetCursor())
	if cursor == "" {
		// The pinned backfill consumer uses the final response message when no cursor is returned.
		lastMessage := messages[len(messages)-1]
		cursor = opaquePageToken(&gmproto.Cursor{
			LastItemID:        lastMessage.GetMessageID(),
			LastItemTimestamp: time.UnixMicro(lastMessage.GetTimestamp()).UnixMilli(),
		})
		if cursor == "" {
			return rcsPageFailure("cursor_missing", "other")
		}
	}
	result := rcsPageProjection{
		Code:       "ok",
		Records:    make([]rcsReceiveRecord, 0, len(messages)),
		Signals:    make([]rcsPageSignal, 0),
		NextCursor: cursor,
		HasMore:    true,
	}
	for index, message := range messages {
		messageMS := time.UnixMicro(message.GetTimestamp()).UnixMilli()
		if index == 0 || messageMS > result.NewestMS {
			result.NewestMS = messageMS
		}
		projection := projectRcsMessage(&libgm.WrappedMessage{Message: message}, conversation)
		if projection.Diagnostic != "" {
			result.ReactionDiagnostics++
		}
		if projection.InvalidReplyID {
			result.InvalidReplyDiagnostics++
		}
		switch projection.Code {
		case "ok":
			result.Records = append(result.Records, *projection.Record)
		case "protocol_switch":
			if conversation == nil || !conversation.GetIsGroupChat() {
				result.Signals = append(result.Signals, rcsPageSignal{Code: projection.Code, GoogleConversationID: projection.GoogleConversationID, SentAtMS: messageMS})
			}
		case "informational_tombstone":
			// Known informational tombstones carry no history text and are not counted.
		default:
			// Covers unsupported_message, status_unproven, message_unproven, conversation_unproven,
			// identity_missing, message_missing and conversation_missing. A record that is not
			// supported one-to-one text is withheld and counted; it never fails the page.
			result.Skipped++
		}
	}
	return result
}

func projectRcsParts(messageID string, infos []*gmproto.MessageInfo, conversationID string) (string, []rcsMediaAttachment, bool) {
	var body string
	incomplete := false
	attachments := make([]rcsMediaAttachment, 0)
	for _, info := range infos {
		if info == nil {
			return "", nil, false
		}
		if content := info.GetMessageContent(); content != nil {
			if body != "" {
				return "", nil, false
			}
			body = content.GetContent()
			continue
		}
		media := info.GetMediaContent()
		if media == nil {
			return "", nil, false
		}
		mime := resolvedRcsMediaMIME(media)
		name := resolvedRcsMediaName(media, mime)
		rawSize := media.GetSize()
		if rawSize > rcsMediaMaxBytes {
			attachments = append(attachments, rcsMediaAttachment{
				Index:    len(attachments),
				MIME:     mime,
				Size:     rawSize,
				Name:     name,
				TooLarge: true,
			})
			continue
		}
		size := rawSize
		if size <= 0 {
			size = 1
		}
		var ref rcsMediaReference
		switch {
		case media.GetMediaID() != "" && len(media.GetDecryptionKey()) == 32:
			ref = rcsMediaReference{
				MediaID:         media.GetMediaID(),
				Key:             media.GetDecryptionKey(),
				MIME:            mime,
				Size:            size,
				Name:            name,
				ActionMessageID: info.GetActionMessageID(),
			}
		case media.GetThumbnailMediaID() != "" && len(media.GetThumbnailDecryptionKey()) == 32:
			ref = rcsMediaReference{
				MediaID:         media.GetThumbnailMediaID(),
				Key:             media.GetThumbnailDecryptionKey(),
				MIME:            mime,
				Size:            size,
				Name:            name,
				ThumbnailOnly:   true,
				MessageID:       messageID,
				ActionMessageID: info.GetActionMessageID(),
				ConversationID:  conversationID,
			}
		default:
			incomplete = true
			continue
		}
		if !validNativeMedia(&ref) {
			return "", nil, false
		}
		encoded, err := json.Marshal(ref)
		if err != nil {
			return "", nil, false
		}
		attachments = append(attachments, rcsMediaAttachment{
			Index:    len(attachments),
			MIME:     mime,
			Size:     size,
			Name:     name,
			MediaRef: string(encoded),
		})
	}
	if incomplete || len(attachments) == 0 {
		return body, nil, body != ""
	}
	return body, attachments, true
}

func projectRcsStatus(status gmproto.MessageStatusType) (direction, projection string, ok bool) {
	switch status {
	case gmproto.MessageStatusType_INCOMING_COMPLETE,
		gmproto.MessageStatusType_INCOMING_DELIVERED,
		gmproto.MessageStatusType_INCOMING_DISPLAYED:
		return "incoming", "sent", true
	case gmproto.MessageStatusType_OUTGOING_SENDING:
		return "outgoing", "sending", true
	case gmproto.MessageStatusType_OUTGOING_COMPLETE:
		return "outgoing", "sent", true
	case gmproto.MessageStatusType_OUTGOING_DELIVERED:
		return "outgoing", "delivered", true
	case gmproto.MessageStatusType_OUTGOING_DISPLAYED:
		return "outgoing", "read", true
	default:
		if isTerminalRcsFailure(status) {
			return "outgoing", "failed", true
		}
		return "", "", false
	}
}

func isTerminalRcsFailure(status gmproto.MessageStatusType) bool {
	switch status {
	case gmproto.MessageStatusType_OUTGOING_FAILED_GENERIC,
		gmproto.MessageStatusType_OUTGOING_FAILED_EMERGENCY_NUMBER,
		gmproto.MessageStatusType_OUTGOING_FAILED_TOO_LARGE,
		gmproto.MessageStatusType_OUTGOING_FAILED_RECIPIENT_LOST_RCS,
		gmproto.MessageStatusType_OUTGOING_FAILED_NO_RETRY_NO_FALLBACK,
		gmproto.MessageStatusType_OUTGOING_FAILED_RECIPIENT_DID_NOT_DECRYPT,
		gmproto.MessageStatusType_OUTGOING_FAILED_RECIPIENT_LOST_ENCRYPTION,
		gmproto.MessageStatusType_OUTGOING_FAILED_RECIPIENT_DID_NOT_DECRYPT_NO_MORE_RETRY,
		gmproto.MessageStatusType_OUTGOING_FAILED_RECIPIENT_NEGATIVE_DELIVERY,
		gmproto.MessageStatusType_MESSAGE_STATUS_OUTGOING_FAILED_EMERGENCY_PROTOCOL_DETERMINATION_MESSAGE,
		gmproto.MessageStatusType_OUTGOING_RESTRICTED,
		gmproto.MessageStatusType_OUTGOING_FAILED_TO_ENCRYPT:
		return true
	default:
		return false
	}
}

func protocolSwitchCode(status gmproto.MessageStatusType) string {
	switch status {
	case gmproto.MessageStatusType_TOMBSTONE_PROTOCOL_SWITCH_TO_TEXT,
		gmproto.MessageStatusType_TOMBSTONE_SWITCH_TO_GROUP_MMS,
		gmproto.MessageStatusType_TOMBSTONE_SWITCH_TO_BROADCAST_SMS,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_PROTOCOL_SWITCH_E2EE_TO_TEXT,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_GROUP_PROTOCOL_SWITCH_E2EE_TO_MMS:
		return "protocol_switch"
	default:
		return ""
	}
}

func isRcsUpgradeTombstone(status gmproto.MessageStatusType) bool {
	switch status {
	case gmproto.MessageStatusType_TOMBSTONE_PROTOCOL_SWITCH_TO_RCS,
		gmproto.MessageStatusType_TOMBSTONE_PROTOCOL_SWITCH_TO_ENCRYPTED_RCS,
		gmproto.MessageStatusType_TOMBSTONE_PROTOCOL_SWITCH_TO_ENCRYPTED_RCS_INFO,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_PROTOCOL_SWITCH_TEXT_TO_E2EE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_PROTOCOL_SWITCH_RCS_TO_E2EE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_PROTOCOL_SWITCH_E2EE_TO_RCS,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_GROUP_PROTOCOL_SWITCH_RCS_TO_E2EE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_GROUP_PROTOCOL_SWITCH_E2EE_TO_RCS:
		return true
	default:
		return false
	}
}

func knownInformationalTombstone(status gmproto.MessageStatusType) bool {
	if isRcsUpgradeTombstone(status) {
		return true
	}
	switch status {
	case gmproto.MessageStatusType_TOMBSTONE_PARTICIPANT_JOINED,
		gmproto.MessageStatusType_TOMBSTONE_PARTICIPANT_LEFT,
		gmproto.MessageStatusType_TOMBSTONE_SELF_LEFT,
		gmproto.MessageStatusType_TOMBSTONE_RCS_GROUP_CREATED,
		gmproto.MessageStatusType_TOMBSTONE_MMS_GROUP_CREATED,
		gmproto.MessageStatusType_TOMBSTONE_SMS_BROADCAST_CREATED,
		gmproto.MessageStatusType_TOMBSTONE_ONE_ON_ONE_SMS_CREATED,
		gmproto.MessageStatusType_TOMBSTONE_ONE_ON_ONE_RCS_CREATED,
		gmproto.MessageStatusType_TOMBSTONE_SHOW_LINK_PREVIEWS,
		gmproto.MessageStatusType_TOMBSTONE_GROUP_RENAMED_LOCAL,
		gmproto.MessageStatusType_TOMBSTONE_VERIFIED_SMS_APPLICABLE,
		gmproto.MessageStatusType_TOMBSTONE_ENCRYPTED_ONE_ON_ONE_RCS_CREATED,
		gmproto.MessageStatusType_TOMBSTONE_GROUP_RENAMED_GLOBAL,
		gmproto.MessageStatusType_TOMBSTONE_GROUP_NAME_CLEARED_GLOBAL,
		gmproto.MessageStatusType_TOMBSTONE_SELF_REMOVED_FROM_GROUP,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_PARTICIPANT_REMOVED_FROM_GROUP,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_SMS_NORM_PARTICIPANT_UPGRADED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_RCS_NORM_PARTICIPANT_UPGRADED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_ENCRYPTED_RCS_NORM_PARTICIPANT_UPGRADED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_ENCRYPTED_GROUP_PARTICIPANT_JOINED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_ENCRYPTED_GROUP_PARTICIPANT_JOINED_INFO,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_ENCRYPTED_GROUP_PARTICIPANT_LEFT,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_ENCRYPTED_GROUP_SELF_LEFT,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_ENCRYPTED_GROUP_CREATED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_SELF_REMOVED_FROM_ENCRYPTED_GROUP,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_PARTICIPANT_REMOVED_FROM_ENCRYPTED_GROUP,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_SUGGESTION_SHORTCUT_STAR_TOOLSTONE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_SATELLITE_EDUCATION,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_RBM_SIM_SWITCH,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_RBM_PRIVACY_NOTICE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_PENPAL_CONVERSATION_NOTICE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_MEET_OTHER_PARTICIPANT_REACHABLE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_MISSED_VIDEO_CALL,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_PARTICIPANT_THEME_CHANGE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_SATELLITE_END_OF_EMERGENCY_SUCCESS_HELP_STILL_NEEDED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_SATELLITE_END_OF_EMERGENCY_SUCCESS_HELP_NO_LONGER_NEEDED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_SATELLITE_END_OF_EMERGENCY_FAILURE_HELP_STILL_NEEDED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_SATELLITE_END_OF_EMERGENCY_FAILURE_HELP_NO_LONGER_NEEDED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_SATELLITE_END_OF_EMERGENCY_UNEXPECTED_END,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_SATELLITE_MESSAGING_TOOLSTONE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_PENPAL_PROACTIVE_MESSAGE_NOTICE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_SUGGESTION_POSSIBLE_SCAM_TOOLSTONE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_CHATBOT_UNSUBSCRIBE_SENT,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_CHATBOT_SUBSCRIBE_SENT,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_CHATBOT_UNSUBSCRIBE_CONFIRMED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_CHATBOT_SUBSCRIBE_CONFIRMED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_ACTIVE_SELF_IDENTITY_CHANGED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_GROUP_ICON_CHANGED_GLOBAL,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_GROUP_ICON_CLEARED_GLOBAL,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_CHATBOT_UNSUBSCRIBE_ERROR,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_CHATBOT_SUBSCRIBE_ERROR,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_EMERGENCY_CONVERSATION_CREATED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_SENSITIVE_CONTENT_WARNING_TOOLSTONE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_CHATBOT_UNSUBSCRIBE_CONFIRMED_NO_LINK,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_CHATBOT_SUBSCRIBE_CONFIRMED_NO_LINK,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_EMERGENCY_QUESTIONNAIRE,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_CHATBOT_UNSUBSCRIBE_SENT_NO_LINK,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_CHATBOT_SUBSCRIBE_SENT_NO_LINK,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_RCS_GROUP_JOINED_BY_LINK,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_INVITE_LINK_ENABLED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_INVITE_LINK_DISABLED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_INVITE_LINK_RESET_MANUALLY,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_INVITE_LINK_RESET_AUTOMATICALLY,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_MLS,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_RCS_GROUP_SELF_CREATED,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_CUSTOM_CARD,
		gmproto.MessageStatusType_MESSAGE_STATUS_TOMBSTONE_RBM_INCOMING_CONVERSATION_CREATED:
		return true
	default:
		return false
	}
}

func opaquePageToken(cursor *gmproto.Cursor) string {
	if cursor == nil || cursor.GetLastItemID() == "" {
		return ""
	}
	data := make([]byte, 8+len(cursor.GetLastItemID()))
	binary.BigEndian.PutUint64(data, uint64(cursor.GetLastItemTimestamp()))
	copy(data[8:], cursor.GetLastItemID())
	return base64.RawURLEncoding.EncodeToString(data)
}

func (link *Link) projectRcsEventFor(queued queuedEvent, wrapped *libgm.WrappedMessage) {
	if wrapped == nil || wrapped.Message == nil {
		return
	}
	status := wrapped.Message.GetMessageStatus().GetStatus()
	if isRcsUpgradeTombstone(status) {
		link.mu.Lock()
		current := !link.closed && queued.generation == link.generation && queued.streamEpoch == link.streamEpoch && link.streamSourceMatchesLocked(queued.streamSource) && link.hasReceiveVerificationLocked()
		revision := link.stateRevision
		link.mu.Unlock()
		if current {
			link.enqueueOutput(hostOutput{
				kind:              "receive",
				code:              "upgrade_tombstone_ignored",
				generation:        queued.generation,
				revision:          revision,
				streamEpoch:       queued.streamEpoch,
				requireGeneration: true,
				requireRevision:   true,
				requireStream:     true,
			})
		}
		return
	}
	if knownInformationalTombstone(status) {
		return
	}
	signal, isControlSignal := projectRcsControlSignal(wrapped.Message)
	link.mu.Lock()
	if link.closed || queued.generation != link.generation || queued.streamEpoch != link.streamEpoch || !link.streamSourceMatchesLocked(queued.streamSource) || !link.hasReceiveVerificationLocked() {
		link.mu.Unlock()
		return
	}
	var conversation *gmproto.Conversation
	refusal := ""
	if !isControlSignal {
		conversation = link.supportedRcsConversationLocked(wrapped.Message.GetConversationID(), queued.generation, queued.streamEpoch, false)
		if conversation == nil {
			if wrapped.Message.GetConversationID() == "" {
				refusal = "conversation_id_empty"
			} else {
				refusal = link.conversationRefusalLocked(wrapped.Message.GetConversationID(), queued.generation, queued.streamEpoch, false)
			}
		}
	}
	revision := link.stateRevision
	link.mu.Unlock()
	switch refusal {
	case "conversation_missing":
		link.emitFor(queued.generation, "receive", "live_dropped_conversation_missing", 0)
	case "conversation_unsupported_type":
		link.emitFor(queued.generation, "receive", "live_dropped_unsupported_type", 0)
	case "verification_unavailable":
		link.emitFor(queued.generation, "receive", "live_dropped_verification_unavailable", 0)
	case "index_incomplete":
		link.emitFor(queued.generation, "receive", "live_dropped_index_incomplete", 0)
	case "conversation_id_empty":
		link.emitFor(queued.generation, "receive", "live_dropped_conversation_id_empty", 0)
	}
	projection := signal
	if isControlSignal && projection.Code == "protocol_switch" && wrapped.IsOld {
		projection.Historical = true
	}
	if !isControlSignal {
		projection = rcsProjection{Code: "conversation_unsupported"}
		if conversation == nil && wrapped.Message.GetType() == rcsMessageType && wrapped.Message.GetConversationID() != "" {
			projection.GoogleConversationID = wrapped.Message.GetConversationID()
		}
		if conversation != nil {
			projection = projectRcsMessage(wrapped, conversation)
		}
	}
	if projection.Diagnostic != "" {
		link.emit("receive", "reaction_projection_unverified", 0)
	}
	if projection.InvalidReplyID {
		link.emit("receive", "reply_id_invalid", 0)
	}
	encoded, _ := json.Marshal(projection)
	link.enqueueOutput(hostOutput{
		rcsRecord:         string(encoded),
		generation:        queued.generation,
		revision:          revision,
		streamEpoch:       queued.streamEpoch,
		requireGeneration: true,
		requireRevision:   true,
		requireStream:     true,
	})
}

const rcsGapPageSize int64 = 100

var rcsGapPageTimeout = 5 * time.Second

func decodeOpaquePageToken(token string) (*gmproto.Cursor, bool) {
	if token == "" {
		return nil, true
	}
	data, err := base64.RawURLEncoding.DecodeString(token)
	if err != nil || len(data) <= 8 {
		return nil, false
	}
	cursor := &gmproto.Cursor{
		LastItemTimestamp: int64(binary.BigEndian.Uint64(data[:8])),
		LastItemID:        string(data[8:]),
	}
	if cursor.GetLastItemID() == "" || opaquePageToken(cursor) != token {
		return nil, false
	}
	return cursor, true
}

// FetchRcsGap returns one bounded history page projected through the receive contract.
func (link *Link) FetchRcsGap(googleConversationID, pageToken string) string {
	cursor, ok := decodeOpaquePageToken(pageToken)
	if googleConversationID == "" || !ok {
		return encodeRcsGapPage(rcsPageFailure("invalid_page_token", "other"), false)
	}

	link.mu.Lock()
	client, runCtx, generation, streamEpoch := link.client, link.runCtx, link.runGeneration, link.streamEpoch
	ok = !link.closed && link.state == stateLinked && link.running && client != nil && runCtx != nil && generation == link.generation
	link.mu.Unlock()
	if !ok {
		return encodeRcsGapPage(rcsPageFailure("gap_unavailable", "runtime_unavailable"), false)
	}
	ctx, cancel := context.WithTimeout(runCtx, rcsGapPageTimeout)
	defer cancel()
	if !link.lockRPC(ctx) {
		if errors.Is(ctx.Err(), context.DeadlineExceeded) {
			return encodeRcsGapPage(rcsPageFailure("gap_deadline", "rpc_busy"), false)
		}
		return encodeRcsGapPage(rcsPageFailure("gap_cancelled", "runtime_unavailable"), false)
	}
	defer link.rpcMu.Unlock()

	link.mu.Lock()
	ok = !link.closed && link.state == stateLinked && link.running && link.client == client && link.runGeneration == generation && link.generation == generation && link.streamEpoch == streamEpoch
	owned := ok && link.hasReceiveVerificationLocked()
	conversation := link.currentSupportedRcsConversationLocked(googleConversationID, generation, streamEpoch)
	conversationRefusal := ""
	if conversation == nil {
		conversationRefusal = link.gapConversationRefusalLocked(googleConversationID, generation, streamEpoch)
	}
	fetch := link.fetchMessages
	link.mu.Unlock()
	if !owned {
		refusal := "verification_unavailable"
		if !ok {
			refusal = "runtime_unavailable"
		}
		return encodeRcsGapPage(rcsPageFailure("conversation_unproven", refusal), false)
	}
	if conversation == nil {
		return encodeRcsGapPage(rcsPageFailure("conversation_unsupported", conversationRefusal), false)
	}
	if fetch == nil {
		fetch = func(ctx context.Context, conversationID string, count int64, cursor *gmproto.Cursor) (*gmproto.ListMessagesResponse, error) {
			return client.FetchMessages(ctx, conversationID, count, cursor)
		}
	}

	page, err := fetch(ctx, googleConversationID, rcsGapPageSize, cursor)
	if err != nil {
		switch {
		case errors.Is(err, context.DeadlineExceeded):
			return encodeRcsGapPage(rcsPageFailure("gap_deadline", "rpc_failed"), true)
		case errors.Is(err, context.Canceled):
			return encodeRcsGapPage(rcsPageFailure("gap_cancelled", "runtime_unavailable"), true)
		default:
			return encodeRcsGapPage(rcsPageFailure("gap_failed", "rpc_failed"), true)
		}
	}
	link.mu.Lock()
	fenced := !link.closed && link.generation == generation && link.runGeneration == generation && link.streamEpoch == streamEpoch
	owned = fenced && link.hasReceiveVerificationLocked()
	conversation = link.currentSupportedRcsConversationLocked(googleConversationID, generation, streamEpoch)
	conversationRefusal = ""
	if conversation == nil {
		conversationRefusal = link.gapConversationRefusalLocked(googleConversationID, generation, streamEpoch)
	}
	link.mu.Unlock()
	if !owned {
		refusal := "verification_unavailable"
		if !fenced {
			refusal = "runtime_unavailable"
		}
		return encodeRcsGapPage(rcsPageFailure("stale_generation", refusal), true)
	}
	if conversation == nil {
		return encodeRcsGapPage(rcsPageFailure("conversation_unsupported", conversationRefusal), true)
	}
	projected := projectRcsPage(page, conversation)
	if projected.ReactionDiagnostics != 0 {
		link.emit("receive", "reaction_projection_unverified", 0)
	}
	if projected.InvalidReplyDiagnostics != 0 {
		link.emit("receive", "reply_id_invalid", 0)
	}
	return encodeRcsGapPage(projected, true)
}

// gapConversationRefusalLocked names why currentSupportedRcsConversationLocked returned no conversation: a shared
// index or runtime fence first, then a per-conversation cause. The caller holds link.mu.
func (link *Link) gapConversationRefusalLocked(id string, generation, streamEpoch uint64) string {
	return link.conversationRefusalLocked(id, generation, streamEpoch, true)
}

func (link *Link) conversationRefusalLocked(id string, generation, streamEpoch uint64, requireDrained bool) string {
	switch {
	case !link.conversationIndexComplete || link.conversationIndexGeneration != generation || link.conversationIndexStreamEpoch != streamEpoch:
		return "index_incomplete"
	case requireDrained && link.pendingConversationEvents != 0:
		return "pending_events"
	}
	conversation := link.conversationRecords[id]
	if conversation == nil {
		return "conversation_missing"
	}
	if conversation.GetIsGroupChat() && conversation.GetType() == gmproto.ConversationType_RCS && conversation.GetStatus() == gmproto.ConversationStatus_ACTIVE && !link.hasGroupsVerificationLocked() {
		return "verification_unavailable"
	}
	return "conversation_unsupported_type"
}

func rcsPageFailure(code, refusal string) rcsPageProjection {
	return rcsPageProjection{Code: code, Refusal: refusal, Records: []rcsReceiveRecord{}, Signals: []rcsPageSignal{}}
}

func encodeRcsPage(result rcsPageProjection) string {
	encoded, _ := json.Marshal(result)
	return string(encoded)
}

// encodeRcsGapPage encodes one gap page. rpcEntered is true once libgm FetchMessages was called for the attempt.
// The flag is written only on a non-ok page: the consumer treats every ok page as having entered the RPC.
func encodeRcsGapPage(result rcsPageProjection, rpcEntered bool) string {
	result.RPCEntered = rpcEntered && result.Code != "ok"
	return encodeRcsPage(result)
}
