package launch

import "golang.org/x/sys/unix"

const seccompArch = unix.AUDIT_ARCH_AARCH64
const seccompX32 = false

var seccompExtraDenied = []uint32{}
