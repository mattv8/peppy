package pkg

import (
	"archive/zip"
	"bytes"
	"encoding/json"
	"io"
	"regexp"
	"slices"
	"unicode/utf8"

	"github.com/mattv8/peppy/services/connector/bridge/network"
)

var versionPattern = regexp.MustCompile(`^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$`)

// networkDoc mirrors server/peppy-network.json. Unknown fields are rejected while decoding.
type networkDoc struct {
	Schema    int                   `json:"schema"`
	ID        string                `json:"id"`
	Version   string                `json:"version"`
	PluginAPI int                   `json:"pluginApi"`
	Network   string                `json:"network"`
	Programs  map[string]programDoc `json:"programs"`
}

type programDoc struct {
	Path   string `json:"path"`
	SHA256 string `json:"sha256"`
}

// platforms lists the program keys a package may carry.
var platforms = []string{"linux/amd64", "linux/arm64"}

// readNetworkManifest decodes and validates server/peppy-network.json.
func readNetworkManifest(entries map[string]*zip.File) (Manifest, error) {
	f, ok := entries[networkManifestName]
	if !ok {
		return Manifest{}, badf("missing server/peppy-network.json")
	}
	raw, err := readEntry(f, maxManifestBytes)
	if err != nil {
		return Manifest{}, err
	}
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.DisallowUnknownFields()
	var doc networkDoc
	if err := dec.Decode(&doc); err != nil {
		return Manifest{}, badf("server/peppy-network.json: %v", err)
	}
	if err := dec.Decode(new(struct{})); err != io.EOF {
		return Manifest{}, badf("server/peppy-network.json: trailing data")
	}
	m, err := doc.validate()
	if err != nil {
		return Manifest{}, err
	}
	for platform, prog := range m.Programs {
		f, ok := entries[serverPrefix+prog.Path]
		if !ok || f.Mode().IsDir() {
			return Manifest{}, badf("program %s: %q is not a file in server/", platform, prog.Path)
		}
	}
	return m, nil
}

func (d networkDoc) validate() (Manifest, error) {
	if d.Schema != 1 {
		return Manifest{}, badf("unsupported schema %d", d.Schema)
	}
	if d.ID == "" || utf8.RuneCountInString(d.ID) > 128 {
		return Manifest{}, badf("id must have 1 to 128 characters")
	}
	if !versionPattern.MatchString(d.Version) {
		return Manifest{}, badf("version %q is not X.Y.Z", d.Version)
	}
	if d.PluginAPI < 1 {
		return Manifest{}, badf("pluginApi %d is invalid", d.PluginAPI)
	}
	if _, err := network.NewNetworkDescriptor(d.Network, "x", nil, false); err != nil {
		return Manifest{}, badf("network: %v", err)
	}
	if len(d.Programs) == 0 {
		return Manifest{}, badf("programs is empty")
	}
	programs := make(map[string]Program, len(d.Programs))
	for platform, prog := range d.Programs {
		if !slices.Contains(platforms, platform) {
			return Manifest{}, badf("unsupported program platform %q", platform)
		}
		if err := checkRelPath(prog.Path); err != nil {
			return Manifest{}, badf("program %s: %v", platform, err)
		}
		if !isLowerHex(prog.SHA256, 64) {
			return Manifest{}, badf("program %s: sha256 must be 64 lowercase hex characters", platform)
		}
		programs[platform] = Program{Path: prog.Path, SHA256: prog.SHA256}
	}
	return Manifest{
		Schema:    d.Schema,
		ID:        d.ID,
		Version:   d.Version,
		PluginAPI: d.PluginAPI,
		Network:   d.Network,
		Programs:  programs,
	}, nil
}

// checkDesktopManifest requires peppy-plugin.json, when present, to carry the same id and version.
func checkDesktopManifest(entries map[string]*zip.File, m Manifest) error {
	f, ok := entries[desktopManifestName]
	if !ok {
		return nil
	}
	raw, err := readEntry(f, maxManifestBytes)
	if err != nil {
		return err
	}
	var desktop struct {
		ID      string `json:"id"`
		Version string `json:"version"`
	}
	if err := json.Unmarshal(raw, &desktop); err != nil {
		return badf("%s: %v", desktopManifestName, err)
	}
	if desktop.ID != m.ID || desktop.Version != m.Version {
		return badf("%s id or version does not match server/peppy-network.json", desktopManifestName)
	}
	return nil
}
