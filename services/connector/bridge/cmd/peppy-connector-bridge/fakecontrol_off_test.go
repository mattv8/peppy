//go:build !peppy_fakecontrol

package main

import (
	"context"
	"go/build"
	"os"
	"path/filepath"
	"testing"

	"github.com/mattv8/peppy/services/connector/bridge/networks/fake"
)

// Without the peppy_fakecontrol tag, the control environment variable has no effect: no socket is
// created and the hook returns nil.
func TestDefaultBuildIgnoresFakeControlEnv(t *testing.T) {
	dir := t.TempDir()
	socket := filepath.Join(dir, "control.sock")
	t.Setenv(envFakeControl, socket)

	if err := startFakeControl(context.Background(), fake.New()); err != nil {
		t.Fatalf("startFakeControl = %v, want nil", err)
	}
	if _, err := os.Stat(socket); !os.IsNotExist(err) {
		t.Fatalf("default build created a control socket: %v", err)
	}
}

// The hook source is excluded from the default build, so its request type, injection path and
// attachment handling are not compiled into release binaries.
func TestDefaultBuildExcludesFakeControlSource(t *testing.T) {
	match, err := build.Default.MatchFile(".", "fakecontrol.go")
	if err != nil {
		t.Fatalf("MatchFile: %v", err)
	}
	if match {
		t.Fatal("fakecontrol.go is compiled without the peppy_fakecontrol tag")
	}
}
