package source

import (
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"time"
)

const (
	maxStateBytes  = 64 << 10
	maxBadVersions = 64
	maxStateExits  = 16
	dlPrefix       = ".dl-"
)

// networkPattern is the network id rule (checkNetworkID in the network package).
var networkPattern = regexp.MustCompile(`^[a-z0-9-]{1,32}$`)

// State is a plugin's source.json. It is a cache that can constrain admission (major, floor,
// network) but never replaces signature verification.
type State struct {
	Current    string `json:"current"`
	LastGood   string `json:"lastGood"`
	HighestRun string `json:"highestRun"`
	// BaseMajor is nil until a major is chosen; 0 is a real major.
	BaseMajor *int `json:"baseMajor"`
	// Network is the network the plugin served before; "" until known.
	Network string      `json:"network"`
	Bad     []string    `json:"bad"`
	Exits   []time.Time `json:"exits"`
}

// LoadState reads source.json. A missing file returns a zero State and nil. A corrupt or
// invalid file returns a zero State and an error to log.
func LoadState(path string) (State, error) {
	data, err := readLimited(path, maxStateBytes)
	if errors.Is(err, fs.ErrNotExist) {
		return State{}, nil
	}
	if err != nil {
		return State{}, fmt.Errorf("plugin state: %w", err)
	}
	var s State
	if err := decodeStrict(data, &s); err != nil {
		return State{}, fmt.Errorf("plugin state %s: %w", path, err)
	}
	if err := s.check(); err != nil {
		return State{}, fmt.Errorf("plugin state %s: %w", path, err)
	}
	return s, nil
}

func (s State) check() error {
	for _, v := range []string{s.Current, s.LastGood, s.HighestRun} {
		if v != "" && !validVersion(v) {
			return fmt.Errorf("version %q is not X.Y.Z", v)
		}
	}
	if s.BaseMajor != nil && *s.BaseMajor < 0 {
		return errors.New("negative baseMajor")
	}
	if s.Network != "" && !networkPattern.MatchString(s.Network) {
		return fmt.Errorf("network %q is not a network id", s.Network)
	}
	if len(s.Bad) > maxBadVersions {
		return fmt.Errorf("more than %d bad versions", maxBadVersions)
	}
	for _, v := range s.Bad {
		if !validVersion(v) {
			return fmt.Errorf("bad version %q is not X.Y.Z", v)
		}
	}
	if len(s.Exits) > maxStateExits {
		return fmt.Errorf("more than %d exits", maxStateExits)
	}
	return nil
}

// SaveState validates s and writes source.json atomically with mode 0600.
func SaveState(path string, s State) error {
	if err := s.check(); err != nil {
		return err
	}
	data, err := json.MarshalIndent(s, "", "  ")
	if err != nil {
		return err
	}
	return writeAtomic(path, append(data, '\n'))
}

// Prune removes version directories in dir that are not named in keep, and every leftover
// download directory (.dl-*). Other entries are left alone. A missing dir is not an error.
// Callers must not run it while a download is in flight.
func Prune(dir string, keep []string) error {
	entries, err := os.ReadDir(dir)
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	for _, e := range entries {
		name := e.Name()
		stale := strings.HasPrefix(name, dlPrefix) || (validVersion(name) && !slices.Contains(keep, name))
		if !stale {
			continue
		}
		if err := os.RemoveAll(filepath.Join(dir, name)); err != nil {
			return err
		}
	}
	return nil
}
