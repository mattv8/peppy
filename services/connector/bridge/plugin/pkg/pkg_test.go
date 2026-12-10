package pkg

import (
	"archive/zip"
	"bytes"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"syscall"
	"testing"
	"time"
)

func TestPlatform(t *testing.T) {
	if got, want := Platform(), "linux/"+runtime.GOARCH; got != want {
		t.Fatalf("Platform() = %q, want %q", got, want)
	}
}

const (
	progRel     = "bin/linux-amd64/peppy-network-whatsapp"
	armProgRel  = "bin/linux-arm64/peppy-network-whatsapp"
	testID      = "pro.peppy.whatsapp"
	testVersion = "0.2.0"
)

var (
	progBytes    = minimalELF(62, "")
	armProgBytes = minimalELF(183, "")
)

// testFile is one archive entry. A name ending in "/" is a directory.
type testFile struct {
	name  string
	data  []byte
	mode  fs.FileMode
	flags uint16
	store bool
}

func buildZip(t *testing.T, files []testFile) []byte {
	t.Helper()
	return buildZipComment(t, files, "")
}

func buildZipComment(t *testing.T, files []testFile, comment string) []byte {
	t.Helper()
	var buf bytes.Buffer
	w := zip.NewWriter(&buf)
	w.SetComment(comment)
	for _, tf := range files {
		fh := &zip.FileHeader{Name: tf.name, Method: zip.Deflate, Flags: tf.flags}
		if tf.store {
			fh.Method = zip.Store
		}
		if tf.mode != 0 {
			fh.SetMode(tf.mode)
		}
		fw, err := w.CreateHeader(fh)
		if err != nil {
			t.Fatal(err)
		}
		if !strings.HasSuffix(tf.name, "/") {
			if _, err := fw.Write(tf.data); err != nil {
				t.Fatal(err)
			}
		}
	}
	if err := w.Close(); err != nil {
		t.Fatal(err)
	}
	return buf.Bytes()
}

// patchCentral overwrites bytes of the central directory header for name, starting at off.
func patchCentral(t *testing.T, z []byte, name string, off int, value []byte) []byte {
	t.Helper()
	out := bytes.Clone(z)
	sig := []byte{'P', 'K', 1, 2}
	for i := 0; ; {
		j := bytes.Index(out[i:], sig)
		if j < 0 {
			break
		}
		i += j
		n := int(binary.LittleEndian.Uint16(out[i+28:]))
		if string(out[i+46:i+46+n]) == name {
			copy(out[i+off:], value)
			return out
		}
		i += 4
	}
	t.Fatalf("no central header for %q", name)
	return nil
}

func sha256Hex(b []byte) string {
	sum := sha256.Sum256(b)
	return hex.EncodeToString(sum[:])
}

func writeArchive(t *testing.T, z []byte) string {
	t.Helper()
	path := filepath.Join(t.TempDir(), "plugin.zip")
	if err := os.WriteFile(path, z, 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

func mustJSON(t *testing.T, v any) []byte {
	t.Helper()
	b, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	return b
}

// goodManifest returns a valid server manifest for the amd64 program. Tests edit the map.
func goodManifest() map[string]any {
	return map[string]any{
		"schema":    1,
		"id":        testID,
		"version":   testVersion,
		"pluginApi": 1,
		"network":   "whatsapp",
		"programs": map[string]any{
			"linux/amd64": map[string]any{"path": progRel, "sha256": sha256Hex(progBytes)},
		},
	}
}

// baseFiles is a valid package with a desktop manifest, the given server manifest and one program.
func baseFiles(t *testing.T, manifest map[string]any) []testFile {
	t.Helper()
	return []testFile{
		{name: "peppy-plugin.json", data: []byte(`{"id":"` + testID + `","version":"` + testVersion + `","name":"WhatsApp"}`)},
		{name: "server/"},
		{name: "server/peppy-network.json", data: mustJSON(t, manifest)},
		{name: "server/bin/"},
		{name: "server/bin/linux-amd64/"},
		{name: "server/" + progRel, data: progBytes, mode: 0o755},
		{name: "server/LICENSE", data: []byte("MIT")},
	}
}

// archiveWith builds a package from goodManifest plus extra entries.
func archiveWith(t *testing.T, manifest map[string]any, extra ...testFile) []byte {
	t.Helper()
	return buildZip(t, append(baseFiles(t, manifest), extra...))
}

func openPinned(t *testing.T, z []byte) (*Package, error) {
	t.Helper()
	return Open(writeArchive(t, z), Pin{SHA256: sha256Hex(z)})
}

func newKey(t *testing.T, curve elliptic.Curve) *ecdsa.PrivateKey {
	t.Helper()
	key, err := ecdsa.GenerateKey(curve, rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	return key
}

// signFile returns the .sig file contents for z: base64 of the ASN.1 DER signature, plus a newline.
func signFile(t *testing.T, key *ecdsa.PrivateKey, z []byte) []byte {
	t.Helper()
	sum := sha256.Sum256(z)
	der, err := ecdsa.SignASN1(rand.Reader, key, sum[:])
	if err != nil {
		t.Fatal(err)
	}
	return []byte(base64.StdEncoding.EncodeToString(der) + "\n")
}

func TestOpenByPin(t *testing.T) {
	z := archiveWith(t, goodManifest())
	p, err := openPinned(t, z)
	if err != nil {
		t.Fatal(err)
	}
	m := p.Manifest()
	if m.ID != testID || m.Version != testVersion || m.Network != "whatsapp" || m.PluginAPI != 1 || m.Schema != 1 {
		t.Fatalf("manifest = %+v", m)
	}
	if got := m.Programs["linux/amd64"]; got.Path != progRel {
		t.Fatalf("program = %+v", got)
	}
	if p.SHA256() != sha256Hex(z) {
		t.Fatalf("SHA256() = %s", p.SHA256())
	}
}

func TestOpenBySignature(t *testing.T) {
	z := archiveWith(t, goodManifest())
	key := newKey(t, elliptic.P256())
	path := writeArchive(t, z)
	pin := Pin{PublicKey: &key.PublicKey, Signature: signFile(t, key, z)}
	if _, err := Open(path, pin); err != nil {
		t.Fatalf("Open with trailing-newline signature: %v", err)
	}
}

func TestOpenRejectsTamperedArchive(t *testing.T) {
	z := archiveWith(t, goodManifest())
	key := newKey(t, elliptic.P256())
	sig := signFile(t, key, z)
	bad := bytes.Clone(z)
	bad[len(bad)/2] ^= 0x01
	path := writeArchive(t, bad)

	if _, err := Open(path, Pin{SHA256: sha256Hex(z)}); !errors.Is(err, ErrUnauthenticated) || errors.Is(err, ErrBad) {
		t.Fatalf("pin: err = %v, want ErrUnauthenticated and not ErrBad", err)
	}
	if _, err := Open(path, Pin{PublicKey: &key.PublicKey, Signature: sig}); !errors.Is(err, ErrUnauthenticated) || errors.Is(err, ErrBad) {
		t.Fatalf("signature: err = %v, want ErrUnauthenticated and not ErrBad", err)
	}
}

func TestOpenRejectsBadSignatures(t *testing.T) {
	z := archiveWith(t, goodManifest())
	path := writeArchive(t, z)
	key := newKey(t, elliptic.P256())
	other := newKey(t, elliptic.P256())

	cases := map[string]Pin{
		"wrong key":         {PublicKey: &other.PublicKey, Signature: signFile(t, key, z)},
		"garbage signature": {PublicKey: &key.PublicKey, Signature: []byte("%%% not base64 %%%")},
		"base64 not DER":    {PublicKey: &key.PublicKey, Signature: []byte(base64.StdEncoding.EncodeToString([]byte("nope")))},
		"missing signature": {PublicKey: &key.PublicKey},
	}
	for name, pin := range cases {
		t.Run(name, func(t *testing.T) {
			if _, err := Open(path, pin); !errors.Is(err, ErrUnauthenticated) || errors.Is(err, ErrBad) {
				t.Fatalf("err = %v, want ErrUnauthenticated and not ErrBad", err)
			}
		})
	}
}

func TestOpenRequiresExactlyOnePinMode(t *testing.T) {
	z := archiveWith(t, goodManifest())
	path := writeArchive(t, z)
	key := newKey(t, elliptic.P256())
	pins := map[string]Pin{
		"none":           {},
		"both":           {SHA256: sha256Hex(z), PublicKey: &key.PublicKey, Signature: signFile(t, key, z)},
		"bad sha format": {SHA256: strings.ToUpper(sha256Hex(z))},
	}
	for name, pin := range pins {
		t.Run(name, func(t *testing.T) {
			if _, err := Open(path, pin); !errors.Is(err, ErrUnauthenticated) || errors.Is(err, ErrBad) {
				t.Fatalf("err = %v, want ErrUnauthenticated and not ErrBad", err)
			}
		})
	}
}

func TestOpenRejectsNonRegularFile(t *testing.T) {
	// A non-regular file is an I/O-class refusal, not package content.
	_, err := Open(t.TempDir(), Pin{SHA256: strings.Repeat("0", 64)})
	if err == nil || errors.Is(err, ErrBad) {
		t.Fatalf("err = %v, want a plain error", err)
	}
}

func TestMissingFileIsPlainIOError(t *testing.T) {
	_, err := Open(filepath.Join(t.TempDir(), "absent.zip"), Pin{SHA256: strings.Repeat("0", 64)})
	if !errors.Is(err, fs.ErrNotExist) || errors.Is(err, ErrBad) {
		t.Fatalf("err = %v, want fs.ErrNotExist and not ErrBad", err)
	}
}

func TestOpenRejectsSymlinkAndFIFO(t *testing.T) {
	dir := t.TempDir()
	good := writeArchive(t, archiveWith(t, goodManifest()))
	link := filepath.Join(dir, "link.zip")
	if err := os.Symlink(good, link); err != nil {
		t.Fatal(err)
	}
	if _, err := Open(link, Pin{SHA256: strings.Repeat("0", 64)}); err == nil {
		t.Fatal("symlink accepted")
	}

	fifo := filepath.Join(dir, "pipe.zip")
	if err := syscall.Mkfifo(fifo, 0o600); err != nil {
		t.Skipf("mkfifo unavailable: %v", err)
	}
	done := make(chan error, 1)
	go func() {
		_, err := Open(fifo, Pin{SHA256: strings.Repeat("0", 64)})
		done <- err
	}()
	select {
	case err := <-done:
		if err == nil {
			t.Fatal("FIFO accepted")
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Open blocked on a FIFO")
	}
}

func TestReadFileBounded(t *testing.T) {
	dir := t.TempDir()
	big := filepath.Join(dir, "big.sig")
	if err := os.WriteFile(big, make([]byte, 5000), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := ReadFileBounded(big, 4096); err == nil || errors.Is(err, ErrBad) || errors.Is(err, ErrUnauthenticated) {
		t.Fatalf("oversize: err = %v, want a plain error", err)
	}
	small := filepath.Join(dir, "small.sig")
	if err := os.WriteFile(small, []byte("abc\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	got, err := ReadFileBounded(small, 4096)
	if err != nil || string(got) != "abc\n" {
		t.Fatalf("bounded read = %q, %v", got, err)
	}
	if _, err := ReadFileBounded(dir, 4096); err == nil || errors.Is(err, ErrBad) {
		t.Fatalf("directory: err = %v, want a plain error", err)
	}
	if _, err := ReadFileBounded(filepath.Join(dir, "none"), 4096); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("missing: err = %v, want fs.ErrNotExist", err)
	}
}

// patchEOCD overwrites a two-byte field of the end-of-central-directory record.
func patchEOCD(t *testing.T, z []byte, off int, value uint16) []byte {
	t.Helper()
	out := bytes.Clone(z)
	eocd := bytes.LastIndex(out, []byte("PK\x05\x06"))
	if eocd < 0 {
		t.Fatal("no end record")
	}
	binary.LittleEndian.PutUint16(out[eocd+off:], value)
	return out
}

func TestOpenRejectsEOCDCountMismatch(t *testing.T) {
	z := archiveWith(t, goodManifest())
	count := uint16(len(baseFiles(t, goodManifest())) + 1)
	bad := patchEOCD(t, patchEOCD(t, z, 8, count), 10, count)
	if _, err := openPinned(t, bad); !errors.Is(err, ErrBad) {
		t.Fatalf("err = %v, want ErrBad", err)
	}
}

func TestOpenRejectsOverlappingLocalHeader(t *testing.T) {
	// A's payload holds a complete local header for "server/inner". B's central record points at
	// it, so B's local range lies inside A's payload.
	inner := []byte("server/inner")
	fake := []byte("PK\x03\x04")
	fake = append(fake, make([]byte, 26)...)
	fake[18] = 1 // csize
	fake[22] = 1 // usize
	fake[26] = byte(len(inner))
	fake = append(fake, inner...)
	fake = append(fake, 'x')

	const hostName = "server/inner-host"
	z := archiveWith(t, goodManifest(),
		testFile{name: hostName, data: fake, store: true},
		testFile{name: string(inner), data: []byte("x"), store: true},
	)
	fakeStart := bytes.Index(z, []byte(hostName)) + len(hostName)
	value := make([]byte, 4)
	binary.LittleEndian.PutUint32(value, uint32(fakeStart))
	bad := patchCentral(t, z, string(inner), 42, value)
	if _, err := openPinned(t, bad); !errors.Is(err, ErrBad) {
		t.Fatalf("err = %v, want ErrBad", err)
	}
}

func TestOpenRejectsManyEntriesBeforeReader(t *testing.T) {
	files := make([]testFile, 0, 100000)
	for i := 0; i < 100000; i++ {
		files = append(files, testFile{name: fmt.Sprintf("server/t%06d", i)})
	}
	z := buildZip(t, files)
	start := time.Now()
	_, err := openPinned(t, z)
	elapsed := time.Since(start)
	if !errors.Is(err, ErrBad) {
		t.Fatalf("err = %v, want ErrBad", err)
	}
	if strings.Contains(err.Error(), "zip:") {
		t.Fatalf("archive/zip was reached: %v", err)
	}
	if elapsed > 10*time.Second {
		t.Fatalf("rejection took %v", elapsed)
	}
}

func TestImplicitDirectoryCaseCollision(t *testing.T) {
	good := goodManifest()
	z := archiveWith(t, good,
		testFile{name: "server/A/x", data: []byte("x")},
		testFile{name: "server/a/y", data: []byte("y")},
	)
	if _, err := openPinned(t, z); !errors.Is(err, ErrBad) {
		t.Fatalf("err = %v, want ErrBad", err)
	}
	ok := archiveWith(t, good,
		testFile{name: "server/A/x", data: []byte("x")},
		testFile{name: "server/A/y", data: []byte("y")},
	)
	if _, err := openPinned(t, ok); err != nil {
		t.Fatalf("shared directory rejected: %v", err)
	}
}

func TestOpenRejectsBadEntries(t *testing.T) {
	good := goodManifest()
	cases := map[string]func(t *testing.T) []byte{
		"symlink": func(t *testing.T) []byte {
			return archiveWith(t, good, testFile{name: "server/link", data: []byte("LICENSE"), mode: fs.ModeSymlink | 0o777})
		},
		"encrypted": func(t *testing.T) []byte {
			return archiveWith(t, good, testFile{name: "server/enc", data: []byte("x"), flags: flagEncrypted})
		},
		"method 99": func(t *testing.T) []byte {
			z := archiveWith(t, good, testFile{name: "server/odd", data: []byte("x"), store: true})
			return patchCentral(t, z, "server/odd", 10, []byte{99, 0})
		},
		"duplicate": func(t *testing.T) []byte {
			return archiveWith(t, good, testFile{name: "server/LICENSE", data: []byte("again")})
		},
		"case collision": func(t *testing.T) []byte {
			return archiveWith(t, good, testFile{name: "server/license", data: []byte("again")})
		},
		"dotdot": func(t *testing.T) []byte {
			return archiveWith(t, good, testFile{name: "server/../evil", data: []byte("x")})
		},
		"absolute": func(t *testing.T) []byte {
			return archiveWith(t, good, testFile{name: "/server/evil", data: []byte("x")})
		},
		"backslash": func(t *testing.T) []byte {
			return archiveWith(t, good, testFile{name: `server\evil`, data: []byte("x")})
		},
		"NUL": func(t *testing.T) []byte {
			return archiveWith(t, good, testFile{name: "server/a\x00b", data: []byte("x")})
		},
		"file inside file": func(t *testing.T) []byte {
			return archiveWith(t, good, testFile{name: "server/LICENSE/inner", data: []byte("x")})
		},
		"too many entries": func(t *testing.T) []byte {
			var extra []testFile
			for i := 0; i < MaxEntries; i++ {
				extra = append(extra, testFile{name: fmt.Sprintf("server/f%04d", i)})
			}
			return archiveWith(t, good, extra...)
		},
		"oversized declared size": func(t *testing.T) []byte {
			z := archiveWith(t, good, testFile{name: "server/big", data: []byte("x"), store: true})
			size := make([]byte, 4)
			binary.LittleEndian.PutUint32(size, uint32(MaxServerFile+1))
			return patchCentral(t, z, "server/big", 24, size)
		},
		"missing manifest": func(t *testing.T) []byte {
			files := baseFiles(t, good)
			var kept []testFile
			for _, f := range files {
				if f.name != networkManifestName {
					kept = append(kept, f)
				}
			}
			return buildZip(t, kept)
		},
		"unknown manifest field": func(t *testing.T) []byte {
			m := goodManifest()
			m["extra"] = true
			return archiveWith(t, m)
		},
		"bad schema": func(t *testing.T) []byte {
			m := goodManifest()
			m["schema"] = 2
			return archiveWith(t, m)
		},
		"bad version": func(t *testing.T) []byte {
			m := goodManifest()
			m["version"] = "01.2.3"
			return archiveWith(t, m)
		},
		"bad network id": func(t *testing.T) []byte {
			m := goodManifest()
			m["network"] = "Bad_ID"
			return archiveWith(t, m)
		},
		"pluginApi zero": func(t *testing.T) []byte {
			m := goodManifest()
			m["pluginApi"] = 0
			return archiveWith(t, m)
		},
		"program path not present": func(t *testing.T) []byte {
			m := goodManifest()
			m["programs"] = map[string]any{"linux/amd64": map[string]any{"path": "bin/missing", "sha256": sha256Hex(progBytes)}}
			return archiveWith(t, m)
		},
		"program path escapes": func(t *testing.T) []byte {
			m := goodManifest()
			m["programs"] = map[string]any{"linux/amd64": map[string]any{"path": "../x", "sha256": sha256Hex(progBytes)}}
			return archiveWith(t, m)
		},
		"bad hash format": func(t *testing.T) []byte {
			m := goodManifest()
			m["programs"] = map[string]any{"linux/amd64": map[string]any{"path": progRel, "sha256": "ABC"}}
			return archiveWith(t, m)
		},
		"unknown platform": func(t *testing.T) []byte {
			m := goodManifest()
			m["programs"] = map[string]any{"linux/riscv64": map[string]any{"path": progRel, "sha256": sha256Hex(progBytes)}}
			return archiveWith(t, m)
		},
		"desktop manifest mismatch": func(t *testing.T) []byte {
			files := baseFiles(t, good)
			files[0].data = []byte(`{"id":"pro.peppy.other","version":"0.2.0"}`)
			return buildZip(t, files)
		},
	}
	for name, build := range cases {
		t.Run(name, func(t *testing.T) {
			z := build(t)
			if _, err := openPinned(t, z); !errors.Is(err, ErrBad) {
				t.Fatalf("err = %v, want ErrBad", err)
			}
		})
	}
}

func TestParsePublicKey(t *testing.T) {
	encode := func(t *testing.T, curve elliptic.Curve) []byte {
		t.Helper()
		key := newKey(t, curve)
		der, err := x509.MarshalPKIXPublicKey(&key.PublicKey)
		if err != nil {
			t.Fatal(err)
		}
		return pem.EncodeToMemory(&pem.Block{Type: "PUBLIC KEY", Bytes: der})
	}
	if _, err := ParsePublicKey(encode(t, elliptic.P256())); err != nil {
		t.Fatalf("P-256: %v", err)
	}
	if _, err := ParsePublicKey(encode(t, elliptic.P384())); err == nil {
		t.Fatal("P-384 accepted")
	}
	if _, err := ParsePublicKey([]byte("not pem")); err == nil {
		t.Fatal("garbage accepted")
	}
}

func TestBind(t *testing.T) {
	p, err := openPinned(t, archiveWith(t, goodManifest()))
	if err != nil {
		t.Fatal(err)
	}
	if err := p.Bind(Expect{}); err != nil {
		t.Fatalf("empty expect: %v", err)
	}
	if err := p.Bind(Expect{ID: testID, Version: testVersion, Network: "whatsapp"}); err != nil {
		t.Fatalf("matching expect: %v", err)
	}
	for name, e := range map[string]Expect{
		"id":      {ID: "pro.peppy.other"},
		"version": {Version: "9.9.9"},
		"network": {Network: "signal"},
	} {
		if err := p.Bind(e); !errors.Is(err, ErrBad) || errors.Is(err, ErrSkip) {
			t.Fatalf("%s mismatch: err = %v, want ErrBad", name, err)
		}
	}

	m := goodManifest()
	m["pluginApi"] = 2
	skip, err := openPinned(t, archiveWith(t, m))
	if err != nil {
		t.Fatal(err)
	}
	if err := skip.Bind(Expect{}); !errors.Is(err, ErrSkip) || errors.Is(err, ErrBad) {
		t.Fatalf("unsupported API: err = %v, want ErrSkip", err)
	}
}

// makeRemovable restores owner write on extracted directories so TempDir cleanup can remove them
// when the test does not run as root.
func makeRemovable(t *testing.T, dir string) {
	t.Helper()
	t.Cleanup(func() {
		err := filepath.WalkDir(dir, func(path string, d fs.DirEntry, err error) error {
			if errors.Is(err, fs.ErrNotExist) && path == dir {
				return nil
			}
			if err != nil {
				return err
			}
			if d.IsDir() {
				return os.Chmod(path, 0o700)
			}
			return nil
		})
		if err != nil {
			t.Errorf("restore directory permissions: %v", err)
		}
	})
}

func openForExtract(t *testing.T, files []testFile) *Package {
	t.Helper()
	p, err := openPinned(t, buildZip(t, files))
	if err != nil {
		t.Fatal(err)
	}
	return p
}

func TestExtractWritesModesAndVerifiesProgram(t *testing.T) {
	p := openForExtract(t, baseFiles(t, goodManifest()))
	dir := filepath.Join(t.TempDir(), "out")
	makeRemovable(t, dir)
	ex, err := p.Extract(dir, "linux/amd64")
	if err != nil {
		t.Fatal(err)
	}
	wantProgram := filepath.Join(dir, filepath.FromSlash(progRel))
	if ex.Program != wantProgram || ex.Dir != dir || ex.SHA256 != sha256Hex(progBytes) {
		t.Fatalf("Extracted = %+v", ex)
	}
	if _, err := os.Stat(filepath.Join(dir, "peppy-plugin.json")); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("desktop file extracted: %v", err)
	}

	wantModes := map[string]fs.FileMode{
		dir:                                      0o500,
		filepath.Join(dir, "bin"):                0o500,
		filepath.Join(dir, "bin/linux-amd64"):    0o500,
		wantProgram:                              0o500,
		filepath.Join(dir, "LICENSE"):            0o400,
		filepath.Join(dir, "peppy-network.json"): 0o400,
	}
	for path, want := range wantModes {
		info, err := os.Stat(path)
		if err != nil {
			t.Fatal(err)
		}
		if got := info.Mode().Perm(); got != want {
			t.Fatalf("%s mode = %o, want %o", path, got, want)
		}
	}
}

func TestExtractBothPlatforms(t *testing.T) {
	m := goodManifest()
	m["programs"] = map[string]any{
		"linux/amd64": map[string]any{"path": progRel, "sha256": sha256Hex(progBytes)},
		"linux/arm64": map[string]any{"path": armProgRel, "sha256": sha256Hex(armProgBytes)},
	}
	files := append(baseFiles(t, m),
		testFile{name: "server/bin/linux-arm64/"},
		testFile{name: "server/" + armProgRel, data: armProgBytes, mode: 0o755},
	)
	p := openForExtract(t, files)
	for platform, rel := range map[string]string{"linux/amd64": progRel, "linux/arm64": armProgRel} {
		dir := filepath.Join(t.TempDir(), "out")
		makeRemovable(t, dir)
		ex, err := p.Extract(dir, platform)
		if err != nil {
			t.Fatalf("%s: %v", platform, err)
		}
		if ex.Program != filepath.Join(dir, filepath.FromSlash(rel)) {
			t.Fatalf("%s program = %s", platform, ex.Program)
		}
	}
}

func TestExtractMissingPlatformSkips(t *testing.T) {
	p := openForExtract(t, baseFiles(t, goodManifest()))
	dir := filepath.Join(t.TempDir(), "out")
	_, err := p.Extract(dir, "linux/arm64")
	if !errors.Is(err, ErrSkip) {
		t.Fatalf("err = %v, want ErrSkip", err)
	}
	if _, statErr := os.Stat(dir); !errors.Is(statErr, fs.ErrNotExist) {
		t.Fatalf("dir created for a skipped platform: %v", statErr)
	}
}

func TestExtractRefusesExistingDir(t *testing.T) {
	p := openForExtract(t, baseFiles(t, goodManifest()))
	dir := t.TempDir()
	if _, err := p.Extract(dir, "linux/amd64"); err == nil {
		t.Fatal("existing dir accepted")
	}
}

func TestExtractRejectsTamperedProgram(t *testing.T) {
	files := baseFiles(t, goodManifest())
	files[5].data = []byte("#!/bin/sh\necho evil\n")
	p := openForExtract(t, files)
	dir := filepath.Join(t.TempDir(), "out")
	makeRemovable(t, dir)
	_, err := p.Extract(dir, "linux/amd64")
	if !errors.Is(err, ErrBad) {
		t.Fatalf("err = %v, want ErrBad", err)
	}
}

func TestOpenOversizeBeforeAuthIsPlain(t *testing.T) {
	path := filepath.Join(t.TempDir(), "huge.zip")
	f, err := os.Create(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := f.Truncate(MaxArchiveBytes + 1); err != nil {
		t.Fatal(err)
	}
	f.Close()
	_, err = Open(path, Pin{SHA256: strings.Repeat("0", 64)})
	if err == nil || errors.Is(err, ErrBad) || errors.Is(err, ErrUnauthenticated) {
		t.Fatalf("err = %v, want a plain error", err)
	}
}

// eocdOffset returns the offset of the end-of-central-directory record in z.
func eocdOffset(t *testing.T, z []byte) int {
	t.Helper()
	i := bytes.LastIndex(z, []byte("PK\x05\x06"))
	if i < 0 {
		t.Fatal("no end record")
	}
	return i
}

func TestOpenRejectsCentralDirectoryGap(t *testing.T) {
	z := archiveWith(t, goodManifest())
	eocd := eocdOffset(t, z)
	gapped := bytes.Clone(z[:eocd])
	gapped = append(gapped, []byte("gap!")...)
	gapped = append(gapped, z[eocd:]...)
	if _, err := openPinned(t, gapped); !errors.Is(err, ErrBad) {
		t.Fatalf("gap: err = %v, want ErrBad", err)
	}
}

func TestOpenRejectsAmbiguousEndRecord(t *testing.T) {
	z := archiveWith(t, goodManifest())
	eocd := eocdOffset(t, z)
	// Declare an empty comment, then leave five trailing bytes after the record.
	short := bytes.Clone(z)
	binary.LittleEndian.PutUint16(short[eocd+20:], 0)
	short = append(short, []byte("extra")...)
	if _, err := openPinned(t, short); !errors.Is(err, ErrBad) {
		t.Fatalf("short comment with trailing bytes: err = %v, want ErrBad", err)
	}
}

func TestOpenRejectsTwoEndSignatures(t *testing.T) {
	// The comment holds a second, complete-looking end record inside the search window.
	fake := "PK\x05\x06" + strings.Repeat("\x00", 18)
	z := buildZipComment(t, baseFiles(t, goodManifest()), fake)
	if _, err := openPinned(t, z); !errors.Is(err, ErrBad) {
		t.Fatalf("two end signatures: err = %v, want ErrBad", err)
	}
}

func TestOpenRejectsLongAndDeepNamesQuickly(t *testing.T) {
	good := goodManifest()
	cases := map[string]string{
		"64 KiB name": "server/" + strings.Repeat("A", 65000),
		"deep name":   "server/" + strings.Repeat("d/", 40) + "f",
	}
	for name, entry := range cases {
		t.Run(name, func(t *testing.T) {
			z := archiveWith(t, good, testFile{name: entry, data: []byte("x")})
			start := time.Now()
			_, err := openPinned(t, z)
			elapsed := time.Since(start)
			if !errors.Is(err, ErrBad) {
				t.Fatalf("err = %v, want ErrBad", err)
			}
			if elapsed > 5*time.Second {
				t.Fatalf("rejection took %v", elapsed)
			}
		})
	}
}
