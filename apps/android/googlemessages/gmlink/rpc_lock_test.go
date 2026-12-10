package gmlink

import (
	"context"
	"testing"
)

func TestRPCLockContextCancellation(t *testing.T) {
	var lock rpcLock
	lock.Lock()
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if lock.LockContext(ctx) {
		t.Fatal("acquired a held lock with a canceled context")
	}
	lock.Unlock()
	if !lock.TryLock() {
		t.Fatal("unlocked lock could not be acquired")
	}
	lock.Unlock()
}
