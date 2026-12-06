//go:build linux

package host

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"log"
	"net"
	"os"
	"os/exec"
	"strings"
	"sync"
	"syscall"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/mattv8/peppy/services/connector/bridge/plugin/launch"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/pkg"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/remote"
	"golang.org/x/sys/unix"
)

const (
	maxLogLine           = 1 << 10 // bytes kept from one log line, before control characters are removed
	maxLogLinesPerSecond = 100     // across both streams of one process
	pumpBufferSize       = 4 << 10
	// drainTimeout bounds how long Done waits for output after the group is killed. Plugins cannot
	// leave their group (seccomp denies setsid and setpgid), so this only matters if a descendant
	// keeps the pipes open after the group kill.
	drainTimeout = 2 * time.Second
	// execStatusTimeout bounds the launcher's report that it reached exec.
	execStatusTimeout = 30 * time.Second
)

// ProcessSpec describes one plugin process to launch.
type ProcessSpec struct {
	PluginID    string
	Executable  string        // the bridge binary, run in launcher mode
	Program     pkg.Extracted // Program.Dir is the run dir; removed after exit
	AccountsDir string
	TmpDir      string
	Logf        func(format string, args ...any) // nil → log.Printf
}

// Process is one launched plugin process and its process group. The caller owns Conn and closes
// it when done; the process does not close it.
//
// Containment: the launcher starts the plugin in its own session and process group, and seccomp
// denies setpgid and setsid, so descendants stay in that group and the group kill at exit reaches
// them. Seccomp is the enforcement; the group kill depends on it. The container's pids_limit and
// init: true are the outer bound.
type Process struct {
	pluginID string
	logf     func(format string, args ...any)
	cmd      *exec.Cmd
	conn     net.Conn
	runDir   string
	pipes    []*os.File // output read ends
	pumps    sync.WaitGroup
	limiter  lineLimiter
	done     chan struct{}

	// mu serializes signals against the reap. It is held across cmd.Wait on the normal path, so a
	// group signal never reaches a reaped pid.
	mu         sync.Mutex
	reaped     bool  // set, with cmd.Wait, before the leader is reaped
	leaderOnly bool  // the leader's exit could not be observed; signal the leader handle only
	waitErr    error // the leader's exit status; set before done is closed
}

var _ remote.Process = (*Process)(nil)

// StartProcess launches the program through the launcher and waits until it reports exec. On
// failure the process is reaped, the run dir is removed and the error wraps launch.ErrLaunchSetup
// when the launcher reported a setup error.
func StartProcess(s ProcessSpec) (*Process, error) {
	logf := s.Logf
	if logf == nil {
		logf = log.Printf
	}
	runDir := s.Program.Dir
	fail := func(err error) (*Process, error) {
		_ = removeTree(runDir)
		return nil, err
	}
	for _, dir := range []string{s.AccountsDir, s.TmpDir} {
		if err := os.MkdirAll(dir, 0o700); err != nil {
			return fail(err)
		}
	}
	pre, err := launch.Prepare(launch.Spec{
		Executable:  s.Executable,
		Program:     s.Program.Program,
		SHA256:      s.Program.SHA256,
		RunDir:      runDir,
		AccountsDir: s.AccountsDir,
		TmpDir:      s.TmpDir,
	})
	if err != nil {
		return fail(err)
	}
	outR, outW, err := os.Pipe()
	if err != nil {
		_ = pre.Abort()
		return fail(err)
	}
	errR, errW, err := os.Pipe()
	if err != nil {
		_ = pre.Abort()
		closeFiles(outR, outW)
		return fail(err)
	}
	pre.Cmd.Stdout = outW
	pre.Cmd.Stderr = errW
	if err := pre.Cmd.Start(); err != nil {
		_ = pre.Abort()
		closeFiles(outR, outW, errR, errW)
		return fail(err)
	}
	if err := pre.AfterStart(); err != nil {
		logf("plugin %s: close launcher socket: %v", s.PluginID, err)
	}
	closeFiles(outW, errW) // the child holds the write ends now

	p := &Process{
		pluginID: s.PluginID,
		logf:     logf,
		cmd:      pre.Cmd,
		conn:     pre.Conn,
		runDir:   runDir,
		pipes:    []*os.File{outR, errR},
		done:     make(chan struct{}),
	}
	ctx, cancel := context.WithTimeout(context.Background(), execStatusTimeout)
	err = pre.ExecStatus(ctx)
	cancel()
	if err != nil {
		p.abortStart()
		return fail(fmt.Errorf("plugin %s: %w", s.PluginID, err))
	}
	p.pumps.Add(2)
	go p.pump(outR)
	go p.pump(errR)
	go p.wait()
	return p, nil
}

// abortStart kills and reaps a launcher that did not reach exec. The pumps never started, so the
// output read ends are closed here.
func (p *Process) abortStart() {
	_ = p.signal(syscall.SIGKILL)
	p.mu.Lock()
	p.reaped = true
	_ = p.cmd.Wait()
	p.mu.Unlock()
	_ = p.conn.Close()
	closeFiles(p.pipes...)
}

// Conn is the bridge's end of the plugin's fd 3 socket.
func (p *Process) Conn() net.Conn { return p.conn }

// Kill sends SIGKILL to the process group at once. It is idempotent and does not wait for exit.
func (p *Process) Kill() error { return p.signal(syscall.SIGKILL) }

// Terminate sends SIGTERM to the group, SIGKILL after grace, and returns after the process is done.
func (p *Process) Terminate(grace time.Duration) {
	_ = p.signal(syscall.SIGTERM)
	timer := time.NewTimer(grace)
	defer timer.Stop()
	select {
	case <-p.done:
		return
	case <-timer.C:
	}
	_ = p.Kill()
	<-p.done
}

// Done is closed after the leader exited, the group was killed, the output was drained and the
// run dir was removed.
func (p *Process) Done() <-chan struct{} { return p.done }

// Wait returns the leader's exit status; it is valid after Done is closed.
func (p *Process) Wait() error { return p.waitErr }

// signal sends sig to the process group. When the leader's exit could not be observed, it signals
// only the leader handle, because the numeric group id is then not known to be owned.
func (p *Process) signal(sig syscall.Signal) error {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.reaped {
		return nil
	}
	if p.leaderOnly {
		err := p.cmd.Process.Signal(sig)
		if errors.Is(err, os.ErrProcessDone) {
			return nil
		}
		return err
	}
	err := syscall.Kill(-p.cmd.Process.Pid, sig)
	if errors.Is(err, syscall.ESRCH) {
		return nil
	}
	return err
}

// wait owns the process lifecycle:
//  1. observe the leader's exit without reaping it, so its pid still names the group;
//  2. SIGKILL the group, ending descendants that stayed in it (and their pipes);
//  3. reap the leader under mu, setting reaped in the same critical section;
//  4. drain the output for at most drainTimeout, then unblock the pumps;
//  5. remove the run dir and close done.
//
// The leader's exit does not depend on the pipes reaching EOF. If step 1 fails, the group is not
// signalled: the leader is reaped by cmd.Wait and only the leader handle is used for signals.
func (p *Process) wait() {
	if err := awaitExit(p.cmd.Process.Pid); err != nil {
		p.logf("plugin %s: local: observe leader exit: %v; group cleanup skipped", p.pluginID, err)
		p.mu.Lock()
		p.leaderOnly = true
		p.mu.Unlock()
		p.waitErr = p.cmd.Wait()
		p.mu.Lock()
		p.reaped = true
		p.mu.Unlock()
	} else {
		_ = p.signal(syscall.SIGKILL)
		p.mu.Lock()
		p.reaped = true
		p.waitErr = p.cmd.Wait()
		p.mu.Unlock()
	}

	p.drain()
	if n := p.limiter.flush(); n > 0 {
		p.logf("plugin %s: %d log lines dropped", p.pluginID, n)
	}
	if err := removeTree(p.runDir); err != nil {
		p.logf("plugin %s: remove run dir: %v", p.pluginID, err)
	}
	close(p.done)
}

// awaitExit blocks until the child with pid exits, without reaping it.
func awaitExit(pid int) error {
	for {
		var info unix.Siginfo
		err := unix.Waitid(unix.P_PID, pid, &info, unix.WEXITED|unix.WNOWAIT, nil)
		if !errors.Is(err, unix.EINTR) {
			return err
		}
	}
}

// drain waits for the pumps to reach EOF. After drainTimeout it sets an expired read deadline, so
// a pipe still held by a descendant cannot stall done.
func (p *Process) drain() {
	drained := make(chan struct{})
	go func() {
		p.pumps.Wait()
		close(drained)
	}()
	timer := time.NewTimer(drainTimeout)
	defer timer.Stop()
	select {
	case <-drained:
		return
	case <-timer.C:
	}
	for _, r := range p.pipes {
		_ = r.SetReadDeadline(time.Now())
	}
	<-drained
}

// pump forwards one output stream line by line. Lines longer than maxLogLine keep their first
// maxLogLine bytes; the rest up to the newline is discarded without being buffered.
func (p *Process) pump(r *os.File) {
	defer p.pumps.Done()
	defer r.Close()
	br := bufio.NewReaderSize(r, pumpBufferSize)
	var line []byte
	have := false
	for {
		chunk, err := br.ReadSlice('\n')
		if len(chunk) > 0 {
			have = true
		}
		if room := maxLogLine - len(line); room > 0 {
			line = append(line, chunk[:min(room, len(chunk))]...)
		}
		if errors.Is(err, bufio.ErrBufferFull) {
			continue
		}
		if err != nil && !have {
			return
		}
		p.emit(line)
		line = line[:0]
		have = false
		if err != nil {
			return
		}
	}
}

// emit logs one line, subject to the rate limit. Lines the limiter drops are only counted.
func (p *Process) emit(raw []byte) {
	ok, report := p.limiter.admit(time.Now())
	if report > 0 {
		p.logf("plugin %s: %d log lines dropped", p.pluginID, report)
	}
	if ok {
		p.logf("plugin %s: %s", p.pluginID, cleanLogLine(raw))
	}
}

// lineLimiter admits up to maxLogLinesPerSecond lines per one-second window and counts the rest.
type lineLimiter struct {
	mu      sync.Mutex
	start   time.Time
	count   int
	dropped int
}

// admit reports whether a line at now may be logged. report is the number of lines the window
// that just ended dropped; it is reported once, when the next window starts.
func (l *lineLimiter) admit(now time.Time) (ok bool, report int) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.start.IsZero() || now.Sub(l.start) >= time.Second {
		report = l.dropped
		l.dropped = 0
		l.start = now
		l.count = 0
	}
	if l.count < maxLogLinesPerSecond {
		l.count++
		return true, report
	}
	l.dropped++
	return false, report
}

// flush returns the lines dropped since the last report and resets the count.
func (l *lineLimiter) flush() int {
	l.mu.Lock()
	defer l.mu.Unlock()
	n := l.dropped
	l.dropped = 0
	return n
}

// cleanLogLine keeps printable text and tab. It drops control characters, line and paragraph
// separators (Zl, Zp) and format characters (Cf, such as bidi controls and the BOM). Invalid UTF-8
// becomes U+FFFD. The result is cut to maxLogLine bytes after cleaning, since U+FFFD is longer
// than one input byte, and the cut never splits a rune.
func cleanLogLine(b []byte) string {
	var out strings.Builder
	out.Grow(min(len(b), maxLogLine))
	for _, r := range string(b) { // invalid bytes decode to utf8.RuneError (U+FFFD)
		if !keepLogRune(r) {
			continue
		}
		if out.Len()+utf8.RuneLen(r) > maxLogLine {
			break
		}
		out.WriteRune(r)
	}
	return out.String()
}

// keepLogRune reports whether r may appear in a plugin log line.
func keepLogRune(r rune) bool {
	if r == '\t' {
		return true
	}
	return !unicode.IsControl(r) && !unicode.In(r, unicode.Zl, unicode.Zp, unicode.Cf)
}

func closeFiles(files ...*os.File) {
	for _, f := range files {
		_ = f.Close()
	}
}
