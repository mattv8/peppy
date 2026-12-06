package source

import (
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

const (
	testHash      = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	whatsappURL   = "https://github.com/mattv8/peppy-plugins#whatsapp"
	keyFileName   = "keys/peppy-plugins.pub"
	fileEntryJSON = `{"file":"whatsapp.zip","sha256":"` + testHash + `"}`
	urlEntryJSON  = `{"id":"pro.peppy.whatsapp","url":"` + whatsappURL + `","publisherKey":"` + keyFileName + `","network":"whatsapp"}`
)

// makeDir creates the given files (relative to a new temp dir) with placeholder content.
func makeDir(t *testing.T, files ...string) string {
	t.Helper()
	dir := t.TempDir()
	for _, f := range files {
		p := filepath.Join(dir, f)
		if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte("x"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return dir
}

func writeConfig(t *testing.T, dir, body string) string {
	t.Helper()
	path := filepath.Join(dir, "plugins.json")
	if err := os.WriteFile(path, []byte(body), 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

func config(plugins ...string) string {
	return `{"schema":1,"plugins":[` + strings.Join(plugins, ",") + `]}`
}

// urlEntry builds a url source JSON object with the required members.
func urlEntry(id, link, network, pubKey string) string {
	return `{"id":"` + id + `","url":"` + link + `","publisherKey":"` + pubKey + `","network":"` + network + `"}`
}

func TestLoadConfigMissingFileIsEmpty(t *testing.T) {
	dir := t.TempDir()
	cfg, err := LoadConfig(filepath.Join(dir, "plugins.json"), dir)
	if err != nil {
		t.Fatalf("missing file: %v", err)
	}
	if len(cfg.Plugins) != 0 {
		t.Fatalf("missing file: got %d plugins", len(cfg.Plugins))
	}
}

func TestLoadConfigAcceptsMixedSources(t *testing.T) {
	dir := makeDir(t, "whatsapp.zip", keyFileName)
	body := config(fileEntryJSON, urlEntryJSON)
	cfg, err := LoadConfig(writeConfig(t, dir, body), dir)
	if err != nil {
		t.Fatalf("LoadConfig: %v", err)
	}
	if len(cfg.Plugins) != 2 {
		t.Fatalf("got %d plugins, want 2", len(cfg.Plugins))
	}
	if cfg.Plugins[0].IsURL() || !cfg.Plugins[1].IsURL() {
		t.Fatalf("IsURL mismatch: %+v", cfg.Plugins)
	}
	if cfg.Plugins[1].Network != "whatsapp" {
		t.Fatalf("network = %q, want whatsapp", cfg.Plugins[1].Network)
	}
}

func TestLoadConfigRules(t *testing.T) {
	const pubKeyOnly = "keys/peppy-plugins.pub"
	cases := []struct {
		name    string
		files   []string
		body    string
		wantErr bool
	}{
		{"file entry", []string{"whatsapp.zip"}, config(fileEntryJSON), false},
		{"url entry with updates off and pin", []string{pubKeyOnly},
			config(`{"id":"a.b","url":"` + whatsappURL + `","publisherKey":"` + pubKeyOnly + `","network":"whatsapp","updates":"off","version":"1.2.3"}`), false},
		{"url entry with empty updates", []string{pubKeyOnly},
			config(`{"id":"a.b","url":"` + whatsappURL + `","publisherKey":"` + pubKeyOnly + `","network":"whatsapp","updates":""}`), false},
		{"empty plugins list", nil, `{"schema":1,"plugins":[]}`, false},
		{"unknown field", nil, `{"schema":1,"plugins":[],"extra":true}`, true},
		{"unknown plugin field", []string{"whatsapp.zip"},
			config(`{"file":"whatsapp.zip","sha256":"` + testHash + `","note":"x"}`), true},
		{"schema 2", nil, `{"schema":2,"plugins":[]}`, true},
		{"schema missing", nil, `{"plugins":[]}`, true},
		{"trailing junk", nil, `{"schema":1,"plugins":[]} x`, true},
		{"not json", nil, `schema 1`, true},
		{"file with url fields", []string{"whatsapp.zip"},
			config(`{"file":"whatsapp.zip","sha256":"` + testHash + `","id":"a.b"}`), true},
		{"file with network", []string{"whatsapp.zip"},
			config(`{"file":"whatsapp.zip","sha256":"` + testHash + `","network":"whatsapp"}`), true},
		{"file with uppercase hash", []string{"whatsapp.zip"},
			config(`{"file":"whatsapp.zip","sha256":"` + strings.ToUpper(testHash) + `"}`), true},
		{"file with short hash", []string{"whatsapp.zip"},
			config(`{"file":"whatsapp.zip","sha256":"abcd"}`), true},
		{"file missing from dir", nil, config(fileEntryJSON), true},
		{"file absolute", []string{"whatsapp.zip"},
			config(`{"file":"/etc/hosts","sha256":"` + testHash + `"}`), true},
		{"file dot dot", []string{"x/whatsapp.zip"},
			config(`{"file":"x/../whatsapp.zip","sha256":"` + testHash + `"}`), true},
		{"file backslash", []string{`a\b.zip`},
			config(`{"file":"a\\b.zip","sha256":"` + testHash + `"}`), true},
		{"file is a directory", []string{"whatsapp.zip/inner"},
			config(`{"file":"whatsapp.zip","sha256":"` + testHash + `"}`), true},
		{"url entry with file fields", []string{pubKeyOnly},
			config(`{"id":"a.b","url":"` + whatsappURL + `","publisherKey":"` + pubKeyOnly + `","network":"whatsapp","file":"x.zip"}`), true},
		{"url entry missing id", []string{pubKeyOnly},
			config(`{"url":"` + whatsappURL + `","publisherKey":"` + pubKeyOnly + `","network":"whatsapp"}`), true},
		{"url entry id with slash", []string{pubKeyOnly},
			config(urlEntry("a/b", whatsappURL, "whatsapp", pubKeyOnly)), true},
		{"url entry id too long", []string{pubKeyOnly},
			config(urlEntry(strings.Repeat("a", 129), whatsappURL, "whatsapp", pubKeyOnly)), true},
		{"url entry bad link", []string{pubKeyOnly},
			config(urlEntry("a.b", "http://github.com/mattv8/peppy-plugins#whatsapp", "whatsapp", pubKeyOnly)), true},
		{"url entry with explicit port", []string{pubKeyOnly},
			config(urlEntry("a.b", "https://github.com:8443/mattv8/peppy-plugins#whatsapp", "whatsapp", pubKeyOnly)), true},
		{"url entry missing network", []string{pubKeyOnly},
			config(`{"id":"a.b","url":"` + whatsappURL + `","publisherKey":"` + pubKeyOnly + `"}`), true},
		{"url entry network uppercase", []string{pubKeyOnly},
			config(urlEntry("a.b", whatsappURL, "WhatsApp", pubKeyOnly)), true},
		{"url entry network too long", []string{pubKeyOnly},
			config(urlEntry("a.b", whatsappURL, strings.Repeat("a", 33), pubKeyOnly)), true},
		{"url entry network with slash", []string{pubKeyOnly},
			config(urlEntry("a.b", whatsappURL, "a/b", pubKeyOnly)), true},
		{"url entry missing publisherKey", nil,
			config(`{"id":"a.b","url":"` + whatsappURL + `","network":"whatsapp"}`), true},
		{"url entry publisherKey missing", nil, config(urlEntryJSON), true},
		{"url entry bad updates", []string{pubKeyOnly},
			config(`{"id":"a.b","url":"` + whatsappURL + `","publisherKey":"` + pubKeyOnly + `","network":"whatsapp","updates":"daily"}`), true},
		{"url entry version 1.0", []string{pubKeyOnly},
			config(`{"id":"a.b","url":"` + whatsappURL + `","publisherKey":"` + pubKeyOnly + `","network":"whatsapp","version":"1.0"}`), true},
		{"url entry version with suffix", []string{pubKeyOnly},
			config(`{"id":"a.b","url":"` + whatsappURL + `","publisherKey":"` + pubKeyOnly + `","network":"whatsapp","version":"1.0.0-rc1"}`), true},
		{"duplicate ids", []string{pubKeyOnly},
			config(urlEntryJSON, urlEntry("pro.peppy.whatsapp", "https://github.com/other/repo#chat", "chat", pubKeyOnly)), true},
		{"same slug in two repos accepted", []string{pubKeyOnly},
			config(urlEntry("a.one", whatsappURL, "whatsapp", pubKeyOnly),
				urlEntry("a.two", "https://github.com/other/repo#whatsapp", "whatsapp-2", pubKeyOnly)), false},
		{"same full link twice rejected", []string{pubKeyOnly},
			config(urlEntry("a.one", whatsappURL, "whatsapp", pubKeyOnly),
				urlEntry("a.two", "https://github.com/MATTV8/peppy-plugins.git#whatsapp", "chat", pubKeyOnly)), true},
		{"duplicate networks rejected", []string{pubKeyOnly},
			config(urlEntry("a.one", whatsappURL, "whatsapp", pubKeyOnly),
				urlEntry("a.two", "https://github.com/other/repo#chat", "whatsapp", pubKeyOnly)), true},
		{"duplicate files", []string{"whatsapp.zip"},
			config(fileEntryJSON, fileEntryJSON), true},
		{"too many plugins", []string{"whatsapp.zip"},
			config(repeat(fileEntryJSON, 17)...), true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			dir := makeDir(t, tc.files...)
			if tc.name == "file is a directory" {
				if err := os.MkdirAll(filepath.Join(dir, "whatsapp.zip"), 0o755); err != nil {
					t.Fatal(err)
				}
			}
			_, err := LoadConfig(writeConfig(t, dir, tc.body), dir)
			if (err != nil) != tc.wantErr {
				t.Fatalf("LoadConfig error = %v, wantErr %v", err, tc.wantErr)
			}
		})
	}
}

// repeat returns n copies of s, for building oversized fixtures.
func repeat(s string, n int) []string {
	out := make([]string, n)
	for i := range out {
		out[i] = s
	}
	return out
}

func TestLoadConfigRejectsOversizedFile(t *testing.T) {
	dir := makeDir(t)
	body := strings.Repeat(" ", maxConfigBytes) + `{"schema":1,"plugins":[]}`
	if _, err := LoadConfig(writeConfig(t, dir, body), dir); err == nil {
		t.Fatal("oversized plugins.json accepted")
	}
}

func TestLoadConfigRefusesSymlinkedKey(t *testing.T) {
	dir := makeDir(t, "real.pub")
	if err := os.Symlink(filepath.Join(dir, "real.pub"), filepath.Join(dir, "link.pub")); err != nil {
		t.Skipf("symlinks unavailable: %v", err)
	}
	body := config(urlEntry("a.b", whatsappURL, "whatsapp", "link.pub"))
	if _, err := LoadConfig(writeConfig(t, dir, body), dir); err == nil {
		t.Fatal("symlinked publisherKey accepted")
	}
}

func TestLoadConfigRefusesParentDirSymlink(t *testing.T) {
	dir := makeDir(t, "real-keys/peppy-plugins.pub", "real-files/whatsapp.zip")
	if err := os.Symlink(filepath.Join(dir, "real-keys"), filepath.Join(dir, "keys")); err != nil {
		t.Skipf("symlinks unavailable: %v", err)
	}
	if _, err := LoadConfig(writeConfig(t, dir, config(urlEntryJSON)), dir); err == nil {
		t.Fatal("publisherKey through a symlinked parent directory accepted")
	}
	// A symlinked parent of the package file is refused too.
	if err := os.Symlink(filepath.Join(dir, "real-files"), filepath.Join(dir, "files")); err != nil {
		t.Fatal(err)
	}
	body := config(`{"file":"files/whatsapp.zip","sha256":"` + testHash + `"}`)
	if _, err := LoadConfig(writeConfig(t, dir, body), dir); err == nil {
		t.Fatal("file through a symlinked parent directory accepted")
	}
}

func TestLoadConfigRefusesNonRegularFinalComponent(t *testing.T) {
	dir := makeDir(t)
	if err := os.Mkdir(filepath.Join(dir, "dir-as-file"), 0o755); err != nil {
		t.Fatal(err)
	}
	body := config(`{"file":"dir-as-file","sha256":"` + testHash + `"}`)
	if _, err := LoadConfig(writeConfig(t, dir, body), dir); err == nil {
		t.Fatal("directory accepted as package file")
	}
}

func TestLoadConfigRefusesSymlinkedFile(t *testing.T) {
	dir := makeDir(t, "real.zip")
	if err := os.Symlink(filepath.Join(dir, "real.zip"), filepath.Join(dir, "whatsapp.zip")); err != nil {
		t.Skipf("symlinks unavailable: %v", err)
	}
	if _, err := LoadConfig(writeConfig(t, dir, config(fileEntryJSON)), dir); err == nil {
		t.Fatal("symlinked package file accepted")
	}
}

func TestParseLinkAccepts(t *testing.T) {
	cases := map[string]Link{
		"https://github.com/mattv8/peppy-plugins#whatsapp":     {"mattv8", "peppy-plugins", "whatsapp"},
		"https://github.com/mattv8/peppy-plugins.git#whatsapp": {"mattv8", "peppy-plugins", "whatsapp"},
		"https://github.com/a.b_c-d/x-1.2#p-1":                 {"a.b_c-d", "x-1.2", "p-1"},
	}
	for in, want := range cases {
		got, err := ParseLink(in)
		if err != nil {
			t.Errorf("ParseLink(%q): %v", in, err)
			continue
		}
		if got != want {
			t.Errorf("ParseLink(%q) = %+v, want %+v", in, got, want)
		}
	}
}

func TestParseLinkRejects(t *testing.T) {
	long := strings.Repeat("a", 101)
	pkgLong := "a" + strings.Repeat("a", 64)
	bad := []string{
		"http://github.com/a/b#p",
		"https://gitlab.com/a/b#p",
		"https://github.com.evil.com/a/b#p",
		"https://user@github.com/a/b#p",
		"https://github.com:443/a/b#p",
		"https://github.com/a/b/c#p",
		"https://github.com/a/b?x=1#p",
		"https://github.com/a/b#p?x",
		"https://github.com/a/b",
		"https://github.com/a/b#",
		"https://github.com/a/b#Whatsapp",
		"https://github.com/a/b#1p",
		"https://github.com/a/b#p/q",
		"https://github.com/a/b#p#q",
		"https://github.com/a/b#" + pkgLong,
		"https://github.com/" + long + "/b#p",
		"https://github.com/a/" + long + "#p",
		"https://github.com/a/.git#p",
		"https://github.com/../b#p",
		"https://github.com/./b#p",
		"https://github.com/a/#p",
		"https://github.com/a#p",
		"https://github.com/a b/c#p",
		" https://github.com/a/b#p",
	}
	for _, in := range bad {
		if _, err := ParseLink(in); err == nil {
			t.Errorf("ParseLink(%q) accepted", in)
		}
	}
}

func TestLinkTag(t *testing.T) {
	if got := (Link{Package: "whatsapp"}).Tag("1.2.0"); got != "whatsapp-v1.2.0" {
		t.Fatalf("Tag = %q", got)
	}
}

func TestErrSkipIsSentinel(t *testing.T) {
	if !errors.Is(transportError(errors.New("boom")), ErrSkip) {
		t.Fatal("transportError does not wrap ErrSkip")
	}
}
