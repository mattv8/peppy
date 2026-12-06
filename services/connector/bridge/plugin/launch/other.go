//go:build !linux

package launch

import "fmt"

func HardenSelf() error        { return nil }
func ProbeFence() FenceStatus  { return FenceStatus{Reason: "unsupported platform"} }
func Main(args []string) error { return fmt.Errorf("unsupported platform") }
func ApplyFence(runDir, accountsDir, tmpDir string) (FenceStatus, error) {
	return FenceStatus{}, fmt.Errorf("unsupported platform")
}
