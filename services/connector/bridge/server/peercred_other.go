//go:build !linux && !darwin

package server

// readPeerUID refuses every connection on platforms without a peer-credential check.
func readPeerUID(int) (uint32, error) {
	return 0, errPeerCredUnsupported
}
