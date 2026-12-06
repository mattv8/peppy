//go:build !linux

package sdk

// harden does nothing off Linux: the dumpable flag is a Linux process setting.
func harden() error {
	return nil
}
