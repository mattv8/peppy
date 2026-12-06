//go:build linux

package launch

import "golang.org/x/sys/unix"

const socketType = unix.SOCK_STREAM | unix.SOCK_CLOEXEC
