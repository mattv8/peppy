package gmlink

import (
	"time"

	"go.mau.fi/mautrix-gmessages/pkg/libgm"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/events"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
	"google.golang.org/protobuf/proto"
)

// queueEvent hands one event to the consumer. Only events the consumer handles are
// queued, and a full queue stops the link with its own code.
func (link *Link) queueEvent(event any) {
	link.mu.Lock()
	generation := link.generation
	link.mu.Unlock()
	link.queueEventFor(generation, event)
}

func (link *Link) queueEventFor(generation uint64, event any) {
	var source libgm.StreamSource
	switch value := event.(type) {
	case *libgm.StreamOpened:
		if value == nil || value.Source == (libgm.StreamSource{}) {
			return
		}
		link.mu.Lock()
		if link.closed || generation != link.generation {
			link.mu.Unlock()
			return
		}
		if link.streamOpen {
			link.retirePhysicalSourceLocked()
		}
		if link.conversationProbeBasis != nil && link.conversationProbeBasis.retiredAt && !link.conversationProbeBasisUsableLocked() {
			link.clearConversationProbeBasisLocked()
		}
		if !link.poisonDeferredRetiredAt.IsZero() {
			if elapsedSince(link.poisonDeferredRetiredAt, link.nowForTicketLocked()) > conversationProbeMaxGap {
				link.postFullScanPoisonDeferred = false
			}
			link.poisonDeferredRetiredAt = time.Time{}
		}
		link.streamSource = value.Source
		link.streamOpen = true
		link.clearConversationIndexLocked()
		link.mintRuntimeVerificationLocked()
		requestSessionEvidence := link.sessionEvidenceRequestLocked()
		indexStale := link.staleIndexEpoch != link.streamEpoch
		link.staleIndexEpoch = link.streamEpoch
		link.mu.Unlock()
		if indexStale {
			link.emitFor(generation, "index", "stale", 0)
		}
		if requestSessionEvidence != nil {
			go requestSessionEvidence()
		}
		return
	case *libgm.StreamRetired:
		if value == nil {
			return
		}
		source = value.Source
	case *libgm.ContinuityLost:
		if value == nil {
			return
		}
		source = value.Source
	case *libgm.StreamEvent:
		if value == nil {
			return
		}
		source, event = value.Source, value.Event
	}
	if !relevantEvent(event) {
		return
	}
	event = cloneQueuedEvent(event)
	receivedAt := time.Now()
	emitIndexStale := false
	link.mu.Lock()
	if link.closed || generation != link.generation || !link.streamSourceMatchesLocked(source) {
		link.mu.Unlock()
		return
	}
	switch event.(type) {
	case *libgm.StreamRetired:
		if link.postFullScanPoisonDeferred {
			link.poisonDeferredRetiredAt = link.nowForTicketLocked()
		}
		basis := link.captureConversationProbeBasisLocked(true)
		link.retirePhysicalSourceLocked()
		if basis != nil {
			link.conversationProbeBasis = basis
		}
	case *libgm.ContinuityLost:
		link.postFullScanPoisonDeferred = false
		link.poisonDeferredRetiredAt = time.Time{}
		link.retirePhysicalSourceLocked()
	default:
		if invalidatesAtIngress(event) {
			if _, activeSessionSet := event.(*events.ActiveSessionSet); activeSessionSet {
				link.invalidateEvidencePreservingConversationProbeBasisLocked()
			} else {
				link.invalidateEvidenceLocked()
			}
		}
		if settings, ok := event.(*libgm.WrappedSettings); ok && settings != nil && !settings.IsOld && settings.Settings != nil && settings.Settings.GetSIMCards() != nil {
			link.invalidateEvidencePreservingConversationProbeBasisLocked()
			link.settingsVersion++
			if link.staleIndexEpoch != link.streamEpoch {
				link.staleIndexEpoch = link.streamEpoch
				emitIndexStale = true
			}
		}
	}
	var completion *terminalCompletion
	if terminalAtIngress(event) {
		link.invalidateEvidenceLocked()
		link.healthy, link.responding, link.lastOKMS = false, false, 0
		completion = link.commitTerminalLocked(generation, event)
	}
	if _, ok := event.(*events.PhoneNotResponding); ok {
		link.invalidateEvidenceLocked()
		link.healthy, link.responding, link.lastOKMS = false, false, 0
	}
	if _, ok := event.(*events.ActiveSessionSet); ok {
		link.sessionActivatedGeneration = generation
	}
	if invalidatesOwnerEvidence(event) {
		link.ownerVerification = nil
	}
	link.mintRuntimeVerificationLocked()
	if completion != nil {
		link.mu.Unlock()
		go link.completeTerminal(completion)
		return
	}
	pendingConversationEvent := false
	if conversation, ok := event.(*gmproto.Conversation); ok && conversation != nil && conversation.GetConversationID() != "" {
		// The update is applied to the index in place. Until then the pending count fences every
		// reader, and the new revision retires tickets and scans bound to the earlier snapshot.
		link.clearPreparedTicketLocked()
		link.clearConversationProbeBasisLocked()
		link.indexRevision++
		link.pendingConversationEvents++
		pendingConversationEvent = true
	}
	queued := queuedEvent{
		generation:               generation,
		streamEpoch:              link.streamEpoch,
		streamSource:             source,
		receivedAt:               receivedAt,
		pendingConversationEvent: pendingConversationEvent,
		event:                    event,
	}
	select {
	case link.changes <- queued:
		link.mu.Unlock()
		if wrapped, ok := event.(*libgm.WrappedMessage); ok && wrapped != nil {
			link.notifyFullSizeWaiters(wrapped.Message)
		}
		if emitIndexStale {
			link.emitFor(generation, "index", "stale", 0)
		}
	default:
		link.retireFatalLocked(generation, "event_overflow", false)
		link.mu.Unlock()
	}
}

func cloneQueuedEvent(event any) any {
	switch settings := event.(type) {
	case *libgm.WrappedSettings:
		if settings == nil || settings.Settings == nil {
			return event
		}
		cloned, ok := proto.Clone(settings.Settings).(*gmproto.Settings)
		if !ok {
			return &libgm.WrappedSettings{IsOld: settings.IsOld}
		}
		return &libgm.WrappedSettings{Settings: cloned, IsOld: settings.IsOld}
	case *gmproto.Settings:
		cloned, ok := proto.Clone(settings).(*gmproto.Settings)
		if ok {
			return cloned
		}
	case *gmproto.Conversation:
		cloned, ok := proto.Clone(settings).(*gmproto.Conversation)
		if ok {
			return cloned
		}
	case *libgm.WrappedMessage:
		if settings == nil || settings.Message == nil {
			return event
		}
		cloned, ok := proto.Clone(settings.Message).(*gmproto.Message)
		if ok {
			return &libgm.WrappedMessage{Message: cloned, IsOld: settings.IsOld}
		}
	case *gmproto.TypingData:
		cloned, ok := proto.Clone(settings).(*gmproto.TypingData)
		if ok {
			return cloned
		}
	}
	return event
}

// relevantEvent reports whether the queued-event consumer handles the event.
func relevantEvent(event any) bool {
	switch event.(type) {
	case *events.AuthTokenRefreshed, *events.GaiaLoggedOut, *events.ListenFatalError, *events.AccountChange,
		*events.ListenTemporaryError, *events.ListenRecovered, *events.PhoneNotResponding,
		*events.PhoneRespondingAgain, *events.PhonePingSucceeded, *events.NoDataReceived, *events.ActiveSessionSet, *gmproto.UserAlertEvent,
		*gmproto.Conversation, *libgm.WrappedMessage, *gmproto.TypingData, *libgm.WrappedSettings, *gmproto.Settings, *events.StreamGap,
		*libgm.StreamRetired, *libgm.ContinuityLost:
		return true
	}
	return false
}

func (link *Link) consumeEvents() {
	for event := range link.changes {
		link.consumeQueuedEvent(event)
	}
}

func (link *Link) consumeQueuedEvent(queued any) {
	event, ok := queued.(queuedEvent)
	if !ok {
		return
	}
	link.projectQueuedEvent(event)
}

func invalidatesAtIngress(event any) bool {
	switch event.(type) {
	case *events.ListenTemporaryError, *events.NoDataReceived, *events.ActiveSessionSet,
		*events.StreamGap, *gmproto.Settings:
		return true
	case *libgm.WrappedSettings:
		value := event.(*libgm.WrappedSettings)
		return value == nil || value.IsOld || value.Settings == nil || value.Settings.GetSIMCards() == nil
	default:
		return false
	}
}

func terminalAtIngress(event any) bool {
	switch value := event.(type) {
	case *events.GaiaLoggedOut, *events.ListenFatalError:
		return true
	case *events.AccountChange:
		return !value.IsFake
	default:
		return false
	}
}

func invalidatesOwnerEvidence(event any) bool {
	if _, ok := event.(*events.PhoneNotResponding); ok {
		return true
	}
	return invalidatesAtIngress(event) || terminalAtIngress(event)
}

func (link *Link) commitTerminalLocked(owner uint64, event any) *terminalCompletion {
	if owner != link.generation || link.state != stateLinked || link.unlinking {
		return nil
	}
	state, code := "", ""
	switch value := event.(type) {
	case *events.GaiaLoggedOut:
		state, code = stateNeedsRelink, "relink_needed"
	case *events.ListenFatalError:
		if isFatalAuthError(value.Error) {
			state, code = stateSignedOut, "signed_out"
		} else {
			state, code = stateNeedsRelink, "relink_needed"
		}
	case *events.AccountChange:
		if value.IsFake {
			return nil
		}
		state, code = stateSignedOut, "signed_out"
	default:
		return nil
	}
	link.stateRevision++
	link.state, link.pairingFrom, link.stopCode = state, "", code
	link.healthy, link.responding, link.lastOKMS = false, false, 0
	if state == stateSignedOut {
		link.auth = libgm.NewAuthData()
	}
	link.revokeLocked()
	return link.newTerminalCompletionLocked(owner, state, code)
}

func (link *Link) projectQueuedEvent(queued queuedEvent) {
	switch value := queued.event.(type) {
	case *libgm.WrappedSettings:
		link.recordSettingsFor(queued.generation, queued.streamSource, queued.streamEpoch, queued.receivedAt, value)
	case *gmproto.Conversation:
		link.recordQueuedConversationEventFor(queued.generation, queued.streamSource, queued.streamEpoch, value, queued.pendingConversationEvent)
	case *libgm.WrappedMessage:
		link.projectRcsEventFor(queued, value)
	case *gmproto.TypingData:
		link.projectTypingEventFor(queued, value)
	case *events.GaiaLoggedOut:
		link.transitionFor(queued.generation, stateNeedsRelink, "relink_needed")
	case *events.ListenFatalError:
		if isFatalAuthError(value.Error) {
			link.signOutIfFor(queued.generation, "signed_out", activeState)
		} else {
			link.transitionFor(queued.generation, stateNeedsRelink, "relink_needed")
		}
	case *events.AccountChange:
		if !value.IsFake {
			link.signOutIfFor(queued.generation, "signed_out", activeState)
		}
	case *events.PhoneNotResponding:
		if link.setRespondingFor(queued.generation, false) {
			link.emitFor(queued.generation, "conn", "phone_not_responding", 0)
		}
	case *events.PhoneRespondingAgain:
		if link.setRespondingFor(queued.generation, true) {
			link.emitFor(queued.generation, "conn", "phone_responding", 0)
		}
	case *events.PhonePingSucceeded:
		link.recordPingHealthFor(queued)
	case *events.ListenTemporaryError, *events.StreamGap, *libgm.StreamRetired, *libgm.ContinuityLost:
		link.emitFor(queued.generation, "conn", "temporary_error", 0)
	case *events.ListenRecovered:
		link.emitFor(queued.generation, "conn", "recovered", 0)
	case *events.NoDataReceived:
		link.emitFor(queued.generation, "conn", "no_data", 0)
	case *events.ActiveSessionSet:
		link.emitFor(queued.generation, "session", "active_session_set", 0)
	case *gmproto.UserAlertEvent:
		if value.GetAlertType() == gmproto.AlertType_BROWSER_ACTIVE {
			link.emitFor(queued.generation, "browser", "active", 0)
		} else if value.GetAlertType() == gmproto.AlertType_BROWSER_INACTIVE {
			link.emitFor(queued.generation, "browser", "inactive", 0)
		}
	}
}

func (link *Link) setRespondingFor(generation uint64, responding bool) bool {
	link.mu.Lock()
	defer link.mu.Unlock()
	if link.closed || generation != link.generation {
		return false
	}
	link.responding = responding
	return true
}

// transition moves a linked link to needs_relink, persists and reports it, then ends Run.
// Any other state is left alone, and nothing is persisted or reported unless it changed.
func (link *Link) emitFor(generation uint64, kind, code string, value int64) {
	if !isEventCode(kind, code) {
		return
	}
	link.enqueueOutput(hostOutput{kind: kind, code: code, value: value, generation: generation, revision: link.outputRevision(), requireGeneration: true})
}

func (link *Link) showEmojiFor(owner uint64, emoji string) {
	link.enqueueOutput(hostOutput{emoji: emoji, generation: owner, revision: link.outputRevision(), requirePair: true})
}

func (link *Link) outputRevision() uint64 {
	link.mu.Lock()
	defer link.mu.Unlock()
	return link.stateRevision
}

func (link *Link) recordPingHealthFor(queued queuedEvent) {
	link.mu.Lock()
	if link.closed || queued.generation != link.generation || link.runGeneration != queued.generation || !link.streamOpen || link.streamSource != queued.streamSource || link.streamEpoch != queued.streamEpoch {
		link.mu.Unlock()
		return
	}
	link.responding = true
	link.healthy = true
	link.lastOKMS = time.Now().UnixMilli()
	revision := link.stateRevision
	streamEpoch := link.streamEpoch
	link.mu.Unlock()
	link.enqueueOutput(hostOutput{kind: "health", code: "ok", generation: queued.generation, revision: revision, streamEpoch: streamEpoch, requireGeneration: true, requireRevision: true, requireStreamEpoch: true})
}

func (link *Link) enqueueOutput(output hostOutput) {
	output.done = make(chan struct{})
	link.outputMu.Lock()
	if link.outputCond == nil {
		link.outputMu.Unlock()
		link.deliverUnmanagedOutput(output)
		return
	}
	if link.outputClosed {
		link.outputMu.Unlock()
		return
	}
	link.outputQueue = append(link.outputQueue, output)
	wait := link.outputActive == 0
	link.outputCond.Signal()
	link.outputMu.Unlock()
	if wait {
		<-output.done
	}
}

// enqueueOutputNoWait admits an output without invoking the host or waiting.
func (link *Link) enqueueOutputNoWait(output hostOutput) bool {
	link.outputMu.Lock()
	defer link.outputMu.Unlock()
	if link.outputCond == nil {
		return true
	}
	if link.outputClosed {
		return false
	}
	link.outputQueue = append(link.outputQueue, output)
	link.outputCond.Signal()
	return false
}

func (link *Link) consumeOutputs() {
	for {
		link.outputMu.Lock()
		for len(link.outputQueue) == 0 && !link.outputClosed {
			link.outputCond.Wait()
		}
		if len(link.outputQueue) == 0 && link.outputClosed {
			link.finalizeCloseLocked()
			link.outputMu.Unlock()
			return
		}
		output := link.outputQueue[0]
		link.outputQueue[0] = hostOutput{}
		link.outputQueue = link.outputQueue[1:]
		if len(link.outputQueue) == 0 {
			link.outputQueue = nil
		}
		if !link.outputAdmitted(output) {
			close(output.done)
			link.outputMu.Unlock()
			continue
		}
		link.outputActive++
		link.outputMu.Unlock()
		link.deliverOutput(output)
	}
}

func (link *Link) outputAdmitted(output hostOutput) bool {
	link.mu.Lock()
	defer link.mu.Unlock()
	admitted := !link.closed
	if output.requireGeneration {
		admitted = admitted && link.generation == output.generation
	}
	if output.requirePair {
		admitted = admitted && link.generation == output.generation && link.pairOwner == output.generation
	}
	if output.requireRevision {
		admitted = admitted && link.stateRevision == output.revision
	}
	if output.requireStream {
		admitted = admitted && link.streamEpoch == output.streamEpoch && link.hasReceiveVerificationLocked()
	}
	if output.requireStreamEpoch {
		admitted = admitted && link.streamEpoch == output.streamEpoch
	}
	return admitted
}

func (link *Link) deliverUnmanagedOutput(output hostOutput) {
	if link.outputAdmitted(output) {
		link.callHost(output)
	}
}

func (link *Link) deliverOutput(output hostOutput) {
	if link.outputAdmitted(output) {
		link.callHost(output)
	}
	close(output.done)

	link.outputMu.Lock()
	link.outputActive--
	link.finalizeCloseLocked()
	link.outputMu.Unlock()
}

func (link *Link) callHost(output hostOutput) {
	switch {
	case output.emoji != "":
		link.host.ShowEmoji(output.emoji, int64(output.generation), int64(output.revision))
	case output.rcsRecord != "":
		link.host.RcsEvent(output.rcsRecord, int64(output.generation), int64(output.revision), int64(output.streamEpoch))
	case output.typingRecord != "":
		link.host.TypingEvent(output.typingRecord, int64(output.generation), int64(output.revision), int64(output.streamEpoch))
	default:
		link.host.Event(output.kind, output.code, output.value, int64(output.generation), int64(output.revision))
	}
}

func (link *Link) finalizeCloseLocked() {
	if link.outputClosed && link.closeReady && link.outputActive == 0 {
		openLink.CompareAndSwap(link, nil)
	}
}

// emit reports a listed event to the host. Nothing reaches the host after Close.
func (link *Link) emit(kind, code string, value int64) {
	if !isEventCode(kind, code) {
		return
	}
	link.mu.Lock()
	generation, revision := link.generation, link.stateRevision
	link.mu.Unlock()
	link.enqueueOutput(hostOutput{kind: kind, code: code, value: value, generation: generation, revision: revision})
}
