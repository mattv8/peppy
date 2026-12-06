// Package pkg verifies and unpacks plugin packages: one ZIP per plugin with an optional server/
// tree that holds the network program. Authentication happens before the ZIP is parsed.
//
// Error classes:
//   - ErrUnauthenticated: the pin is malformed, the SHA-256 does not match, or the signature is
//     not base64, not ASN.1, or does not verify. Nothing in the archive was trusted.
//   - ErrBad: an authenticated package (or a key) has bad content or structure. Never retry it.
//   - ErrSkip: retry later (declared by callers for missing platforms or unsupported APIs).
//
// I/O failures (open, stat, read, a non-regular file at the path) and size failures before
// authentication are plain errors and wrap neither, so a transient local fault or an oversize
// file never marks a version bad.
package pkg

import (
	"archive/zip"
	"bytes"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/sha256"
	"crypto/subtle"
	"crypto/x509"
	"encoding/base64"
	"encoding/hex"
	"encoding/pem"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"maps"
	"os"
	"runtime"
	"strings"
	"syscall"
)

// Archive and entry limits (spec §4).
const (
	MaxArchiveBytes   = 128 << 20
	MaxEntries        = 2000
	MaxServerUnpacked = 256 << 20
	MaxServerFile     = 160 << 20
)

// SupportedAPI lists the plugin API versions this bridge can run.
var SupportedAPI = []int{1}

var (
	// ErrSkip means retry later; the package is not at fault.
	ErrSkip = errors.New("plugin package: skip")
	// ErrBad means an authenticated package has bad content or structure and must never be
	// retried automatically.
	ErrBad = errors.New("plugin package: bad")
	// ErrUnauthenticated means the archive did not match its pin or signature (or the pin itself
	// was malformed). It is not wrapped in ErrBad: the bytes were never trusted, so the caller
	// decides how to report it.
	ErrUnauthenticated = errors.New("plugin package: not authenticated")
)

// Pin authenticates an archive before it is parsed: SHA256 (64 lowercase hex), or PublicKey plus
// Signature (the raw .sig file). Exactly one mode must be set.
type Pin struct {
	SHA256    string
	PublicKey *ecdsa.PublicKey
	Signature []byte
}

// Program is one network program: Path is relative to server/, SHA256 is 64 lowercase hex.
type Program struct {
	Path   string
	SHA256 string
}

// Manifest is server/peppy-network.json after validation.
type Manifest struct {
	Schema    int
	ID        string
	Version   string
	PluginAPI int
	Network   string
	Programs  map[string]Program // "linux/amd64", "linux/arm64"
}

// Package is a verified and validated plugin archive. Its bytes are kept in memory, so Extract
// reads exactly the bytes that were verified.
type Package struct {
	manifest Manifest
	sha256   string
	zr       *zip.Reader
}

// Expect lists the identity a package must have. Empty fields are not checked.
type Expect struct {
	ID      string
	Version string
	Network string
}

// Extracted describes an extracted program. Dir and Program are absolute paths.
type Extracted struct {
	Dir     string
	Program string
	SHA256  string
}

const (
	serverPrefix        = "server/"
	networkManifestName = "server/peppy-network.json"
	desktopManifestName = "peppy-plugin.json"
	maxManifestBytes    = 64 << 10
	flagEncrypted       = 0x1
)

// badf returns a content or structure error that wraps ErrBad.
func badf(format string, args ...any) error {
	return fmt.Errorf("%s: %w", fmt.Sprintf(format, args...), ErrBad)
}

// unauthf returns an authentication error that wraps ErrUnauthenticated (not ErrBad).
func unauthf(format string, args ...any) error {
	return fmt.Errorf("%s: %w", fmt.Sprintf(format, args...), ErrUnauthenticated)
}

// ParsePublicKey reads a PEM "PUBLIC KEY" block holding a P-256 ECDSA key. Malformed key material
// wraps ErrBad.
func ParsePublicKey(pemBytes []byte) (*ecdsa.PublicKey, error) {
	block, rest := pem.Decode(pemBytes)
	if block == nil || block.Type != "PUBLIC KEY" {
		return nil, badf("public key: expected a PUBLIC KEY PEM block")
	}
	if len(bytes.TrimSpace(rest)) != 0 {
		return nil, badf("public key: trailing data after the PEM block")
	}
	key, err := x509.ParsePKIXPublicKey(block.Bytes)
	if err != nil {
		return nil, badf("public key: %v", err)
	}
	pub, ok := key.(*ecdsa.PublicKey)
	if !ok {
		return nil, badf("public key: not an ECDSA key")
	}
	if pub.Curve != elliptic.P256() {
		return nil, badf("public key: must be P-256")
	}
	return pub, nil
}

// Open authenticates the archive at path with pin, then checks its structure, entries and
// manifests (spec §4). Authentication failures wrap ErrUnauthenticated; content and structure
// failures after authentication wrap ErrBad; I/O failures wrap neither.
func Open(path string, pin Pin) (*Package, error) {
	data, err := readBounded(path, MaxArchiveBytes)
	if err != nil {
		return nil, err
	}
	sum := sha256.Sum256(data)
	if err := authenticate(pin, sum); err != nil {
		return nil, err
	}
	// The raw scan bounds the central directory before archive/zip allocates anything.
	records, err := scanStructure(data)
	if err != nil {
		return nil, err
	}
	zr, err := zip.NewReader(bytes.NewReader(data), int64(len(data)))
	if err != nil {
		return nil, badf("zip: %v", err)
	}
	if len(zr.File) != len(records) {
		return nil, badf("central directory disagrees with the reader")
	}
	for i, f := range zr.File {
		if f.Name != records[i].name {
			return nil, badf("central directory disagrees with the reader at entry %d", i)
		}
	}
	for i, f := range zr.File {
		off, err := f.DataOffset()
		if err != nil {
			return nil, badf("entry %q: %v", f.Name, err)
		}
		if off != int64(records[i].data) {
			return nil, badf("entry %q: payload offset differs between readers", f.Name)
		}
	}
	entries, err := checkEntries(zr.File)
	if err != nil {
		return nil, err
	}
	manifest, err := readNetworkManifest(entries)
	if err != nil {
		return nil, err
	}
	if err := checkDesktopManifest(entries, manifest); err != nil {
		return nil, err
	}
	return &Package{manifest: manifest, sha256: hex.EncodeToString(sum[:]), zr: zr}, nil
}

// ReadFileBounded reads the whole regular file at path, which must be at most max bytes. It
// refuses symlinks at the final component and non-regular files without blocking on them (for
// example a FIFO). It reads exactly the size reported by fstat and then one more byte, so a file
// that grows while it is read is an error rather than a silent prefix. Oversize files, non-regular
// files, growth and I/O failures are plain errors: none of them is authentication or content
// evidence, so none wraps ErrBad or ErrUnauthenticated.
func ReadFileBounded(path string, max int64) ([]byte, error) {
	return readBounded(path, max)
}

// readBounded opens with O_NOFOLLOW|O_NONBLOCK, checks the descriptor is a regular file, then
// reads exactly its size.
func readBounded(path string, max int64) ([]byte, error) {
	fd, err := syscall.Open(path, syscall.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK|syscall.O_CLOEXEC, 0)
	if err != nil {
		return nil, &fs.PathError{Op: "open", Path: path, Err: err}
	}
	f := os.NewFile(uintptr(fd), path)
	defer f.Close()
	info, err := f.Stat()
	if err != nil {
		return nil, err
	}
	if !info.Mode().IsRegular() {
		return nil, fmt.Errorf("%s is not a regular file", path)
	}
	if info.Size() > max {
		return nil, fmt.Errorf("%s is larger than %d bytes", path, max)
	}
	buf := make([]byte, info.Size())
	if _, err := io.ReadFull(f, buf); err != nil {
		return nil, err
	}
	var extra [1]byte
	n, err := f.Read(extra[:])
	if n > 0 {
		return nil, fmt.Errorf("%s grew while it was read", path)
	}
	if err != nil && err != io.EOF {
		return nil, err
	}
	return buf, nil
}

func authenticate(pin Pin, sum [sha256.Size]byte) error {
	hasSHA := pin.SHA256 != ""
	hasSig := pin.PublicKey != nil || len(pin.Signature) > 0
	switch {
	case hasSHA == hasSig:
		return unauthf("pin needs exactly one of SHA256 or PublicKey with Signature")
	case hasSHA:
		return checkSHA(pin.SHA256, sum)
	default:
		return checkSignature(pin, sum)
	}
}

func checkSHA(want string, sum [sha256.Size]byte) error {
	if !isLowerHex(want, 64) {
		return unauthf("pin sha256 must be 64 lowercase hex characters")
	}
	got := hex.EncodeToString(sum[:])
	if subtle.ConstantTimeCompare([]byte(got), []byte(want)) != 1 {
		return unauthf("archive sha256 does not match the pin")
	}
	return nil
}

func checkSignature(pin Pin, sum [sha256.Size]byte) error {
	if pin.PublicKey == nil || pin.PublicKey.Curve != elliptic.P256() {
		return unauthf("signature pin needs a P-256 public key")
	}
	der, err := base64.StdEncoding.DecodeString(strings.TrimSpace(string(pin.Signature)))
	if err != nil {
		return unauthf("signature is not base64: %v", err)
	}
	if !ecdsa.VerifyASN1(pin.PublicKey, sum[:], der) {
		return unauthf("signature does not verify")
	}
	return nil
}

// isLowerHex reports whether s is exactly n characters of lowercase hex.
func isLowerHex(s string, n int) bool {
	if len(s) != n {
		return false
	}
	for i := 0; i < len(s); i++ {
		c := s[i]
		if !(c >= '0' && c <= '9' || c >= 'a' && c <= 'f') {
			return false
		}
	}
	return true
}

// Manifest returns a copy of the validated server manifest.
func (p *Package) Manifest() Manifest {
	m := p.manifest
	m.Programs = maps.Clone(m.Programs)
	return m
}

// SHA256 returns the lowercase hex SHA-256 of the archive bytes.
func (p *Package) SHA256() string {
	return p.sha256
}

// Platform returns the program key for this build, such as "linux/amd64".
func Platform() string {
	return "linux/" + runtime.GOARCH
}
