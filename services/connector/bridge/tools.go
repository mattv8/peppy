//go:build tools

// Package bridge keeps the declared module dependencies in go.mod until the host imports them.
package bridge

import (
	_ "github.com/google/uuid"
	_ "golang.org/x/crypto/chacha20poly1305"
	_ "golang.org/x/sys/unix"
)
