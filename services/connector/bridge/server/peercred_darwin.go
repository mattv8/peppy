//go:build darwin

package server

import "golang.org/x/sys/unix"

// readPeerUID reads LOCAL_PEERCRED from a connected Unix socket.
func readPeerUID(fd int) (uint32, error) {
	cred, err := unix.GetsockoptXucred(fd, unix.SOL_LOCAL, unix.LOCAL_PEERCRED)
	if err != nil {
		return 0, err
	}
	return cred.Uid, nil
}
