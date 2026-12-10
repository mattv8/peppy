//go:build linux

package launch

import (
	"bytes"
	"context"
	"crypto/sha256"
	"database/sql"
	"debug/elf"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"

	_ "github.com/mutecomm/go-sqlcipher/v4"
	"golang.org/x/sys/unix"
	"io"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"
)

func TestPrepareRejectsInvalid(t *testing.T) {
	_, err := Prepare(Spec{Executable: "/bridge", Program: "/run/plugin", SHA256: strings.Repeat("0", 64), RunDir: "/other", AccountsDir: "/accounts", TmpDir: "/tmp"})
	if err == nil {
		t.Fatal("program outside run directory accepted")
	}
}

func TestSealedProgram(t *testing.T) {
	original := []byte("verified program")
	sum := sha256.Sum256(original)
	path := filepath.Join(t.TempDir(), "program")
	if err := os.WriteFile(path, original, 0600); err != nil {
		t.Fatal(err)
	}
	source, err := os.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	defer source.Close()
	snapshot, err := sealedProgram(source, hex.EncodeToString(sum[:]))
	if err != nil {
		t.Fatal(err)
	}
	defer snapshot.Close()
	seals, err := unix.FcntlInt(snapshot.Fd(), unix.F_GET_SEALS, 0)
	if err != nil {
		t.Fatal(err)
	}
	const required = unix.F_SEAL_SHRINK | unix.F_SEAL_GROW | unix.F_SEAL_WRITE | unix.F_SEAL_SEAL
	if seals&required != required {
		t.Fatalf("missing seals: %#x", seals)
	}
	if _, err := snapshot.WriteAt([]byte("x"), 0); !errors.Is(err, unix.EPERM) {
		t.Errorf("write: got %v, want EPERM", err)
	}
	if err := snapshot.Truncate(0); !errors.Is(err, unix.EPERM) {
		t.Errorf("truncate: got %v, want EPERM", err)
	}
	if err := os.WriteFile(path, []byte("changed"), 0600); err != nil {
		t.Fatal(err)
	}
	got := make([]byte, len(original))
	if _, err := snapshot.ReadAt(got, 0); err != nil || !bytes.Equal(got, original) {
		t.Fatalf("snapshot changed: %q, %v", got, err)
	}
	if _, err := source.Seek(0, io.SeekStart); err != nil {
		t.Fatal(err)
	}
	if snapshot, err := sealedProgram(source, hex.EncodeToString(sum[:])); err == nil {
		snapshot.Close()
		t.Fatal("hash mismatch accepted")
	}
	if err := source.Close(); err != nil {
		t.Fatal(err)
	}
	large, err := os.Create(filepath.Join(t.TempDir(), "large"))
	if err != nil {
		t.Fatal(err)
	}
	defer large.Close()
	if err := large.Truncate(160*1024*1024 + 1); err != nil {
		t.Fatal(err)
	}
	if snapshot, err := sealedProgram(large, hex.EncodeToString(sum[:])); err == nil {
		snapshot.Close()
		t.Fatal("oversize input accepted")
	}
}

func TestPrepareArgumentsAndSocket(t *testing.T) {
	dir := t.TempDir()
	s := Spec{Executable: "/bridge", Program: filepath.Join(dir, "plugin"), SHA256: strings.Repeat("a", 64), RunDir: dir, AccountsDir: filepath.Join(dir, "accounts"), TmpDir: filepath.Join(dir, "tmp")}
	p, err := Prepare(s)
	if err != nil {
		t.Fatal(err)
	}
	defer p.Abort()
	want := []string{s.Executable, "plugin-launch", "--program", s.Program, "--sha256", s.SHA256, "--run-dir", s.RunDir, "--accounts-dir", s.AccountsDir, "--tmp-dir", s.TmpDir}
	if !reflect.DeepEqual(p.Cmd.Args, want) || len(p.Cmd.ExtraFiles) != 2 || !p.Cmd.SysProcAttr.Setsid || p.Cmd.Stdin != nil || p.Cmd.Env == nil || len(p.Cmd.Env) != 0 {
		t.Fatalf("unexpected command: %+v", p.Cmd)
	}
	if _, err := p.Cmd.ExtraFiles[0].Write([]byte("ping")); err != nil {
		t.Fatal(err)
	}
	buf := make([]byte, 4)
	if _, err := io.ReadFull(p.Conn, buf); err != nil || string(buf) != "ping" {
		t.Fatalf("socket: %q %v", buf, err)
	}
}

func TestExecStatusCancellation(t *testing.T) {
	dir := t.TempDir()
	p, err := Prepare(Spec{Executable: "/bridge", Program: filepath.Join(dir, "plugin"), SHA256: strings.Repeat("a", 64), RunDir: dir, AccountsDir: dir, TmpDir: dir})
	if err != nil {
		t.Fatal(err)
	}
	defer p.Abort()
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Millisecond)
	defer cancel()
	if err := p.ExecStatus(ctx); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("status: %v", err)
	}
}

func TestExecStatusProtocol(t *testing.T) {
	for _, tc := range []struct {
		name, record string
		want         error
	}{
		{"killed before marker", "", ErrLaunchSetup},
		{"executed", "EXEC\n", nil},
		{"setup failure", "SETUP:forced", ErrLaunchSetup},
		{"exec failure", "EXEC\nSETUP:forced", ErrLaunchSetup},
		{"format failure", "EXEC\nFORMAT:invalid executable format", ErrProgramFormat},
		{"format without marker", "FORMAT:invalid executable format", ErrProgramFormat},
		{"invalid record", "garbage", ErrLaunchSetup},
	} {
		t.Run(tc.name, func(t *testing.T) {
			read, write, err := os.Pipe()
			if err != nil {
				t.Fatal(err)
			}
			if _, err := write.WriteString(tc.record); err != nil {
				t.Fatal(err)
			}
			if err := write.Close(); err != nil {
				t.Fatal(err)
			}
			p := &Prepared{statusRead: read}
			err = p.ExecStatus(context.Background())
			if !errors.Is(err, tc.want) || (tc.want == ErrProgramFormat && errors.Is(err, ErrLaunchSetup)) {
				t.Fatalf("status %q: %v", tc.record, err)
			}
		})
	}
}

func TestLauncherProgramFormat(t *testing.T) {
	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	binary, err := os.ReadFile(executable)
	if err != nil {
		t.Fatal(err)
	}
	header := append([]byte(nil), binary[:64]...)
	header[56], header[57] = 0, 0 // ELF64 e_phnum = 0.
	for _, tc := range []struct {
		name    string
		content []byte
	}{
		{"elf without program headers", header},
		{"script without interpreter", []byte("echo not an executable\n")},
	} {
		t.Run(tc.name, func(t *testing.T) {
			dir := t.TempDir()
			program := filepath.Join(dir, "program")
			if err := os.WriteFile(program, tc.content, 0700); err != nil {
				t.Fatal(err)
			}
			hash := sha256.Sum256(tc.content)
			p, err := Prepare(Spec{Executable: executable, Program: program, SHA256: hex.EncodeToString(hash[:]), RunDir: dir, AccountsDir: dir, TmpDir: dir})
			if err != nil {
				t.Fatal(err)
			}
			defer p.Abort()
			if err := p.Cmd.Start(); err != nil {
				t.Fatal(err)
			}
			if err := p.AfterStart(); err != nil {
				t.Fatal(err)
			}
			err = p.ExecStatus(context.Background())
			_ = p.Cmd.Wait()
			if !errors.Is(err, ErrProgramFormat) || errors.Is(err, ErrLaunchSetup) {
				t.Fatalf("expected program format error, got %v", err)
			}
		})
	}
}

func TestLauncherKilledBeforeMarker(t *testing.T) {
	dir := t.TempDir()
	p, err := Prepare(Spec{Executable: "/bin/sleep", Program: filepath.Join(dir, "plugin"), SHA256: strings.Repeat("a", 64), RunDir: dir, AccountsDir: dir, TmpDir: dir})
	if err != nil {
		t.Fatal(err)
	}
	defer p.Abort()
	p.Cmd.Args = []string{"/bin/sleep", "60"}
	if err := p.Cmd.Start(); err != nil {
		t.Fatal(err)
	}
	if err := p.AfterStart(); err != nil {
		t.Fatal(err)
	}
	if err := p.Cmd.Process.Kill(); err != nil {
		t.Fatal(err)
	}
	_ = p.Cmd.Wait()
	if err := p.ExecStatus(context.Background()); !errors.Is(err, ErrLaunchSetup) {
		t.Fatalf("killed launcher: %v", err)
	}
}

type helperResult struct {
	Env            []string
	Executable     string
	Core           uint64
	NoNewPrivs     int
	Writable       bool
	Denied         bool
	SQL            string
	PGID           int
	Seccomp        string
	StatusFDOpen   bool
	StatusFDTarget string
	OomScore       string
	UID            int
}

func TestMain(m *testing.M) {
	if os.Getenv("TEST_NO_FENCE") == "1" {
		probeFence = func() FenceStatus { return FenceStatus{Reason: "forced unavailable"} }
		if err := Main(os.Args[2:]); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(2)
		}
		os.Exit(0)
	}
	if len(os.Args) > 1 && os.Args[1] == "plugin-launch" {
		if err := Main(os.Args[2:]); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(2)
		}
		os.Exit(0)
	}
	if os.Getenv("PEPPY_PLUGIN_API") == "1" {
		pluginHelper()
		os.Exit(0)
	}
	os.Exit(m.Run())
}

func pluginHelper() {
	tmp := os.Getenv("TMPDIR")
	base := filepath.Dir(tmp)
	accounts := filepath.Join(base, "accounts")
	var limit unix.Rlimit
	_ = unix.Getrlimit(unix.RLIMIT_CORE, &limit)
	nnp, err := unix.PrctlRetInt(unix.PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0)
	if err != nil {
		panic(err)
	}
	pgid, err := unix.Getpgid(0)
	if err != nil {
		panic(err)
	}
	result := helperResult{Env: os.Environ(), Core: limit.Cur, NoNewPrivs: nnp, Writable: true, Denied: true, PGID: pgid}
	_, _, cloneErr := unix.RawSyscall(unix.SYS_CLONE, unix.CLONE_PARENT, 0, 0)
	if cloneErr != unix.EPERM {
		result.Seccomp += fmt.Sprintf("clone parent: %v; ", cloneErr)
	}
	_, _, clone3Err := unix.RawSyscall(unix.SYS_CLONE3, 0, 0, 0)
	if clone3Err != unix.ENOSYS {
		result.Seccomp += fmt.Sprintf("clone3: %v; ", clone3Err)
	}
	if out, err := exec.Command(filepath.Join(filepath.Dir(os.Args[0]), "child")).CombinedOutput(); err != nil {
		result.Seccomp += fmt.Sprintf("child process: %v: %s; ", err, out)
	}
	result.UID = os.Geteuid()
	oom, _ := os.ReadFile("/proc/self/oom_score_adj")
	result.OomScore = strings.TrimSpace(string(oom))
	_, fdErr := unix.FcntlInt(4, unix.F_GETFD, 0)
	result.StatusFDOpen = fdErr == nil
	result.StatusFDTarget, _ = os.Readlink("/proc/self/fd/4")
	result.Executable, _ = os.Readlink("/proc/self/exe")
	for _, dir := range []string{accounts, tmp} {
		path := filepath.Join(dir, "probe")
		e := os.WriteFile(path, []byte("hello"), 0600)
		if e == nil {
			var file *os.File
			file, e = os.OpenFile(path, os.O_WRONLY, 0)
			if e == nil {
				e = file.Truncate(1)
				file.Close()
			}
		}
		if e == nil {
			e = os.Remove(path)
		}
		if e != nil {
			result.Writable = false
		}
	}
	path := filepath.Join(tmp, "seccomp")
	fh, e := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0600)
	if e == nil {
		checks := []struct {
			name          string
			err, expected error
		}{
			{"chmod", unix.Chmod(path, 0600), unix.EPERM},
			{"fchmod", unix.Fchmod(int(fh.Fd()), 0600), nil},
			{"truncate", unix.Truncate(path, 0), unix.EPERM},
			{"ftruncate", unix.Ftruncate(int(fh.Fd()), 0), nil},
			{"kill parent", unix.Kill(os.Getppid(), 0), unix.EPERM},
			{"kill self", unix.Kill(os.Getpid(), 0), nil},
			{"kill implicit group", unix.Kill(0, 0), unix.EPERM},
			{"kill own group", unix.Kill(-os.Getpid(), 0), nil},
			{"setpgid", unix.Setpgid(0, os.Getppid()), unix.EPERM},
			{"setsid", func() error { _, err := unix.Setsid(); return err }(), unix.EPERM},
			{"ptrace", unix.PtraceAttach(os.Getppid()), unix.EPERM},
			{"prlimit parent", unix.Prlimit(os.Getppid(), unix.RLIMIT_NOFILE, nil, &unix.Rlimit{}), unix.EPERM},
			{"prlimit self", unix.Prlimit(0, unix.RLIMIT_NOFILE, nil, &unix.Rlimit{}), nil},
			{"fcntl owner", func() error { _, err := unix.FcntlInt(fh.Fd(), unix.F_SETOWN, os.Getppid()); return err }(), unix.EPERM},
			{"fcntl setfl", func() error { _, err := unix.FcntlInt(fh.Fd(), unix.F_SETFL, 0); return err }(), nil},
			{"ioctl owner", unix.IoctlSetInt(int(fh.Fd()), 0x8901, os.Getppid()), unix.EPERM},
		}
		for _, c := range checks {
			if !errors.Is(c.err, c.expected) {
				result.Seccomp += fmt.Sprintf("%s: %v; ", c.name, c.err)
			}
		}
		fh.Close()
	} else {
		result.Seccomp = e.Error()
	}
	var wg sync.WaitGroup
	deadline := time.Now().Add(time.Second)
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for time.Now().Before(deadline) {
			}
		}()
	}
	wg.Wait()
	for _, path := range []string{filepath.Join(base, "sibling", "secret"), filepath.Join(base, "secret"), "/etc/passwd"} {
		if _, e := os.ReadFile(path); e == nil {
			result.Denied = false
		}
	}
	db, e := sql.Open("sqlite3", filepath.Join(accounts, "test.db")+"?_pragma_key=secret")
	if e == nil {
		_, e = db.Exec("PRAGMA journal_mode=WAL; CREATE TABLE sample (value TEXT); INSERT INTO sample VALUES ('ok')")
	}
	var mode string
	if e == nil {
		e = db.QueryRow("PRAGMA journal_mode").Scan(&mode)
	}
	if e == nil && mode != "wal" {
		e = fmt.Errorf("journal mode %q", mode)
	}
	var value string
	if e == nil {
		e = db.QueryRow("SELECT value FROM sample").Scan(&value)
	}
	if e == nil && value != "ok" {
		e = fmt.Errorf("unexpected SQL value %q", value)
	}
	if e != nil {
		result.SQL = e.Error()
	}
	if db != nil {
		_ = db.Close()
	}
	f := os.NewFile(3, "socket")
	_, _ = f.Write([]byte("ping"))
	_ = json.NewEncoder(os.Stdout).Encode(result)
}

func TestLauncherIntegration(t *testing.T) {
	base := t.TempDir()
	for _, name := range []string{"run", "accounts", "tmp", "sibling"} {
		if err := os.Mkdir(filepath.Join(base, name), 0700); err != nil {
			t.Fatal(err)
		}
	}
	for _, name := range []string{"secret", "sibling/secret"} {
		if err := os.WriteFile(filepath.Join(base, name), []byte("secret"), 0600); err != nil {
			t.Fatal(err)
		}
	}
	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	elfFile, err := elf.Open(executable)
	if err != nil {
		t.Fatal(err)
	}
	dynamic := false
	for _, prog := range elfFile.Progs {
		if prog.Type == elf.PT_INTERP {
			dynamic = true
		}
	}
	_ = elfFile.Close()
	if !dynamic {
		t.Fatal("helper binary must have a dynamic ELF interpreter")
	}
	binary, err := os.ReadFile(executable)
	if err != nil {
		t.Fatal(err)
	}
	program := filepath.Join(base, "run", "plugin")
	child := filepath.Join(base, "run", "child")
	const childSource = `
#include <pthread.h>
#include <spawn.h>
#include <sys/wait.h>
extern char **environ;
static void *worker(void *p) { return p; }
int main(int argc, char **argv) {
	if (argc > 1) return 0;
	pthread_t thread;
	if (pthread_create(&thread, 0, worker, 0) || pthread_join(thread, 0)) return 1;
	pid_t pid;
	char *args[] = {argv[0], "child", 0};
	if (posix_spawn(&pid, argv[0], 0, 0, args, environ)) return 2;
	int status;
	return waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status);
}`
	build := exec.Command("cc", "-x", "c", "-", "-pthread", "-o", child)
	build.Stdin = strings.NewReader(childSource)
	if out, err := build.CombinedOutput(); err != nil {
		t.Fatalf("build cgo helper: %v: %s", err, out)
	}
	if err = os.WriteFile(program, binary, 0700); err != nil {
		t.Fatal(err)
	}
	hash := sha256.Sum256(binary)
	s := Spec{Executable: executable, Program: program, SHA256: hex.EncodeToString(hash[:]), RunDir: filepath.Join(base, "run"), AccountsDir: filepath.Join(base, "accounts"), TmpDir: filepath.Join(base, "tmp")}
	run := func(spec Spec) (helperResult, string, error) {
		p, e := Prepare(spec)
		if e != nil {
			return helperResult{}, "", e
		}
		defer p.Abort()
		var stdout, stderr bytes.Buffer
		p.Cmd.Stdout = &stdout
		p.Cmd.Stderr = &stderr
		if e = p.Cmd.Start(); e != nil {
			return helperResult{}, stderr.String(), e
		}
		pid := p.Cmd.Process.Pid
		if e = p.AfterStart(); e != nil {
			return helperResult{}, stderr.String(), e
		}
		statusPipe, e := os.Readlink(fmt.Sprintf("/proc/self/fd/%d", p.statusRead.Fd()))
		if e != nil {
			return helperResult{}, stderr.String(), e
		}
		if e = p.ExecStatus(context.Background()); e != nil {
			_ = p.Cmd.Wait()
			return helperResult{}, stderr.String(), e
		}
		e = p.Cmd.Wait()
		if e != nil {
			return helperResult{}, stderr.String(), e
		}
		data := make([]byte, 4)
		if _, e = io.ReadFull(p.Conn, data); e != nil || string(data) != "ping" {
			return helperResult{}, stderr.String(), fmt.Errorf("fd3: %q %v", data, e)
		}
		var result helperResult
		if e = json.Unmarshal(stdout.Bytes(), &result); e != nil {
			return result, stderr.String(), fmt.Errorf("decode: %w: %s", e, stdout.String())
		}
		if result.StatusFDOpen && result.StatusFDTarget == statusPipe {
			return result, stderr.String(), fmt.Errorf("status pipe survived exec at fd 4")
		}
		if result.PGID != pid {
			return result, stderr.String(), fmt.Errorf("pgid %d want %d", result.PGID, pid)
		}
		return result, stderr.String(), nil
	}
	result, stderr, err := run(s)
	if err != nil {
		t.Fatalf("launch: %v stderr=%s", err, stderr)
	}
	if !strings.HasPrefix(result.Executable, "/memfd:") {
		t.Errorf("executable is not a memfd: %q", result.Executable)
	}
	want := []string{"PATH=/usr/bin:/bin", "HOME=" + s.TmpDir, "TMPDIR=" + s.TmpDir, "PEPPY_PLUGIN_API=1"}
	if !reflect.DeepEqual(result.Env, want) {
		t.Errorf("env: %q", result.Env)
	}
	if result.Core != 0 || result.NoNewPrivs != 1 {
		t.Errorf("hardening: %+v", result)
	}
	if result.UID != 0 && result.OomScore != "500" {
		t.Errorf("oom_score_adj=%q, want 500", result.OomScore)
	}
	if !result.Writable || result.SQL != "" || result.Seccomp != "" {
		t.Errorf("writable=%v SQL=%s seccomp=%s stderr=%s", result.Writable, result.SQL, result.Seccomp, stderr)
	}
	t.Run("filesystem fence", func(t *testing.T) {
		if strings.Contains(stderr, "filesystem fence unavailable:") {
			if os.Getenv("PEPPY_EXPECT_LANDLOCK") == "1" {
				t.Fatalf("fence unavailable: %s", stderr)
			}
			t.Skipf("fence unavailable: %s", stderr)
		}
		if !result.Denied {
			t.Errorf("fence allowed restricted reads")
		}
	})
	t.Run("group termination", func(t *testing.T) {
		p, err := Prepare(s)
		if err != nil {
			t.Fatal(err)
		}
		defer p.Abort()
		if err := p.Cmd.Start(); err != nil {
			t.Fatal(err)
		}
		if err := p.AfterStart(); err != nil {
			t.Fatal(err)
		}
		if err := p.ExecStatus(context.Background()); err != nil {
			t.Fatal(err)
		}
		if err := unix.Kill(-p.Cmd.Process.Pid, unix.SIGTERM); err != nil {
			t.Fatal(err)
		}
		if err := p.Cmd.Wait(); err == nil {
			t.Fatal("plugin survived SIGTERM")
		}
		status, ok := p.Cmd.ProcessState.Sys().(syscall.WaitStatus)
		if !ok || !status.Signaled() || status.Signal() != syscall.SIGTERM {
			t.Fatalf("unexpected termination: %v", p.Cmd.ProcessState)
		}
	})
	t.Run("invalid programs", func(t *testing.T) {
		bad := s
		bad.SHA256 = strings.Repeat("0", 64)
		if _, _, e := run(bad); !errors.Is(e, ErrLaunchSetup) || !strings.Contains(e.Error(), "SHA-256 mismatch") {
			t.Errorf("hash mismatch status: %v", e)
		}
		bad = s
		bad.Program = filepath.Join(base, "secret")
		if _, _, e := run(bad); e == nil {
			t.Error("outside program accepted")
		}
		link := filepath.Join(s.RunDir, "link")
		if e := os.Symlink(program, link); e != nil {
			t.Fatal(e)
		}
		bad = s
		bad.Program = link
		if _, _, e := run(bad); e == nil {
			t.Error("symlink accepted")
		}
		bad = s
		bad.Program = filepath.Join(s.RunDir, "directory")
		if e := os.Mkdir(bad.Program, 0700); e != nil {
			t.Fatal(e)
		}
		if _, _, e := run(bad); e == nil {
			t.Error("directory accepted")
		}
		linkDir := filepath.Join(base, "accounts-link")
		if e := os.Symlink(s.AccountsDir, linkDir); e != nil {
			t.Fatal(e)
		}
		bad = s
		bad.AccountsDir = linkDir
		if _, _, e := run(bad); e == nil {
			t.Error("symlinked accounts directory accepted")
		}
	})
}

func TestProbeFence(t *testing.T) {
	status := ProbeFence()
	if !status.Applied {
		if os.Getenv("PEPPY_EXPECT_LANDLOCK") == "1" {
			t.Fatalf("Landlock unavailable: %s", status.Reason)
		}
		t.Skipf("Landlock unavailable: %s", status.Reason)
	}
}

func TestFenceAttributes(t *testing.T) {
	attr, size := fenceAttr(6)
	if size != 24 || attr.Scoped != unix.LANDLOCK_SCOPE_SIGNAL|unix.LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET {
		t.Fatalf("ABI 6 ruleset: %+v size %d", attr, size)
	}
	attr, size = fenceAttr(4)
	if size != 16 || attr.Scoped != 0 {
		t.Fatalf("ABI 4 ruleset: %+v size %d", attr, size)
	}
}

func TestMainRefusesUnavailableFence(t *testing.T) {
	dir := t.TempDir()
	program := filepath.Join(dir, "program")
	data := []byte("must not execute")
	if err := os.WriteFile(program, data, 0700); err != nil {
		t.Fatal(err)
	}
	hash := sha256.Sum256(data)
	p, err := Prepare(Spec{Executable: os.Args[0], Program: program, SHA256: hex.EncodeToString(hash[:]), RunDir: dir, AccountsDir: dir, TmpDir: dir})
	if err != nil {
		t.Fatal(err)
	}
	defer p.Abort()
	p.Cmd.Env = []string{"TEST_NO_FENCE=1"}
	if err := p.Cmd.Start(); err != nil {
		t.Fatal(err)
	}
	if err := p.AfterStart(); err != nil {
		t.Fatal(err)
	}
	err = p.ExecStatus(context.Background())
	if !errors.Is(err, ErrLaunchSetup) || !strings.Contains(err.Error(), "filesystem fence unavailable: forced unavailable; plugins need Linux Landlock") {
		t.Errorf("unexpected status: %v", err)
	}
	if err := p.Cmd.Wait(); err == nil {
		t.Fatal("launcher succeeded")
	}
}
