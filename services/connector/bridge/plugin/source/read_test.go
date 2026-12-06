package source

import (
	"os"
	"path/filepath"
	"syscall"
	"testing"
	"time"
)

// mkfifo creates a named pipe at path, skipping the test where it is unavailable.
func mkfifo(t *testing.T, path string) {
	t.Helper()
	if err := syscall.Mkfifo(path, 0o600); err != nil {
		t.Skipf("mkfifo unavailable: %v", err)
	}
}

// returnsQuickly runs fn and fails the test if it does not return within a few seconds
// (a blocked FIFO open would never return).
func returnsQuickly(t *testing.T, fn func()) {
	t.Helper()
	done := make(chan struct{})
	go func() {
		defer close(done)
		fn()
	}()
	select {
	case <-done:
	case <-time.After(5 * time.Second):
		t.Fatal("read blocked on a non-regular file")
	}
}

func TestLoadStateRefusesFIFOWithoutBlocking(t *testing.T) {
	path := filepath.Join(t.TempDir(), "source.json")
	mkfifo(t, path)
	returnsQuickly(t, func() {
		s, err := LoadState(path)
		if err == nil {
			t.Error("FIFO source.json accepted")
		}
		if s.Current != "" || s.BaseMajor != nil || len(s.Bad) != 0 {
			t.Errorf("FIFO source.json returned non-zero state: %+v", s)
		}
	})
}

func TestLoadConfigRefusesFIFOWithoutBlocking(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "plugins.json")
	mkfifo(t, path)
	returnsQuickly(t, func() {
		if _, err := LoadConfig(path, dir); err == nil {
			t.Error("FIFO plugins.json accepted")
		}
	})
}

func TestLoadStateRefusesSymlink(t *testing.T) {
	dir := t.TempDir()
	real := filepath.Join(dir, "real.json")
	if err := os.WriteFile(real, []byte(`{"current":"1.0.0"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(dir, "source.json")
	if err := os.Symlink(real, link); err != nil {
		t.Skipf("symlinks unavailable: %v", err)
	}
	s, err := LoadState(link)
	if err == nil {
		t.Fatal("symlinked source.json accepted")
	}
	if s.Current != "" {
		t.Fatalf("symlinked source.json returned state: %+v", s)
	}
}

func TestLoadConfigRefusesSymlinkedPluginsFile(t *testing.T) {
	dir := makeDir(t)
	real := writeConfig(t, dir, `{"schema":1,"plugins":[]}`)
	link := filepath.Join(dir, "linked.json")
	if err := os.Symlink(real, link); err != nil {
		t.Skipf("symlinks unavailable: %v", err)
	}
	if _, err := LoadConfig(link, dir); err == nil {
		t.Fatal("symlinked plugins.json accepted")
	}
}
