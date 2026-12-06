//go:build linux && !amd64 && !arm64

package launch

import "fmt"

func installSeccomp() error { return fmt.Errorf("unsupported seccomp architecture") }
