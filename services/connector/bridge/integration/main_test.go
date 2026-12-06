//go:build linux

// Package integration runs the connector bridge end to end: the real server and plugin host, the
// fake network as a packaged plugin process started through the real launcher, and a test worker
// client on the bridge socket. It holds test files and test-data programs only.
package integration

import (
	"archive/zip"
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/mattv8/peppy/services/connector/bridge/plugin/launch"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/pkg"
)

const (
	pluginID       = "pro.peppy.fake"
	pluginVersion  = "1.0.0"
	pluginFile     = "fake.zip"
	programName    = "peppy-network-fake"
	fakeNetwork    = "fake" // networks/fake.NetworkID
	fakeQRFlow     = "qr"
	launcherArg    = "plugin-launch"
	expectLandlock = "PEPPY_EXPECT_LANDLOCK"
)

// The packaged plugin versions, built once by TestMain. Each test copies the bytes it needs into
// its own plugin folder, or publishes them on its own fake GitHub.
var (
	// fakePackage is 1.0.0: the stock fake from cmd/peppy-network-fake.
	fakePackage []byte
	// v11Package is 1.1.0: the fake with a version-named descriptor (testdata/v11plugin).
	v11Package []byte
	// crashPackage is 1.1.0 whose Start exits the process (testdata/crashplugin).
	crashPackage []byte
)

// networkManifest mirrors server/peppy-network.json (spec §4).
type networkManifest struct {
	Schema    int                      `json:"schema"`
	ID        string                   `json:"id"`
	Version   string                   `json:"version"`
	PluginAPI int                      `json:"pluginApi"`
	Network   string                   `json:"network"`
	Programs  map[string]manifestEntry `json:"programs"`
}

type manifestEntry struct {
	Path   string `json:"path"`
	SHA256 string `json:"sha256"`
}

func TestMain(m *testing.M) {
	// The test binary is also the bridge executable: the host starts it in launcher mode.
	if len(os.Args) > 1 && os.Args[1] == launcherArg {
		err := launch.Main(os.Args[2:])
		fmt.Fprintf(os.Stderr, "plugin-launch: %v\n", err)
		os.Exit(126)
	}
	os.Exit(runTests(m))
}

func runTests(m *testing.M) int {
	dir, err := os.MkdirTemp("", "peppy-integration-")
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		return 1
	}
	defer func() { _ = os.RemoveAll(dir) }()
	if err := buildPackages(dir); err != nil {
		fmt.Fprintf(os.Stderr, "build the plugin packages: %v\n", err)
		return 1
	}
	return m.Run()
}

// buildPackages compiles the three programs and packages each as a combined ZIP (spec §4).
func buildPackages(dir string) error {
	root, err := moduleRoot()
	if err != nil {
		return err
	}
	fake, err := buildProgram(root, dir, "fake", "./cmd/peppy-network-fake")
	if err != nil {
		return err
	}
	v11, err := buildProgram(root, dir, "v11", "./integration/testdata/v11plugin")
	if err != nil {
		return err
	}
	crash, err := buildProgram(root, dir, "crash", "./integration/testdata/crashplugin")
	if err != nil {
		return err
	}
	if fakePackage, err = packageZip(pluginVersion, fake); err != nil {
		return err
	}
	if v11Package, err = packageZip("1.1.0", v11); err != nil {
		return err
	}
	crashPackage, err = packageZip("1.1.0", crash)
	return err
}

// buildProgram runs go build for pkgPath in the module root and returns the binary.
func buildProgram(root, dir, name, pkgPath string) ([]byte, error) {
	out := filepath.Join(dir, name)
	build := exec.Command(goTool(), "build", "-o", out, pkgPath)
	build.Dir = root
	if output, err := build.CombinedOutput(); err != nil {
		return nil, fmt.Errorf("go build %s: %w\n%s", pkgPath, err, output)
	}
	return os.ReadFile(out)
}

// packageZip returns the combined ZIP for one program at version: server/peppy-network.json and
// server/bin/<os>-<arch>/<program>, with no desktop files.
func packageZip(version string, program []byte) ([]byte, error) {
	platform := pkg.Platform()
	platformDir := strings.ReplaceAll(platform, "/", "-")
	binPath := "bin/" + platformDir + "/" + programName
	sum := sha256.Sum256(program)
	manifest, err := json.Marshal(networkManifest{
		Schema:    1,
		ID:        pluginID,
		Version:   version,
		PluginAPI: 1,
		Network:   fakeNetwork,
		Programs:  map[string]manifestEntry{platform: {Path: binPath, SHA256: hex.EncodeToString(sum[:])}},
	})
	if err != nil {
		return nil, err
	}

	var buf bytes.Buffer
	zw := zip.NewWriter(&buf)
	for _, name := range []string{"server/", "server/bin/", "server/bin/" + platformDir + "/"} {
		header := &zip.FileHeader{Name: name}
		header.SetMode(fs.ModeDir | 0o755)
		if _, err := zw.CreateHeader(header); err != nil {
			return nil, err
		}
	}
	if err := addZipFile(zw, "server/peppy-network.json", manifest, 0o644); err != nil {
		return nil, err
	}
	if err := addZipFile(zw, "server/"+binPath, program, 0o755); err != nil {
		return nil, err
	}
	if err := zw.Close(); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}

func addZipFile(zw *zip.Writer, name string, data []byte, mode fs.FileMode) error {
	header := &zip.FileHeader{Name: name, Method: zip.Deflate}
	header.SetMode(mode)
	w, err := zw.CreateHeader(header)
	if err != nil {
		return err
	}
	_, err = w.Write(data)
	return err
}

// moduleRoot walks up from the test's working directory to the directory holding go.mod.
func moduleRoot() (string, error) {
	dir, err := os.Getwd()
	if err != nil {
		return "", err
	}
	for {
		if _, err := os.Stat(filepath.Join(dir, "go.mod")); err == nil {
			return dir, nil
		}
		parent := filepath.Dir(dir)
		if parent == dir {
			return "", errors.New("go.mod not found above the test directory")
		}
		dir = parent
	}
}

func goTool() string {
	if path, err := exec.LookPath("go"); err == nil {
		return path
	}
	return filepath.Join(runtime.GOROOT(), "bin", "go")
}
