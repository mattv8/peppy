package launch

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
)

type Spec struct{ Executable, Program, SHA256, RunDir, AccountsDir, TmpDir string }
type Prepared struct {
	Cmd         *exec.Cmd
	Conn        net.Conn
	child       *os.File
	statusRead  *os.File
	statusWrite *os.File
}

// ErrLaunchSetup identifies a launcher error reported before plugin exec.
var ErrLaunchSetup = errors.New("plugin launch setup failed")

// ErrProgramFormat identifies a kernel refusal of the executable format.
var ErrProgramFormat = errors.New("plugin executable format rejected")

const execMarker = "EXEC\n"

// ExecStatus requires the pre-exec marker followed by EOF, or returns a
// reported ErrLaunchSetup or ErrProgramFormat.
func (p *Prepared) ExecStatus(ctx context.Context) error {
	file := p.statusRead
	if file == nil {
		return fmt.Errorf("launch status pipe is closed")
	}
	p.statusRead = nil
	defer file.Close()
	type result struct {
		data []byte
		err  error
	}
	done := make(chan result, 1)
	go func() {
		data, err := io.ReadAll(io.LimitReader(file, int64(len(execMarker)+513)))
		done <- result{data, err}
	}()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case r := <-done:
		if r.err != nil {
			return fmt.Errorf("read launch status: %w", r.err)
		}
		record := string(r.data)
		if record == execMarker {
			return nil
		}
		reason := strings.TrimPrefix(record, execMarker)
		if strings.HasPrefix(reason, "FORMAT:") {
			if len(reason) > 512 {
				reason = reason[:512]
			}
			return fmt.Errorf("%w: %s", ErrProgramFormat, strings.TrimPrefix(reason, "FORMAT:"))
		}
		if !strings.HasPrefix(reason, "SETUP:") {
			return fmt.Errorf("%w: launcher exited without a valid exec marker", ErrLaunchSetup)
		}
		if len(reason) > 512 {
			reason = reason[:512]
		}
		return fmt.Errorf("%w: %s", ErrLaunchSetup, strings.TrimPrefix(reason, "SETUP:"))
	}
}

type FenceStatus struct {
	Applied bool
	ABI     int
	Reason  string
}

var hashPattern = regexp.MustCompile(`^[0-9a-f]{64}$`)

func inside(dir, path string) bool {
	rel, err := filepath.Rel(dir, path)
	return err == nil && rel != "." && rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator))
}
func validate(s Spec) error {
	if !filepath.IsAbs(s.Executable) {
		return fmt.Errorf("path must be absolute: %q", s.Executable)
	}
	return validateLaunch(s)
}
func validateLaunch(s Spec) error {
	for _, p := range []string{s.Program, s.RunDir, s.AccountsDir, s.TmpDir} {
		if !filepath.IsAbs(p) {
			return fmt.Errorf("path must be absolute: %q", p)
		}
	}
	if !hashPattern.MatchString(s.SHA256) {
		return fmt.Errorf("invalid SHA-256")
	}
	if !inside(s.RunDir, s.Program) {
		return fmt.Errorf("program outside run directory")
	}
	return nil
}
func (p *Prepared) AfterStart() error {
	var err error
	if p.child != nil {
		err = p.child.Close()
		p.child = nil
	}
	if p.statusWrite != nil {
		if e := p.statusWrite.Close(); err == nil {
			err = e
		}
		p.statusWrite = nil
	}
	return err
}
func (p *Prepared) Abort() error {
	err := p.AfterStart()
	if p.statusRead != nil {
		if e := p.statusRead.Close(); err == nil {
			err = e
		}
		p.statusRead = nil
	}
	if p.Conn != nil {
		if e := p.Conn.Close(); err == nil {
			err = e
		}
		p.Conn = nil
	}
	return err
}
