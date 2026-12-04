//go:build linux

package server

import "golang.org/x/sys/unix"

// readPeerUID reads SO_PEERCRED from a connected Unix socket.
func readPeerUID(fd int) (uint32, error) {
	cred, err := unix.GetsockoptUcred(fd, unix.SOL_SOCKET, unix.SO_PEERCRED)
	if err != nil {
		return 0, err
	}
	return cred.Uid, nil
}
