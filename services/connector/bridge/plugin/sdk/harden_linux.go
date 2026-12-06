//go:build linux

package sdk

import "golang.org/x/sys/unix"

// harden clears the dumpable flag, so the bridge cannot read this process's memory (spec §7).
func harden() error {
	return unix.Prctl(unix.PR_SET_DUMPABLE, 0, 0, 0, 0)
}
