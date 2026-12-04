package store

import (
	"crypto/sha256"
	"errors"
	"io"
	"sync"

	"golang.org/x/crypto/hkdf"
)

const keyLen = 32

// ErrKeyringClosed reports key derivation after Keyring.Close.
var ErrKeyringClosed = errors.New("store: keyring closed")

var errInvalidStoreKey = errors.New("store: store key must be 32 bytes")

// Keyring derives per-database keys from the store key. NewKeyring takes
// ownership of the key slice; Close zeroizes it.
type Keyring struct {
	mu       sync.Mutex
	storeKey []byte
	closed   bool
}

// NewKeyring takes ownership of storeKey. The caller must not use or retain it
// afterwards; Close zeroizes it.
func NewKeyring(storeKey []byte) *Keyring {
	return &Keyring{storeKey: storeKey}
}

// Close zeroizes the store key. Later derivations fail.
func (k *Keyring) Close() error {
	k.mu.Lock()
	defer k.mu.Unlock()
	clear(k.storeKey)
	k.closed = true
	return nil
}

func (k *Keyring) accountKey(network, accountID string) ([]byte, error) {
	return k.derive("peppy.connector.account.v1\x00" + network + "\x00" + accountID)
}

func (k *Keyring) pendingKey(network, loginID string) ([]byte, error) {
	return k.derive("peppy.connector.pending.v1\x00" + network + "\x00" + loginID)
}

func (k *Keyring) hostKey() ([]byte, error) {
	return k.derive("peppy.connector.host.v1\x00")
}

// derive returns a fresh 32-byte HKDF-SHA256 key. The caller owns and zeroes it.
func (k *Keyring) derive(info string) ([]byte, error) {
	k.mu.Lock()
	defer k.mu.Unlock()
	if k.closed {
		return nil, ErrKeyringClosed
	}
	if len(k.storeKey) != keyLen {
		return nil, errInvalidStoreKey
	}
	key := make([]byte, keyLen)
	if _, err := io.ReadFull(hkdf.New(sha256.New, k.storeKey, nil, []byte(info)), key); err != nil {
		clear(key)
		return nil, err
	}
	return key, nil
}
