package pkg

import (
	"archive/zip"
	"fmt"
	"io"
	"io/fs"
	"strings"
	"unicode/utf8"
)

// Path limits, enforced before any case folding or prefix tracking.
const (
	maxPathBytes    = 1024
	maxPathSegments = 32
)

// checkEntries validates the entries of a structurally scanned archive and returns them by exact
// name. Case-colliding paths are rejected per segment through a path tree, including implied
// directories, so the work is linear in the total name length.
func checkEntries(files []*zip.File) (map[string]*zip.File, error) {
	if len(files) > MaxEntries {
		return nil, badf("archive has more than %d entries", MaxEntries)
	}
	byName := make(map[string]*zip.File, len(files))
	seen := make(map[string]bool, len(files))
	tree := newPathTree()
	var serverTotal uint64
	for _, f := range files {
		body, dir, err := checkEntry(f)
		if err != nil {
			return nil, err
		}
		key := strings.ToLower(body)
		if seen[key] {
			return nil, badf("duplicate or case-colliding entry %q", f.Name)
		}
		seen[key] = true
		byName[f.Name] = f
		if err := tree.insert(body, !dir); err != nil {
			return nil, err
		}
		if !dir && strings.HasPrefix(body, serverPrefix) {
			if f.UncompressedSize64 > MaxServerFile {
				return nil, badf("server file %q is larger than %d bytes", f.Name, MaxServerFile)
			}
			serverTotal += f.UncompressedSize64
			if serverTotal > MaxServerUnpacked {
				return nil, badf("server/ is larger than %d bytes unpacked", MaxServerUnpacked)
			}
		}
	}
	if err := tree.checkNoChildOfFile(); err != nil {
		return nil, err
	}
	return byName, nil
}

// pathTree is a trie over path segments. A node is keyed by its parent and the lowercase segment,
// and keeps the first spelling it saw, so two spellings of one segment under one parent collide.
type pathTree struct {
	ids    map[pathKey]int
	names  []string // exact spelling per node; node 0 is the root
	parent []int
	isFile []bool
}

type pathKey struct {
	parent int
	folded string
}

func newPathTree() *pathTree {
	return &pathTree{
		ids:    make(map[pathKey]int),
		names:  []string{""},
		parent: []int{-1},
		isFile: []bool{false},
	}
}

// insert adds every segment of body, marking the last one as a file when file is set.
func (t *pathTree) insert(body string, file bool) error {
	node := 0
	for _, seg := range strings.Split(body, "/") {
		key := pathKey{parent: node, folded: strings.ToLower(seg)}
		id, ok := t.ids[key]
		if !ok {
			id = len(t.names)
			t.ids[key] = id
			t.names = append(t.names, seg)
			t.parent = append(t.parent, node)
			t.isFile = append(t.isFile, false)
		} else if t.names[id] != seg {
			return badf("paths %q and %q differ only by case", body, t.names[id])
		}
		node = id
	}
	if file {
		t.isFile[node] = true
	}
	return nil
}

// checkNoChildOfFile rejects any entry that lies below a file.
func (t *pathTree) checkNoChildOfFile() error {
	for id := 1; id < len(t.names); id++ {
		if p := t.parent[id]; p > 0 && t.isFile[p] {
			return badf("entry %q is inside a file", t.names[id])
		}
	}
	return nil
}

// checkEntry validates one entry and returns its name without a trailing slash and whether it is
// a directory.
func checkEntry(f *zip.File) (string, bool, error) {
	if len(f.Name) > maxPathBytes {
		return "", false, badf("entry name is longer than %d bytes", maxPathBytes)
	}
	if strings.Count(strings.TrimSuffix(f.Name, "/"), "/")+1 > maxPathSegments {
		return "", false, badf("entry %q has more than %d path segments", f.Name, maxPathSegments)
	}
	body, dir, err := splitName(f.Name)
	if err != nil {
		return "", false, err
	}
	mode := f.Mode()
	if mode.Type()&^fs.ModeDir != 0 {
		return "", false, badf("entry %q is not a regular file or directory", f.Name)
	}
	if mode.IsDir() != dir {
		return "", false, badf("entry %q mode disagrees with its name", f.Name)
	}
	if f.Flags&flagEncrypted != 0 {
		return "", false, badf("entry %q is encrypted", f.Name)
	}
	if f.Method != zip.Store && f.Method != zip.Deflate {
		return "", false, badf("entry %q uses an unsupported method %d", f.Name, f.Method)
	}
	return body, dir, nil
}

// splitName strips one trailing slash from a directory name and checks the rest as a path.
func splitName(name string) (string, bool, error) {
	dir := strings.HasSuffix(name, "/")
	body := strings.TrimSuffix(name, "/")
	if err := checkRelPath(body); err != nil {
		return "", false, badf("entry %q: %v", name, err)
	}
	return body, dir, nil
}

// checkRelPath requires a non-empty relative slash path of valid UTF-8 without backslashes,
// control characters, or empty, "." or ".." segments. It returns a plain error for the caller to
// wrap.
func checkRelPath(p string) error {
	if p == "" || strings.HasPrefix(p, "/") {
		return fmt.Errorf("path %q is empty or absolute", p)
	}
	if !utf8.ValidString(p) {
		return fmt.Errorf("path %q is not valid UTF-8", p)
	}
	if strings.ContainsRune(p, '\\') {
		return fmt.Errorf("path %q contains a backslash", p)
	}
	for _, r := range p {
		if r < 0x20 || r == 0x7f {
			return fmt.Errorf("path %q contains a control character", p)
		}
	}
	for _, seg := range strings.Split(p, "/") {
		if seg == "" || seg == "." || seg == ".." {
			return fmt.Errorf("path %q has an invalid segment", p)
		}
	}
	return nil
}

// readEntry returns the contents of f, failing if they exceed limit bytes. Every failure is a
// content failure: the archive bytes are in memory, so a read error comes from the data itself.
func readEntry(f *zip.File, limit int64) ([]byte, error) {
	if f.UncompressedSize64 > uint64(limit) {
		return nil, badf("%s is larger than %d bytes", f.Name, limit)
	}
	rc, err := f.Open()
	if err != nil {
		return nil, badf("%s: %v", f.Name, err)
	}
	defer rc.Close()
	data, err := io.ReadAll(io.LimitReader(rc, limit+1))
	if err != nil {
		return nil, badf("%s: %v", f.Name, err)
	}
	if int64(len(data)) > limit {
		return nil, badf("%s is larger than %d bytes", f.Name, limit)
	}
	return data, nil
}
