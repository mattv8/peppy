//go:build linux

package host

import (
	"bufio"
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/mattv8/peppy/services/connector/bridge/plugin/launch"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/pkg"
)

// The test binary is both the launcher (argv[1] == "plugin-launch") and the plugin: the launcher
// execs a copy named helper-<mode>, whose behaviour comes from its name.
func TestMain(m *testing.M) {
	if len(os.Args) > 1 && os.Args[1] == "plugin-launch" {
		if err := launch.Main(os.Args[2:]); err != nil {
			fmt.Fprintln(os.Stderr, err)
		}
		os.Exit(2)
	}
	if name := filepath.Base(os.Args[0]); strings.HasPrefix(name, "helper-") {
		procHelper(strings.TrimPrefix(name, "helper-"))
	}
	os.Exit(m.Run())
}

func procHelper(mode string) {
	switch mode {
	case "echo":
		conn := os.NewFile(3, "conn")
		_, _ = conn.Write([]byte("ok\n"))
		_, _ = io.Copy(io.Discard, conn)
	case "noisy":
		procNoisy()
	case "sleep":
		time.Sleep(time.Hour)
	case "stubborn":
		signal.Ignore(syscall.SIGTERM)
		conn := os.NewFile(3, "conn")
		_, _ = conn.Write([]byte("ready\n"))
		time.Sleep(time.Hour)
		runtime.KeepAlive(conn)
	case "crash":
		os.Exit(3)
	case "forker":
		procForker(false)
	case "forker-probe":
		procForker(true)
	case "probe":
		procProbe()
	default:
		os.Exit(4)
	}
	os.Exit(0)
}

// procForker starts a descendant that inherits stdout, reports its pid on fd 3 and exits with
// status 5. The descendant is helper-sleep, or with probe helper-probe, which holds the pipes. The
// forker waits for the probe's readiness byte, so the group kill cannot pre-empt its report.
func procForker(probe bool) {
	syscall.CloseOnExec(3)
	child := exec.Command("/proc/self/exe")
	child.Args = []string{"helper-sleep"}
	child.Stdout = os.Stdout
	child.Stderr = os.Stderr
	var ready, signalReady *os.File
	if probe {
		r, w, err := os.Pipe()
		if err != nil {
			os.Exit(6)
		}
		ready, signalReady = r, w
		child.Args = []string{"helper-probe", strconv.Itoa(os.Getpid())}
		child.ExtraFiles = []*os.File{w}
	}
	if err := child.Start(); err != nil {
		os.Exit(6)
	}
	if probe {
		// os.Exit skips defers, so the parent's copy of the write end is closed explicitly.
		_ = signalReady.Close()
		var b [1]byte
		_, _ = io.ReadFull(ready, b[:])
	}
	conn := os.NewFile(3, "conn")
	_, _ = fmt.Fprintf(conn, "%d\n", child.Process.Pid)
	os.Exit(5)
}

// procProbe reports whether setsid and setpgid are denied and whether it stays in the leader's
// group. It then signals readiness on fd 3 and holds the pipes.
func procProbe() {
	leader, _ := strconv.Atoi(os.Args[1])
	_, sidErr := syscall.Setsid()
	pgErr := syscall.Setpgid(0, 0)
	pgid, _ := syscall.Getpgid(0)
	fmt.Printf("probe setsid=%v setpgid=%v in-group=%t\n", sidErr, pgErr, pgid == leader)
	conn := os.NewFile(3, "ready")
	_, _ = conn.Write([]byte("r"))
	time.Sleep(time.Hour)
	runtime.KeepAlive(conn)
}

// procNoisy writes an escape-laden line, a 5 KiB line, then 500 short lines, all on stdout.
func procNoisy() {
	fmt.Print("esc \x1b[31mred\x1b[0m\x07bell\x00\tend\n")
	fmt.Println(strings.Repeat("x", 5<<10))
	for i := range 500 {
		fmt.Printf("line %d\n", i)
	}
}

func discardLog(string, ...any) {}

// procSpec copies the test binary into a fresh read-only run dir as helper-<mode>.
func procSpec(t *testing.T, mode string) ProcessSpec {
	t.Helper()
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	image, err := os.ReadFile(self)
	if err != nil {
		t.Fatal(err)
	}
	sum := sha256.Sum256(image)
	runDir := filepath.Join(t.TempDir(), "run")
	if err := os.Mkdir(runDir, 0o700); err != nil {
		t.Fatal(err)
	}
	program := filepath.Join(runDir, "helper-"+mode)
	if err := os.WriteFile(program, image, 0o500); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(runDir, 0o500); err != nil {
		t.Fatal(err)
	}
	base := t.TempDir()
	return ProcessSpec{
		PluginID:    "test-" + mode,
		Executable:  self,
		Program:     pkg.Extracted{Dir: runDir, Program: program, SHA256: hex.EncodeToString(sum[:])},
		AccountsDir: filepath.Join(base, "accounts"),
		TmpDir:      filepath.Join(base, "tmp"),
		Logf:        discardLog,
	}
}

// startProc starts the process and, at cleanup, closes its conn, kills it and waits for it.
func startProc(t *testing.T, spec ProcessSpec) *Process {
	t.Helper()
	p, err := StartProcess(spec)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_ = p.Conn().Close()
		_ = p.Kill()
		select {
		case <-p.Done():
		case <-time.After(5 * time.Second):
		}
	})
	return p
}

func waitDone(t *testing.T, p *Process, within time.Duration) {
	t.Helper()
	select {
	case <-p.Done():
	case <-time.After(within):
		t.Fatalf("process did not exit within %v", within)
	}
}

// exitSignal returns the signal that ended the process, failing when it was not signalled.
func exitSignal(t *testing.T, err error) syscall.Signal {
	t.Helper()
	var exit *exec.ExitError
	if !errors.As(err, &exit) {
		t.Fatalf("want an exit error, got %v", err)
	}
	status, ok := exit.Sys().(syscall.WaitStatus)
	if !ok || !status.Signaled() {
		t.Fatalf("process was not ended by a signal: %v", err)
	}
	return status.Signal()
}

func TestProcessEcho(t *testing.T) {
	p := startProc(t, procSpec(t, "echo"))
	if err := p.Conn().SetReadDeadline(time.Now().Add(5 * time.Second)); err != nil {
		t.Fatal(err)
	}
	buf := make([]byte, 3)
	if _, err := io.ReadFull(p.Conn(), buf); err != nil || string(buf) != "ok\n" {
		t.Fatalf("echo: %q %v", buf, err)
	}
	if err := p.Conn().Close(); err != nil {
		t.Fatal(err)
	}
	waitDone(t, p, 5*time.Second)
	if err := p.Wait(); err != nil {
		t.Fatalf("exit: %v", err)
	}
}

func TestProcessLogsAreBounded(t *testing.T) {
	spec := procSpec(t, "noisy")
	var mu sync.Mutex
	var msgs []string
	spec.Logf = func(format string, args ...any) {
		mu.Lock()
		defer mu.Unlock()
		msgs = append(msgs, fmt.Sprintf(format, args...))
	}
	start := time.Now()
	p := startProc(t, spec)
	waitDone(t, p, 10*time.Second)
	elapsed := time.Since(start)

	mu.Lock()
	defer mu.Unlock()
	prefix := "plugin " + spec.PluginID + ": "
	var lines []string
	dropped := 0
	for _, m := range msgs {
		if !strings.HasPrefix(m, prefix) {
			t.Fatalf("unexpected log %q", m)
		}
		text := strings.TrimPrefix(m, prefix)
		var n int
		if _, err := fmt.Sscanf(text, "%d log lines dropped", &n); err == nil {
			dropped += n
			continue
		}
		lines = append(lines, text)
	}

	const total = 502 // the escape line, the 5 KiB line and 500 short lines
	windows := int(elapsed/time.Second) + 1
	if len(lines) > 100*windows {
		t.Fatalf("logged %d lines in %v, want at most %d", len(lines), elapsed, 100*windows)
	}
	if len(lines)+dropped != total {
		t.Fatalf("logged %d and reported %d dropped, want %d in total", len(lines), dropped, total)
	}
	if len(lines) == 0 || lines[0] != "esc [31mred[0mbell\tend" {
		t.Fatalf("escape line: %q", lines)
	}
	var long string
	for _, l := range lines {
		if strings.HasPrefix(l, "xxxx") {
			long = l
		}
	}
	if len(long) != maxLogLine || strings.Trim(long, "x") != "" {
		t.Fatalf("long line has %d bytes, want %d x's", len(long), maxLogLine)
	}
	for _, l := range lines {
		for _, r := range l {
			if r != '\t' && unicode.IsControl(r) {
				t.Fatalf("control character %U in %q", r, l)
			}
		}
	}
}

func TestProcessTerminateEndsSleeper(t *testing.T) {
	p := startProc(t, procSpec(t, "sleep"))
	start := time.Now()
	p.Terminate(2 * time.Second)
	elapsed := time.Since(start)
	select {
	case <-p.Done():
	default:
		t.Fatal("Terminate returned before Done")
	}
	if elapsed > time.Second {
		t.Fatalf("Terminate took %v", elapsed)
	}
	if sig := exitSignal(t, p.Wait()); sig != syscall.SIGTERM {
		t.Fatalf("signal %v, want SIGTERM", sig)
	}
}

func TestProcessTerminateKillsAfterGrace(t *testing.T) {
	p := startProc(t, procSpec(t, "stubborn"))
	if err := p.Conn().SetReadDeadline(time.Now().Add(5 * time.Second)); err != nil {
		t.Fatal(err)
	}
	ready := make([]byte, 6)
	if _, err := io.ReadFull(p.Conn(), ready); err != nil || string(ready) != "ready\n" {
		t.Fatalf("ready: %q %v", ready, err)
	}
	const grace = 300 * time.Millisecond
	start := time.Now()
	p.Terminate(grace)
	elapsed := time.Since(start)
	if elapsed < grace || elapsed > 5*time.Second {
		t.Fatalf("Terminate took %v, want at least %v", elapsed, grace)
	}
	if sig := exitSignal(t, p.Wait()); sig != syscall.SIGKILL {
		t.Fatalf("signal %v, want SIGKILL", sig)
	}
}

func TestProcessKill(t *testing.T) {
	p := startProc(t, procSpec(t, "sleep"))
	start := time.Now()
	if err := p.Kill(); err != nil {
		t.Fatal(err)
	}
	if elapsed := time.Since(start); elapsed > time.Second {
		t.Fatalf("Kill took %v", elapsed)
	}
	waitDone(t, p, 5*time.Second)
	if sig := exitSignal(t, p.Wait()); sig != syscall.SIGKILL {
		t.Fatalf("signal %v, want SIGKILL", sig)
	}
	if err := p.Kill(); err != nil {
		t.Fatalf("Kill after exit: %v", err)
	}
}

func TestProcessRemovesRunDir(t *testing.T) {
	spec := procSpec(t, "sleep")
	p := startProc(t, spec)
	if err := p.Kill(); err != nil {
		t.Fatal(err)
	}
	waitDone(t, p, 5*time.Second)
	if _, err := os.Stat(spec.Program.Dir); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("run dir still present after exit: %v", err)
	}
}

func TestProcessReportsExitStatus(t *testing.T) {
	p := startProc(t, procSpec(t, "crash"))
	waitDone(t, p, 5*time.Second)
	var exit *exec.ExitError
	if !errors.As(p.Wait(), &exit) || exit.ExitCode() != 3 {
		t.Fatalf("Wait = %v, want exit status 3", p.Wait())
	}
}

// readPid reads the descendant's pid that the forker reports on fd 3.
func readPid(t *testing.T, p *Process) int {
	t.Helper()
	if err := p.Conn().SetReadDeadline(time.Now().Add(5 * time.Second)); err != nil {
		t.Fatal(err)
	}
	line, err := bufio.NewReader(p.Conn()).ReadString('\n')
	if err != nil {
		t.Fatalf("pid: %v", err)
	}
	pid, err := strconv.Atoi(strings.TrimSpace(line))
	if err != nil || pid <= 0 {
		t.Fatalf("pid %q: %v", line, err)
	}
	return pid
}

// procGone reports whether pid has exited: its /proc entry is gone or it is an unreaped zombie.
func procGone(pid int) bool {
	b, err := os.ReadFile(fmt.Sprintf("/proc/%d/stat", pid))
	if err != nil {
		return true
	}
	fields := strings.Fields(string(b[bytes.LastIndexByte(b, ')')+1:]))
	return len(fields) > 0 && fields[0] == "Z"
}

func TestProcessDescendantDiesWithLeader(t *testing.T) {
	p := startProc(t, procSpec(t, "forker"))
	pid := readPid(t, p)
	waitDone(t, p, 3*time.Second)
	var exit *exec.ExitError
	if !errors.As(p.Wait(), &exit) || exit.ExitCode() != 5 {
		t.Fatalf("Wait = %v, want the leader's exit status 5", p.Wait())
	}
	deadline := time.Now().Add(2 * time.Second)
	for !procGone(pid) {
		if time.Now().After(deadline) {
			t.Fatalf("descendant %d still running after the group was killed", pid)
		}
		time.Sleep(10 * time.Millisecond)
	}
}

// A descendant holds the pipes and cannot leave the group: setsid and setpgid are denied, so the
// group kill reaches it, and Done closes promptly without relying on the drain bound.
func TestProcessDescendantStaysInGroup(t *testing.T) {
	spec := procSpec(t, "forker-probe")
	var mu sync.Mutex
	var msgs []string
	spec.Logf = func(format string, args ...any) {
		mu.Lock()
		defer mu.Unlock()
		msgs = append(msgs, fmt.Sprintf(format, args...))
	}
	p := startProc(t, spec)
	pid := readPid(t, p)
	waitDone(t, p, drainTimeout)
	deadline := time.Now().Add(2 * time.Second)
	for !procGone(pid) {
		if time.Now().After(deadline) {
			t.Fatalf("descendant %d survived the group kill", pid)
		}
		time.Sleep(10 * time.Millisecond)
	}
	mu.Lock()
	probed := false
	for _, m := range msgs {
		if m == "plugin "+spec.PluginID+": probe setsid=operation not permitted setpgid=operation not permitted in-group=true" {
			probed = true
		}
	}
	mu.Unlock()
	if !probed {
		t.Fatalf("probe did not report denied setsid/setpgid and group membership: %q", msgs)
	}
	var exit *exec.ExitError
	if !errors.As(p.Wait(), &exit) || exit.ExitCode() != 5 {
		t.Fatalf("Wait = %v, want the leader's exit status 5", p.Wait())
	}
}

// childPIDs lists the processes whose parent is ppid.
func childPIDs(t *testing.T, ppid int) []int {
	t.Helper()
	paths, err := filepath.Glob("/proc/[0-9]*/stat")
	if err != nil {
		t.Fatal(err)
	}
	var out []int
	for _, path := range paths {
		b, err := os.ReadFile(path)
		if err != nil {
			continue
		}
		fields := strings.Fields(string(b[bytes.LastIndexByte(b, ')')+1:]))
		if len(fields) > 1 && fields[1] == strconv.Itoa(ppid) {
			pid, _ := strconv.Atoi(strings.Fields(string(b))[0])
			out = append(out, pid)
		}
	}
	return out
}

// A launcher that reports a setup error (here a wrong program hash) must leave nothing behind:
// the error wraps launch.ErrLaunchSetup, the run dir is gone and no child process remains.
func TestProcessLaunchSetupFailure(t *testing.T) {
	spec := procSpec(t, "echo")
	spec.Program.SHA256 = strings.Repeat("0", 64)
	p, err := StartProcess(spec)
	if err == nil {
		_ = p.Kill()
		t.Fatal("start with a wrong program hash succeeded")
	}
	if !errors.Is(err, launch.ErrLaunchSetup) {
		t.Fatalf("error %v does not wrap launch.ErrLaunchSetup", err)
	}
	if _, err := os.Stat(spec.Program.Dir); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("run dir kept after a setup failure: %v", err)
	}
	if kids := childPIDs(t, os.Getpid()); len(kids) != 0 {
		t.Fatalf("child processes left behind: %v", kids)
	}
}

func TestCleanLogLine(t *testing.T) {
	cases := []struct {
		name, in, want string
	}{
		{"tab kept", "a\tb", "a\tb"},
		{"control stripped", "a\x1b[31m\x07\x00b", "a[31mb"},
		{"line separator U+2028", "a\u2028b", "ab"},
		{"paragraph separator U+2029", "a\u2029b", "ab"},
		{"left-to-right mark U+200E", "a\u200eb", "ab"},
		{"right-to-left mark U+200F", "a\u200fb", "ab"},
		{"bidi embedding U+202A..U+202E", "a\u202a\u202b\u202c\u202d\u202eb", "ab"},
		{"bidi isolate U+2066..U+2069", "a\u2066\u2067\u2068\u2069b", "ab"},
		{"byte order mark U+FEFF", "\ufeffa", "a"},
		{"invalid UTF-8 becomes U+FFFD", "a\xffb", "a\uFFFDb"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			if got := cleanLogLine([]byte(c.in)); got != c.want {
				t.Fatalf("cleanLogLine(%q) = %q, want %q", c.in, got, c.want)
			}
		})
	}
}

func TestCleanLogLineCapsAfterReplacement(t *testing.T) {
	// Each 0xff byte becomes U+FFFD, three bytes, so the cap must apply to the cleaned text.
	got := cleanLogLine([]byte(strings.Repeat("\xff", maxLogLine)))
	if len(got) > maxLogLine || !utf8.ValidString(got) {
		t.Fatalf("cleaned length %d, valid %v; want at most %d valid bytes", len(got), utf8.ValidString(got), maxLogLine)
	}
}

func TestProcessStartFailure(t *testing.T) {
	spec := procSpec(t, "echo")
	spec.Executable = filepath.Join(t.TempDir(), "missing-bridge")
	before := runtime.NumGoroutine()
	p, err := StartProcess(spec)
	if err == nil {
		_ = p.Kill()
		t.Fatal("start with a missing executable succeeded")
	}
	if n := runtime.NumGoroutine(); n > before+2 {
		t.Fatalf("goroutines: %d before, %d after a failed start", before, n)
	}
	if _, err := os.Stat(spec.Program.Dir); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("run dir kept after a failed start: %v", err)
	}
}
