//go:build !linux

package host

import (
	"errors"
	"net"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/plugin/pkg"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/remote"
)

// ProcessSpec describes one plugin process to launch (see process.go on Linux).
type ProcessSpec struct {
	PluginID    string
	Executable  string
	Program     pkg.Extracted
	AccountsDir string
	TmpDir      string
	Logf        func(format string, args ...any)
}

// Process is never created off Linux: StartProcess always fails, so its methods are unreachable.
type Process struct{}

var _ remote.Process = (*Process)(nil)

// StartProcess refuses to run plugin processes on this platform.
func StartProcess(s ProcessSpec) (*Process, error) {
	return nil, errors.New("plugin processes need Linux")
}

func (p *Process) Conn() net.Conn                { return nil }
func (p *Process) Kill() error                   { return nil }
func (p *Process) Terminate(grace time.Duration) {}
func (p *Process) Done() <-chan struct{}         { return nil }
func (p *Process) Wait() error                   { return nil }
