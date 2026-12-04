package server

import (
	"errors"
	"net"
)

// peerUID returns the effective user id of the process on the other end of conn.
func peerUID(conn *net.UnixConn) (uint32, error) {
	raw, err := conn.SyscallConn()
	if err != nil {
		return 0, err
	}
	var uid uint32
	var credErr error
	if err := raw.Control(func(fd uintptr) {
		uid, credErr = readPeerUID(int(fd))
	}); err != nil {
		return 0, err
	}
	return uid, credErr
}

// errPeerCredUnsupported is returned on platforms without a peer-credential implementation.
var errPeerCredUnsupported = errors.New("peer credentials are not supported on this platform")
