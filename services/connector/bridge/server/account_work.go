package server

import (
	"sync"

	"github.com/mattv8/peppy/services/connector/bridge/network"
)

var errAccountFenced = network.ErrAccountFenced

type accountKey struct {
	network string
	id      string
}

type accountActivity struct {
	active          int
	done            chan struct{}
	logoutFenced    bool
	logoutActive    bool
	logoutOK        bool
	providerCall    bool
	successRevision uint64
}

type accountWork struct {
	mu       sync.Mutex
	accounts map[accountKey]*accountActivity
	revision uint64
	changed  chan struct{}
}

func (w *accountWork) snapshot() (uint64, <-chan struct{}) {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.changed == nil {
		w.changed = make(chan struct{})
	}
	return w.revision, w.changed
}

func (w *accountWork) change() {
	w.revision++
	if w.changed != nil {
		close(w.changed)
	}
	w.changed = make(chan struct{})
}

func (w *accountWork) get(key accountKey) *accountActivity {
	if w.accounts == nil {
		w.accounts = make(map[accountKey]*accountActivity)
	}
	if w.accounts[key] == nil {
		w.accounts[key] = &accountActivity{}
	}
	return w.accounts[key]
}

func (w *accountWork) admit(key accountKey) bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.admitLocked(key)
}

func (w *accountWork) admitAccountState(key accountKey, loggedOut bool) (bool, bool) {
	w.mu.Lock()
	defer w.mu.Unlock()
	account := w.get(key)
	if account.logoutFenced {
		return false, loggedOut && account.providerCall
	}
	return w.admitLocked(key), false
}

func (w *accountWork) setProviderCall(key accountKey, active bool) {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.get(key).providerCall = active
}

func (w *accountWork) admitLocked(key accountKey) bool {
	account := w.get(key)
	if account.logoutFenced {
		return false
	}
	w.startLocked(account)
	return true
}

func (w *accountWork) startLocked(account *accountActivity) {
	if account.active == 0 {
		account.done = make(chan struct{})
	}
	account.active++
}

func (w *accountWork) admitRelink(key accountKey, loginRevision uint64) bool {
	admitted, _ := w.admitRelinkOrWait(key, loginRevision)
	return admitted
}

func (w *accountWork) admitRelinkOrWait(key accountKey, loginRevision uint64) (bool, <-chan struct{}) {
	w.mu.Lock()
	defer w.mu.Unlock()
	account := w.get(key)
	if loginRevision < account.successRevision || (account.logoutFenced && (!account.logoutOK || account.logoutActive)) {
		if account.logoutActive && account.logoutOK && loginRevision >= account.successRevision {
			return false, w.changed
		}
		return false, nil
	}
	w.startLocked(account)
	return true, nil
}

// admitDelivery checks the snapshot and the fence atomically with admission.
// A nil wait channel means the snapshot changed and must be reread immediately.
func (w *accountWork) admitDelivery(key accountKey, revision uint64) (bool, <-chan struct{}) {
	w.mu.Lock()
	defer w.mu.Unlock()
	if revision != w.revision {
		return false, nil
	}
	if !w.admitLocked(key) {
		return false, w.changed
	}
	return true, nil
}

func (w *accountWork) finish(key accountKey) {
	w.mu.Lock()
	defer w.mu.Unlock()
	account := w.get(key)
	account.active--
	if account.active == 0 {
		close(account.done)
		if !account.logoutFenced && account.successRevision == 0 {
			delete(w.accounts, key)
		}
	}
}

func (w *accountWork) beginLogout(key accountKey) (<-chan struct{}, bool) {
	w.mu.Lock()
	defer w.mu.Unlock()
	account := w.get(key)
	if account.logoutActive {
		return nil, false
	}
	account.logoutFenced = true
	account.logoutActive = true
	account.logoutOK = false
	w.change()
	if account.active == 0 {
		done := make(chan struct{})
		close(done)
		return done, true
	}
	return account.done, true
}

// markLogoutSuccess records the durable boundary before confirmation can be observed.
func (w *accountWork) markLogoutSuccess(key accountKey) {
	w.mu.Lock()
	defer w.mu.Unlock()
	account := w.get(key)
	w.change()
	account.successRevision = w.revision
	account.logoutOK = true
}

func (w *accountWork) finishLogout(key accountKey, success bool) {
	w.mu.Lock()
	defer w.mu.Unlock()
	account := w.get(key)
	account.logoutActive = false
	account.logoutOK = success
	w.change()
}

func (w *accountWork) loginCompletionWait(key accountKey, loginRevision uint64) <-chan struct{} {
	w.mu.Lock()
	defer w.mu.Unlock()
	account := w.accounts[key]
	if account != nil && account.logoutActive && account.logoutOK && loginRevision >= account.successRevision {
		return w.changed
	}
	return nil
}

func (w *accountWork) completeLogin(key accountKey, loginRevision uint64) {
	w.mu.Lock()
	defer w.mu.Unlock()
	account := w.accounts[key]
	if account != nil && account.logoutFenced && account.logoutOK && !account.logoutActive && loginRevision >= account.successRevision {
		account.logoutFenced = false
		w.change()
	}
}
