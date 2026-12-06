package launch

import "golang.org/x/sys/unix"

const seccompArch = unix.AUDIT_ARCH_X86_64
const seccompX32 = true

var seccompExtraDenied = []uint32{unix.SYS_CHMOD, unix.SYS_CHOWN, unix.SYS_LCHOWN}
