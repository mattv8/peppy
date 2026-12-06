//go:build linux && (amd64 || arm64)

package launch

import (
	"fmt"
	"os"
	"unsafe"

	"golang.org/x/sys/unix"
)

// Forked descendants inherit the filter's original launcher PID; they cannot
// signal their own new PID using the restricted signal syscalls.
func installSeccomp() error {
	const load = unix.BPF_LD | unix.BPF_W | unix.BPF_ABS
	const equal = unix.BPF_JMP | unix.BPF_JEQ | unix.BPF_K
	const ret = unix.BPF_RET | unix.BPF_K
	deny := uint32(unix.SECCOMP_RET_ERRNO | uint32(unix.EPERM))
	f := []unix.SockFilter{
		{Code: load, K: 4}, {Code: equal, Jt: 1, K: seccompArch}, {Code: ret, K: unix.SECCOMP_RET_KILL_PROCESS},
		{Code: load, K: 0},
	}
	if seccompX32 {
		f = append(f, unix.SockFilter{Code: unix.BPF_JMP | unix.BPF_JSET | unix.BPF_K, Jf: 1, K: 0x40000000}, unix.SockFilter{Code: ret, K: unix.SECCOMP_RET_KILL_PROCESS})
	}
	denied := append([]uint32{unix.SYS_FCHMODAT, unix.SYS_FCHMODAT2, unix.SYS_FCHOWNAT, unix.SYS_SETXATTR, unix.SYS_LSETXATTR, unix.SYS_REMOVEXATTR, unix.SYS_LREMOVEXATTR, unix.SYS_SETXATTRAT, unix.SYS_REMOVEXATTRAT, unix.SYS_TRUNCATE, unix.SYS_PIDFD_SEND_SIGNAL, unix.SYS_PROCESS_VM_WRITEV, unix.SYS_PROCESS_VM_READV, unix.SYS_PTRACE, unix.SYS_TKILL, unix.SYS_SETPGID, unix.SYS_SETSID}, seccompExtraDenied...)
	for _, nr := range denied {
		f = append(f, unix.SockFilter{Code: equal, Jf: 1, K: nr}, unix.SockFilter{Code: ret, K: deny})
	}
	// clone flags are args[0] on both supported architectures.
	f = append(f,
		unix.SockFilter{Code: equal, Jf: 4, K: unix.SYS_CLONE},
		unix.SockFilter{Code: load, K: 16},
		unix.SockFilter{Code: unix.BPF_JMP | unix.BPF_JSET | unix.BPF_K, Jf: 1, K: unix.CLONE_PARENT},
		unix.SockFilter{Code: ret, K: deny},
		unix.SockFilter{Code: ret, K: unix.SECCOMP_RET_ALLOW},
		unix.SockFilter{Code: equal, Jf: 1, K: unix.SYS_CLONE3},
		unix.SockFilter{Code: ret, K: unix.SECCOMP_RET_ERRNO | uint32(unix.ENOSYS)},
	)
	pid := uint32(os.Getpid())
	// kill takes a signed pid_t; encode the plugin's negative process group.
	groupPID := uint32(-int32(pid))
	// seccomp_data.args[0] low word is at byte 16 on these little-endian architectures.
	addSignal := func(nr uint32, allowed ...uint32) {
		block := []unix.SockFilter{{Code: load, K: 16}}
		for _, target := range allowed {
			block = append(block, unix.SockFilter{Code: equal, Jf: 1, K: target}, unix.SockFilter{Code: ret, K: unix.SECCOMP_RET_ALLOW})
		}
		block = append(block, unix.SockFilter{Code: ret, K: deny})
		f = append(f, unix.SockFilter{Code: equal, Jf: uint8(len(block)), K: nr})
		f = append(f, block...)
	}
	addSignal(unix.SYS_KILL, pid, groupPID)
	addSignal(unix.SYS_TGKILL, pid)
	addSignal(unix.SYS_RT_SIGQUEUEINFO, pid)
	addSignal(unix.SYS_RT_TGSIGQUEUEINFO, pid)
	addSignal(unix.SYS_PRLIMIT64, 0, pid)
	// seccomp_data.args[1] is at byte 24. Unlisted commands stay available,
	// including SQLite's fcntl locks.
	denyCommands := func(nr uint32, commands ...uint32) {
		block := []unix.SockFilter{{Code: load, K: 24}}
		for _, command := range commands {
			block = append(block, unix.SockFilter{Code: equal, Jf: 1, K: command}, unix.SockFilter{Code: ret, K: deny})
		}
		block = append(block, unix.SockFilter{Code: ret, K: unix.SECCOMP_RET_ALLOW})
		f = append(f, unix.SockFilter{Code: equal, Jf: uint8(len(block)), K: nr})
		f = append(f, block...)
	}
	denyCommands(unix.SYS_FCNTL, unix.F_SETOWN, unix.F_SETOWN_EX, unix.F_SETSIG)
	// FIOSETOWN is 0x8901 in Linux asm-generic/sockios.h.
	denyCommands(unix.SYS_IOCTL, 0x8901, unix.SIOCSPGRP)
	f = append(f, unix.SockFilter{Code: ret, K: unix.SECCOMP_RET_ALLOW})
	prog := unix.SockFprog{Len: uint16(len(f)), Filter: &f[0]}
	if err := unix.Prctl(unix.PR_SET_SECCOMP, unix.SECCOMP_MODE_FILTER, uintptr(unsafe.Pointer(&prog)), 0, 0); err != nil {
		return fmt.Errorf("set seccomp: %w", err)
	}
	return nil
}
