// Package source reads the bridge's plugin sources (plugins.json) and fetches tagged
// plugin releases from GitHub. It enforces transport rules (HTTPS, allowed hosts,
// redirect limits, size limits) and the optional SHA-256 asset. Signatures and manifest
// binding are checked by the caller before anything is run.
package source

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"unicode/utf8"
)

// ErrSkip marks a failure to retry in a later round: network, rate limit or missing asset.
var ErrSkip = errors.New("plugin source: skip")

const (
	maxConfigBytes = 64 << 10
	maxPlugins     = 16
	maxIDLength    = 128
	configSchema   = 1
)

// Entry is one plugin source from plugins.json. A file source sets File and SHA256;
// a url source sets the other fields.
type Entry struct {
	File   string `json:"file,omitempty"`
	SHA256 string `json:"sha256,omitempty"`

	ID           string `json:"id,omitempty"`
	URL          string `json:"url,omitempty"`
	PublisherKey string `json:"publisherKey,omitempty"`
	// Network is the network this url plugin serves. Required for url entries; the operator
	// declares it, so a signed manifest alone never chooses the network. File entries must not set it.
	Network string `json:"network,omitempty"`
	Updates string `json:"updates,omitempty"` // "auto" (default) or "off"
	Version string `json:"version,omitempty"` // optional pin for the first install
}

// Config is the parsed plugins.json.
type Config struct{ Plugins []Entry }

// IsURL reports whether the entry is a url source.
func (e Entry) IsURL() bool { return e.URL != "" }

type fileConfig struct {
	Schema  int     `json:"schema"`
	Plugins []Entry `json:"plugins"`
}

// LoadConfig parses plugins.json (spec §5). A missing file returns an empty Config and nil.
// Relative paths are resolved against pluginDir and must name regular files, not symlinks.
func LoadConfig(path, pluginDir string) (Config, error) {
	data, err := readLimited(path, maxConfigBytes)
	if errors.Is(err, fs.ErrNotExist) {
		return Config{}, nil
	}
	if err != nil {
		return Config{}, fmt.Errorf("plugins file: %w", err)
	}
	var raw fileConfig
	if err := decodeStrict(data, &raw); err != nil {
		return Config{}, fmt.Errorf("plugins file: %w", err)
	}
	if raw.Schema != configSchema {
		return Config{}, fmt.Errorf("plugins file: unsupported schema %d", raw.Schema)
	}
	if len(raw.Plugins) > maxPlugins {
		return Config{}, fmt.Errorf("plugins file: more than %d plugins", maxPlugins)
	}
	ids := map[string]bool{}
	links := map[string]bool{}
	networks := map[string]bool{}
	files := map[string]bool{}
	for i, e := range raw.Plugins {
		if err := checkEntry(e, pluginDir); err != nil {
			return Config{}, fmt.Errorf("plugins file: plugin %d: %w", i, err)
		}
		if !e.IsURL() {
			name := filepath.Clean(e.File)
			if files[name] {
				return Config{}, fmt.Errorf("plugins file: plugin %d: duplicate file %q", i, e.File)
			}
			files[name] = true
			continue
		}
		link, err := ParseLink(e.URL) // checkEntry has validated the link
		if err != nil {
			return Config{}, fmt.Errorf("plugins file: plugin %d: %w", i, err)
		}
		if ids[e.ID] {
			return Config{}, fmt.Errorf("plugins file: plugin %d: duplicate id %q", i, e.ID)
		}
		key := link.key()
		if links[key] {
			return Config{}, fmt.Errorf("plugins file: plugin %d: duplicate link %q", i, e.URL)
		}
		if networks[e.Network] {
			return Config{}, fmt.Errorf("plugins file: plugin %d: duplicate network %q", i, e.Network)
		}
		ids[e.ID] = true
		links[key] = true
		networks[e.Network] = true
	}
	return Config{Plugins: raw.Plugins}, nil
}

func checkEntry(e Entry, pluginDir string) error {
	if e.IsURL() {
		return checkURLEntry(e, pluginDir)
	}
	return checkFileEntry(e, pluginDir)
}

func checkFileEntry(e Entry, pluginDir string) error {
	if e.ID != "" || e.PublisherKey != "" || e.Updates != "" || e.Version != "" || e.Network != "" {
		return errors.New("file source cannot set url fields (its network comes from the package)")
	}
	if !isLowerHex64(e.SHA256) {
		return errors.New("file source needs a lowercase 64-hex sha256")
	}
	if err := checkRegularFile(pluginDir, e.File); err != nil {
		return fmt.Errorf("file: %w", err)
	}
	return nil
}

func checkURLEntry(e Entry, pluginDir string) error {
	if e.File != "" || e.SHA256 != "" {
		return errors.New("url source cannot set file fields")
	}
	if e.ID == "" || utf8.RuneCountInString(e.ID) > maxIDLength {
		return fmt.Errorf("id must be 1 to %d characters", maxIDLength)
	}
	if e.ID == "." || e.ID == ".." || strings.ContainsAny(e.ID, `/\`) {
		return fmt.Errorf("id %q must be a plain name", e.ID)
	}
	if _, err := ParseLink(e.URL); err != nil {
		return err
	}
	if !networkPattern.MatchString(e.Network) {
		return fmt.Errorf("url source needs network matching [a-z0-9-]{1,32}, got %q", e.Network)
	}
	if e.PublisherKey == "" {
		return errors.New("url source needs publisherKey")
	}
	if err := checkRegularFile(pluginDir, e.PublisherKey); err != nil {
		return fmt.Errorf("publisherKey: %w", err)
	}
	switch e.Updates {
	case "", "auto", "off":
	default:
		return fmt.Errorf("updates must be auto or off, not %q", e.Updates)
	}
	if e.Version != "" && !validVersion(e.Version) {
		return fmt.Errorf("version %q is not X.Y.Z", e.Version)
	}
	return nil
}

// checkRegularFile accepts only a relative path inside pluginDir whose every component
// below pluginDir is a real directory (no symlink at any level), ending in a regular file.
func checkRegularFile(pluginDir, rel string) error {
	if !validRelPath(rel) {
		return fmt.Errorf("%q must be a relative path without .. or backslashes", rel)
	}
	parts := strings.Split(rel, "/")
	cur := pluginDir
	for i, part := range parts {
		cur = filepath.Join(cur, part)
		info, err := os.Lstat(cur)
		if err != nil {
			return err
		}
		if info.Mode()&fs.ModeSymlink != 0 {
			return fmt.Errorf("%q passes through a symlink", rel)
		}
		if i == len(parts)-1 {
			if !info.Mode().IsRegular() {
				return fmt.Errorf("%q must be a regular file", rel)
			}
		} else if !info.IsDir() {
			return fmt.Errorf("%q has a non-directory component", rel)
		}
	}
	return nil
}

func validRelPath(p string) bool {
	if p == "" || strings.HasPrefix(p, "/") || filepath.IsAbs(p) || strings.ContainsRune(p, '\\') {
		return false
	}
	for _, seg := range strings.Split(p, "/") {
		if seg == ".." {
			return false
		}
	}
	return true
}

func isLowerHex64(s string) bool {
	if len(s) != 64 {
		return false
	}
	for _, c := range s {
		if !(c >= '0' && c <= '9' || c >= 'a' && c <= 'f') {
			return false
		}
	}
	return true
}

// Link is a parsed GitHub plugin link: https://github.com/<owner>/<repo>[.git]#<package>.
type Link struct{ Owner, Repo, Package string }

var (
	namePattern    = regexp.MustCompile(`^[A-Za-z0-9._-]{1,100}$`)
	packagePattern = regexp.MustCompile(`^[a-z][a-z0-9-]{0,63}$`)
)

const linkPrefix = "https://github.com/"

// ParseLink accepts exactly https://github.com/<owner>/<repo>[.git]#<package>.
func ParseLink(s string) (Link, error) {
	bad := fmt.Errorf("plugin link %q: want https://github.com/<owner>/<repo>#<package>", s)
	rest, ok := strings.CutPrefix(s, linkPrefix)
	if !ok {
		return Link{}, bad
	}
	repoPath, pkg, ok := strings.Cut(rest, "#")
	if !ok || !packagePattern.MatchString(pkg) {
		return Link{}, bad
	}
	owner, repo, ok := strings.Cut(repoPath, "/")
	if !ok {
		return Link{}, bad
	}
	repo = strings.TrimSuffix(repo, ".git")
	if !validName(owner) || !validName(repo) {
		return Link{}, bad
	}
	return Link{Owner: owner, Repo: repo, Package: pkg}, nil
}

func validName(s string) bool {
	return namePattern.MatchString(s) && s != "." && s != ".."
}

// Tag returns the release tag for a version: "<package>-v<version>".
func (l Link) Tag(version string) string { return l.Package + "-v" + version }

// key identifies a link for duplicate detection. GitHub owner and repo names are
// case-insensitive; the same package slug in two different repos is a different source.
func (l Link) key() string {
	return strings.ToLower(l.Owner) + "/" + strings.ToLower(l.Repo) + "#" + l.Package
}
