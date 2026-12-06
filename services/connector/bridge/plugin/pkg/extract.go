package pkg

import (
	"archive/zip"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
)

// Bind checks the package against the identity the host expects (spec §6). A mismatch wraps
// ErrBad; an unsupported pluginApi wraps ErrSkip.
func (p *Package) Bind(e Expect) error {
	m := p.manifest
	if e.ID != "" && m.ID != e.ID {
		return badf("package id %q does not match %q", m.ID, e.ID)
	}
	if e.Version != "" && m.Version != e.Version {
		return badf("package version %q does not match %q", m.Version, e.Version)
	}
	if e.Network != "" && m.Network != e.Network {
		return badf("package network %q does not match %q", m.Network, e.Network)
	}
	if !slices.Contains(SupportedAPI, m.PluginAPI) {
		return fmt.Errorf("plugin API %d is not supported: %w", m.PluginAPI, ErrSkip)
	}
	return nil
}

// Extract writes the server/ tree into dir, which must not exist, and returns the program for
// platform. A missing platform wraps ErrSkip. On a hash mismatch (wrapping ErrBad) dir is left in
// place for the caller to remove.
func (p *Package) Extract(dir, platform string) (Extracted, error) {
	prog, ok := p.manifest.Programs[platform]
	if !ok {
		return Extracted{}, fmt.Errorf("no program for %s: %w", platform, ErrSkip)
	}
	root, err := filepath.Abs(dir)
	if err != nil {
		return Extracted{}, err
	}
	if err := os.Mkdir(root, 0o700); err != nil {
		return Extracted{}, err
	}
	x := &extractor{root: root, dirs: []string{root}, made: map[string]bool{"": true}}
	for _, zf := range p.zr.File {
		rel, ok := strings.CutPrefix(zf.Name, serverPrefix)
		if !ok {
			continue
		}
		rel = strings.TrimSuffix(rel, "/")
		if rel == "" {
			continue
		}
		if zf.Mode().IsDir() {
			err = x.mkdirAll(rel)
		} else {
			err = x.writeFile(zf, rel)
		}
		if err != nil {
			return Extracted{}, err
		}
	}
	programPath := filepath.Join(root, filepath.FromSlash(prog.Path))
	if err := validateProgram(programPath, platform); err != nil {
		return Extracted{}, err
	}
	if err := x.seal(programPath); err != nil {
		return Extracted{}, err
	}
	sum, err := fileSHA256(programPath)
	if err != nil {
		return Extracted{}, err
	}
	if sum != prog.SHA256 {
		return Extracted{}, badf("program %s sha256 %s does not match manifest %s", platform, sum, prog.SHA256)
	}
	return Extracted{Dir: root, Program: programPath, SHA256: sum}, nil
}

// extractor tracks what it created so that permissions can be set at the end.
type extractor struct {
	root  string
	dirs  []string        // created directories, each after its parent
	files []string        // written files
	made  map[string]bool // relative directories already created; "" is the root
}

// mkdirAll creates the relative directory rel and its missing parents with mode 0700.
func (x *extractor) mkdirAll(rel string) error {
	if x.made[rel] {
		return nil
	}
	parent := ""
	if i := strings.LastIndexByte(rel, '/'); i >= 0 {
		parent = rel[:i]
	}
	if err := x.mkdirAll(parent); err != nil {
		return err
	}
	full := filepath.Join(x.root, filepath.FromSlash(rel))
	if err := os.Mkdir(full, 0o700); err != nil {
		return err
	}
	x.made[rel] = true
	x.dirs = append(x.dirs, full)
	return nil
}

func (x *extractor) writeFile(zf *zip.File, rel string) error {
	parent := ""
	if i := strings.LastIndexByte(rel, '/'); i >= 0 {
		parent = rel[:i]
	}
	if err := x.mkdirAll(parent); err != nil {
		return err
	}
	full := filepath.Join(x.root, filepath.FromSlash(rel))
	if err := copyEntry(zf, full); err != nil {
		return err
	}
	x.files = append(x.files, full)
	return nil
}

// copyEntry streams one entry into a new file, failing when the data is not exactly the declared
// size.
func copyEntry(zf *zip.File, full string) (err error) {
	in, err := zf.Open()
	if err != nil {
		return badf("%s: %v", zf.Name, err)
	}
	defer in.Close()
	out, err := os.OpenFile(full, os.O_WRONLY|os.O_CREATE|os.O_EXCL|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return err
	}
	defer func() {
		if cerr := out.Close(); err == nil {
			err = cerr
		}
	}()
	declared := int64(zf.UncompressedSize64)
	n, err := io.Copy(out, io.LimitReader(contentReader{r: in, name: zf.Name}, declared+1))
	if err != nil {
		return err
	}
	if n != declared {
		return badf("%s: %d bytes, declared %d", zf.Name, n, declared)
	}
	return out.Sync()
}

// contentReader tags read failures of the archive data as content failures: archive/zip reads
// from memory, so a failing read means the entry itself is corrupt.
type contentReader struct {
	r    io.Reader
	name string
}

func (c contentReader) Read(p []byte) (int, error) {
	n, err := c.r.Read(p)
	if err != nil && err != io.EOF {
		return n, badf("%s: %v", c.name, err)
	}
	return n, err
}

// seal sets file modes and fsyncs directories, bottom-up: files 0400 (the program 0500), then
// each directory is fsynced and set to 0500.
func (x *extractor) seal(programPath string) error {
	for _, f := range x.files {
		mode := os.FileMode(0o400)
		if f == programPath {
			mode = 0o500
		}
		if err := os.Chmod(f, mode); err != nil {
			return err
		}
	}
	for i := len(x.dirs) - 1; i >= 0; i-- {
		if err := syncDir(x.dirs[i]); err != nil {
			return err
		}
		if err := os.Chmod(x.dirs[i], 0o500); err != nil {
			return err
		}
	}
	return nil
}

func syncDir(path string) error {
	d, err := os.Open(path)
	if err != nil {
		return err
	}
	if err := d.Sync(); err != nil {
		d.Close()
		return err
	}
	return d.Close()
}

func fileSHA256(path string) (string, error) {
	f, err := os.Open(path)
	if err != nil {
		return "", err
	}
	defer f.Close()
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return "", err
	}
	return hex.EncodeToString(h.Sum(nil)), nil
}
