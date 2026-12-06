//go:build unix

package launch

import (
	"fmt"
	"net"
	"os"
	"os/exec"
	"syscall"

	"golang.org/x/sys/unix"
)

func Prepare(s Spec) (*Prepared, error) {
	if err := validate(s); err != nil {
		return nil, err
	}
	fds, err := unix.Socketpair(unix.AF_UNIX, socketType, 0)
	if err != nil {
		return nil, fmt.Errorf("socketpair: %w", err)
	}
	unix.CloseOnExec(fds[0])
	unix.CloseOnExec(fds[1])
	parent := os.NewFile(uintptr(fds[0]), "plugin-parent")
	child := os.NewFile(uintptr(fds[1]), "plugin-child")
	conn, err := net.FileConn(parent)
	parent.Close()
	if err != nil {
		child.Close()
		return nil, fmt.Errorf("socket connection: %w", err)
	}
	statusRead, statusWrite, err := os.Pipe()
	if err != nil {
		conn.Close()
		child.Close()
		return nil, fmt.Errorf("status pipe: %w", err)
	}
	cmd := exec.Command(s.Executable, "plugin-launch", "--program", s.Program, "--sha256", s.SHA256, "--run-dir", s.RunDir, "--accounts-dir", s.AccountsDir, "--tmp-dir", s.TmpDir)
	cmd.Env = []string{}
	cmd.ExtraFiles = []*os.File{child, statusWrite}
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	return &Prepared{Cmd: cmd, Conn: conn, child: child, statusRead: statusRead, statusWrite: statusWrite}, nil
}
