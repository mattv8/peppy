package gmlink

import (
	"encoding/json"
	"maps"

	"go.mau.fi/mautrix-gmessages/pkg/libgm"
)

func cloneAuthData(auth *libgm.AuthData) (*libgm.AuthData, error) {
	if auth == nil {
		return libgm.NewAuthData(), nil
	}
	return auth.Snapshot()
}

func (link *Link) captureRuntimeAuth(candidate *libgm.AuthData) (uint64, *libgm.AuthData, error) {
	link.authCaptureMu.Lock()
	defer link.authCaptureMu.Unlock()
	link.authCaptureRevision++
	revision := link.authCaptureRevision
	snapshot := link.authSnapshot
	if snapshot == nil {
		snapshot = cloneAuthData
	}
	captured, err := snapshot(candidate)
	return revision, captured, err
}

func (link *Link) persistRuntimeAuth(generation uint64, candidate *libgm.AuthData) error {
	revision, snapshot, err := link.captureRuntimeAuth(candidate)
	if err != nil {
		return errPersistFailed
	}
	return link.persistRuntimeAuthSnapshot(generation, revision, snapshot)
}

func (link *Link) persistRuntimeAuthSnapshot(generation, revision uint64, snapshot *libgm.AuthData) error {
	link.persistMu.Lock()
	defer link.persistMu.Unlock()
	link.mu.Lock()
	if link.closed || generation != link.generation || link.runGeneration != generation || revision <= link.authPersistRevision {
		link.mu.Unlock()
		return nil
	}
	link.auth = snapshot
	link.authPersistRevision = revision
	link.seq++
	return link.marshalAndPersist()
}

// persistRotated persists a relink's rotated cookies. The stored auth takes them, so a
// relink that fails keeps the rotations. Only the pair that created the client, while it
// still owns the link, takes them: a rotation from an earlier pair, or one that lands
// after sign-out or unlink, writes nothing.
func (link *Link) persistRotatedFor(operation uint64, candidate *libgm.AuthData, owner chan struct{}) func() error {
	return func() error {
		candidate.CookiesLock.RLock()
		cookies := maps.Clone(candidate.Cookies)
		candidate.CookiesLock.RUnlock()
		link.mu.Lock()
		if link.state != statePairing || link.pairDone != owner || link.pairOwner != operation || link.generation != operation {
			link.mu.Unlock()
			return nil
		}
		link.auth.SetCookies(cookies)
		link.mu.Unlock()
		return link.persistIfGeneration(operation)
	}
}

func (link *Link) newTerminalCompletionLocked(owner uint64, state, code string) *terminalCompletion {
	auth, err := json.Marshal(link.auth)
	if err != nil {
		return nil
	}
	runGeneration := uint64(0)
	if link.runGeneration == owner {
		runGeneration = owner
	}
	var runWaited chan struct{}
	if runGeneration != 0 {
		runWaited = make(chan struct{})
	}
	completion := &terminalCompletion{
		generation:    link.generation,
		runGeneration: runGeneration,
		revision:      link.stateRevision,
		state: persistedState{
			Version:           stateVersion,
			State:             state,
			PairingFrom:       "",
			StopCode:          code,
			PairingEvidenceID: link.pairingEvidenceID,
			Auth:              auth,
		},
		kind:         "link",
		code:         code,
		done:         make(chan struct{}),
		outputQueued: make(chan struct{}),
		runWaited:    runWaited,
	}
	link.pendingCompletion = completion
	link.completionWG.Add(1)
	return completion
}

func (link *Link) completeTerminal(completion *terminalCompletion) {
	link.persistMu.Lock()
	link.mu.Lock()
	persistCurrent := link.pendingCompletion == completion && link.state == completion.state.State && link.stopCode == completion.state.StopCode && (link.stateRevision == completion.revision || link.closed)
	var state persistedState
	var err error
	if persistCurrent {
		link.seq++
		state = completion.state
		state.Seq = link.seq
	}
	link.mu.Unlock()
	if persistCurrent {
		encoded, marshalErr := json.Marshal(state)
		err = marshalErr
		if err == nil {
			err = link.host.PersistState(encoded)
		}
	}
	link.persistMu.Unlock()

	link.mu.Lock()
	completion.err = err
	current := link.pendingCompletion == completion && link.stateRevision == completion.revision && link.state == completion.state.State && link.stopCode == completion.state.StopCode
	runFailure := persistCurrent && err != nil && completion.runGeneration != 0 && link.runGeneration == completion.runGeneration && (current || link.closed)
	failureCurrent := persistCurrent && err != nil && current && !link.closed
	if runFailure {
		link.runExitCode = "persist_failed"
	}
	if link.pendingCompletion == completion {
		link.pendingCompletion = nil
	}
	link.mu.Unlock()
	close(completion.done)
	link.completionWG.Done()
	if failureCurrent {
		close(completion.outputQueued)
		link.stopFatalFor(completion.generation, "persist_failed", false)
		return
	}
	if persistCurrent && current && err == nil && completion.kind != "" {
		link.enqueueOutput(hostOutput{kind: completion.kind, code: completion.code, generation: completion.generation, revision: completion.revision, requireRevision: true})
	}
	close(completion.outputQueued)
}

type persistedStateWrite struct {
	Version           int             `json:"version"`
	Seq               uint64          `json:"seq"`
	State             string          `json:"state"`
	PairingFrom       string          `json:"pairing_from,omitempty"`
	StopCode          string          `json:"stop_code"`
	PairingEvidenceID string          `json:"pairing_evidence_id,omitempty"`
	Auth              *libgm.AuthData `json:"auth"`
}

func (link *Link) persistedStateWriteLocked(auth *libgm.AuthData) persistedStateWrite {
	return persistedStateWrite{Version: stateVersion, Seq: link.seq, State: link.state, PairingFrom: link.pairingFrom, StopCode: link.stopCode, PairingEvidenceID: link.pairingEvidenceID, Auth: auth}
}

func (link *Link) marshalPersistedStateLocked() ([]byte, error) {
	return json.Marshal(link.persistedStateWriteLocked(link.auth))
}

// persist writes the envelope. It writes nothing once the link is closed.
func (link *Link) persistIfGeneration(generation uint64) error {
	link.persistMu.Lock()
	defer link.persistMu.Unlock()
	link.mu.Lock()
	if link.closed || generation != link.generation {
		link.mu.Unlock()
		return nil
	}
	link.seq++
	return link.marshalAndPersist()
}

func (link *Link) persist() error {
	link.persistMu.Lock()
	defer link.persistMu.Unlock()
	link.mu.Lock()
	if link.closed {
		link.mu.Unlock()
		return errLinkClosed
	}
	link.seq++
	return link.marshalAndPersist()
}

// marshalAndPersist releases link.mu after capturing the state; the caller holds persistMu.
func (link *Link) marshalAndPersist() error {
	encoded, err := link.marshalPersistedStateLocked()
	link.mu.Unlock()
	if err != nil {
		return errPersistFailed
	}
	if err := link.host.PersistState(encoded); err != nil {
		return errPersistFailed
	}
	return nil
}
