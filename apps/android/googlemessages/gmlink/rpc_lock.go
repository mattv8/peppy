package gmlink

import (
	"context"
	"sync"
)

type rpcLock struct {
	once sync.Once
	ch   chan struct{}
}

func (lock *rpcLock) acquireCh() chan struct{} {
	lock.once.Do(func() { lock.ch = make(chan struct{}, 1) })
	return lock.ch
}

func (lock *rpcLock) Lock() {
	lock.acquireCh() <- struct{}{}
}

func (lock *rpcLock) Unlock() {
	<-lock.acquireCh()
}

func (lock *rpcLock) TryLock() bool {
	select {
	case lock.acquireCh() <- struct{}{}:
		return true
	default:
		return false
	}
}

func (lock *rpcLock) LockContext(ctx context.Context) bool {
	if lock.TryLock() {
		return true
	}
	select {
	case lock.acquireCh() <- struct{}{}:
		return true
	case <-ctx.Done():
		return false
	}
}
