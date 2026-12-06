//go:build unix && !linux

package launch

import "golang.org/x/sys/unix"

const socketType = unix.SOCK_STREAM
