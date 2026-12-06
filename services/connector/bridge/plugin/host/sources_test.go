package host

import (
	"archive/zip"
	"bytes"
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"debug/elf"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/plugin/pkg"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/source"
)

const (
	srcTestID   = "pro.peppy.whatsapp"
	srcTestLink = "https://github.com/acme/plugins#whatsapp"
	srcTestRepo = "/repos/acme/plugins/releases"
)

var srcCtx = context.Background()

func srcMust(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}

// srcWantPrefix fails unless err is non-nil and its text starts with prefix ("bad: ", "skip: ", …).
func srcWantPrefix(t *testing.T, err error, prefix string) {
	t.Helper()
	if err == nil || !strings.HasPrefix(err.Error(), prefix) {
		t.Fatalf("error = %v; want prefix %q", err, prefix)
	}
}

func srcNewKey(t *testing.T) *ecdsa.PrivateKey {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	srcMust(t, err)
	return key
}

// srcPkgOpts are the server manifest fields of a test package.
type srcPkgOpts struct {
	id, version, network string
	api                  int
}

func srcGood(version string) srcPkgOpts {
	return srcPkgOpts{id: srcTestID, version: version, network: "whatsapp", api: 1}
}

// srcBuildPackage returns a valid combined package (server/ only) for both Linux platforms.
func srcBuildPackage(t *testing.T, o srcPkgOpts) []byte {
	t.Helper()
	programs := map[string]any{}
	binaries := map[string][]byte{}
	for arch, machine := range map[string]elf.Machine{"amd64": elf.EM_X86_64, "arm64": elf.EM_AARCH64} {
		prog := make([]byte, 64)
		copy(prog, "\x7fELF")
		prog[4], prog[5], prog[6] = byte(elf.ELFCLASS64), byte(elf.ELFDATA2LSB), byte(elf.EV_CURRENT)
		binary.LittleEndian.PutUint16(prog[16:], uint16(elf.ET_EXEC))
		binary.LittleEndian.PutUint16(prog[18:], uint16(machine))
		binary.LittleEndian.PutUint32(prog[20:], uint32(elf.EV_CURRENT))
		binary.LittleEndian.PutUint64(prog[24:], 0x400078)
		binary.LittleEndian.PutUint64(prog[32:], 64)
		binary.LittleEndian.PutUint16(prog[52:], 64)
		binary.LittleEndian.PutUint16(prog[54:], 56)
		binary.LittleEndian.PutUint16(prog[56:], 1)
		ph := make([]byte, 56)
		binary.LittleEndian.PutUint32(ph[0:], uint32(elf.PT_LOAD))
		binary.LittleEndian.PutUint32(ph[4:], uint32(elf.PF_R|elf.PF_X))
		binary.LittleEndian.PutUint64(ph[16:], 0x400000)
		binary.LittleEndian.PutUint64(ph[24:], 0x400000)
		binary.LittleEndian.PutUint64(ph[32:], uint64(120+len(o.version)))
		binary.LittleEndian.PutUint64(ph[40:], uint64(120+len(o.version)))
		binary.LittleEndian.PutUint64(ph[48:], 4096)
		prog = append(prog, ph...)
		prog = append(prog, o.version...)
		binaries[arch] = prog
		sum := sha256.Sum256(prog)
		programs["linux/"+arch] = map[string]any{
			"path":   "bin/linux-" + arch + "/prog",
			"sha256": hex.EncodeToString(sum[:]),
		}
	}
	manifest, err := json.Marshal(map[string]any{
		"schema":    1,
		"id":        o.id,
		"version":   o.version,
		"pluginApi": o.api,
		"network":   o.network,
		"programs":  programs,
	})
	srcMust(t, err)
	files := []struct {
		name string
		data []byte
	}{
		{"server/", nil},
		{"server/peppy-network.json", manifest},
		{"server/bin/linux-amd64/prog", binaries["amd64"]},
		{"server/bin/linux-arm64/prog", binaries["arm64"]},
	}
	var buf bytes.Buffer
	w := zip.NewWriter(&buf)
	for _, f := range files {
		fw, err := w.Create(f.name)
		srcMust(t, err)
		_, err = fw.Write(f.data)
		srcMust(t, err)
	}
	srcMust(t, w.Close())
	return buf.Bytes()
}

// srcSign returns the .sig file for z: base64 of the ASN.1 DER signature, plus a newline.
func srcSign(t *testing.T, key *ecdsa.PrivateKey, z []byte) []byte {
	t.Helper()
	sum := sha256.Sum256(z)
	der, err := ecdsa.SignASN1(rand.Reader, key, sum[:])
	srcMust(t, err)
	return []byte(base64.StdEncoding.EncodeToString(der) + "\n")
}

// srcHub is a fake GitHub release API and asset host over TLS.
type srcHub struct {
	srv  *httptest.Server
	mu   sync.Mutex
	down bool
	tags map[string]srcAssets
}

type srcAssets struct{ zip, sig []byte }

func newSrcHub(t *testing.T) *srcHub {
	t.Helper()
	h := &srcHub{tags: map[string]srcAssets{}}
	h.srv = httptest.NewTLSServer(h)
	t.Cleanup(h.srv.Close)
	return h
}

func (h *srcHub) publish(tag string, z, sig []byte) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.tags[tag] = srcAssets{zip: z, sig: sig}
}

func (h *srcHub) remove(tag string) {
	h.mu.Lock()
	defer h.mu.Unlock()
	delete(h.tags, tag)
}

func (h *srcHub) setDown(down bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.down = down
}

func (h *srcHub) ServeHTTP(w http.ResponseWriter, req *http.Request) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.down {
		http.Error(w, "down", http.StatusInternalServerError)
		return
	}
	switch {
	case req.URL.Path == srcTestRepo:
		docs := []map[string]any{}
		for tag := range h.tags {
			docs = append(docs, h.releaseDoc(tag))
		}
		srcWriteJSON(w, docs)
	case strings.HasPrefix(req.URL.Path, srcTestRepo+"/tags/"):
		tag := strings.TrimPrefix(req.URL.Path, srcTestRepo+"/tags/")
		if _, ok := h.tags[tag]; !ok {
			http.NotFound(w, req)
			return
		}
		srcWriteJSON(w, h.releaseDoc(tag))
	case strings.HasPrefix(req.URL.Path, "/assets/"):
		tag, name, _ := strings.Cut(strings.TrimPrefix(req.URL.Path, "/assets/"), "/")
		assets, ok := h.tags[tag]
		switch {
		case !ok:
			http.NotFound(w, req)
		case name == "whatsapp.zip":
			_, _ = w.Write(assets.zip)
		case name == "whatsapp.zip.sig":
			_, _ = w.Write(assets.sig)
		default:
			http.NotFound(w, req)
		}
	default:
		http.NotFound(w, req)
	}
}

func (h *srcHub) releaseDoc(tag string) map[string]any {
	base := h.srv.URL + "/assets/" + tag + "/"
	return map[string]any{
		"tag_name":   tag,
		"draft":      false,
		"prerelease": false,
		"assets": []map[string]string{
			{"name": "whatsapp.zip", "browser_download_url": base + "whatsapp.zip"},
			{"name": "whatsapp.zip.sig", "browser_download_url": base + "whatsapp.zip.sig"},
		},
	}
}

func srcWriteJSON(w http.ResponseWriter, v any) {
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(v)
}

// srcRig holds one plugin's folders, its signing key, the fake hub and a fake clock.
type srcRig struct {
	t         *testing.T
	key       *ecdsa.PrivateKey
	pluginDir string
	stateDir  string
	hub       *srcHub
	client    *source.Client
	now       time.Time
	probeErr  error
	probed    []string
	// probeEnter and probeGo, when set, park the probe so a test can interleave another call.
	probeEnter chan struct{}
	probeGo    chan struct{}
	logMu      sync.Mutex
	logs       []string
}

func newSrcRig(t *testing.T) *srcRig {
	t.Helper()
	key := srcNewKey(t)
	r := &srcRig{
		t:         t,
		key:       key,
		pluginDir: t.TempDir(),
		stateDir:  filepath.Join(t.TempDir(), "plugins", srcTestID),
		hub:       newSrcHub(t),
		now:       time.Date(2026, 12, 5, 12, 0, 0, 0, time.UTC),
	}
	r.client = source.NewClient(source.ClientOptions{
		HTTPClient:   r.hub.srv.Client(),
		APIBase:      r.hub.srv.URL,
		AllowedHosts: []string{"127.0.0.1"},
	})
	der, err := x509.MarshalPKIXPublicKey(&key.PublicKey)
	srcMust(t, err)
	srcMust(t, os.MkdirAll(filepath.Join(r.pluginDir, "keys"), 0o700))
	pemBytes := pem.EncodeToMemory(&pem.Block{Type: "PUBLIC KEY", Bytes: der})
	srcMust(t, os.WriteFile(filepath.Join(r.pluginDir, "keys", "pub.pem"), pemBytes, 0o600))
	return r
}

// publish puts a package under the tag for tagVersion and signs it with the rig's key.
func (r *srcRig) publish(tagVersion string, o srcPkgOpts) {
	r.t.Helper()
	z := srcBuildPackage(r.t, o)
	r.hub.publish("whatsapp-v"+tagVersion, z, srcSign(r.t, r.key, z))
}

func (r *srcRig) publishGood(version string) {
	r.t.Helper()
	r.publish(version, srcGood(version))
}

func (r *srcRig) entry() source.Entry {
	return source.Entry{
		ID:           srcTestID,
		URL:          srcTestLink,
		PublisherKey: "keys/pub.pem",
		Network:      "whatsapp",
		Updates:      "auto",
	}
}

func (r *srcRig) runProbe(_ context.Context, rel Release) error {
	r.probed = append(r.probed, rel.Version)
	if r.probeEnter != nil {
		r.probeEnter <- struct{}{}
		<-r.probeGo
	}
	return r.probeErr
}

// logf records each log line, so a test can assert on what the host would see.
func (r *srcRig) logf(format string, args ...any) {
	r.logMu.Lock()
	r.logs = append(r.logs, fmt.Sprintf(format, args...))
	r.logMu.Unlock()
	r.t.Logf(format, args...)
}

func (r *srcRig) logText() string {
	r.logMu.Lock()
	defer r.logMu.Unlock()
	return strings.Join(r.logs, "\n")
}

// open returns a URLSource on this rig's state folder. Each call is a fresh instance (a restart).
func (r *srcRig) open(e source.Entry) *URLSource {
	r.t.Helper()
	u, err := NewURLSource(URLOptions{
		Entry:     e,
		PluginDir: r.pluginDir,
		StateDir:  r.stateDir,
		Client:    r.client,
		Probe:     r.runProbe,
		Now:       func() time.Time { return r.now },
		Logf:      r.logf,
	})
	srcMust(r.t, err)
	return u
}

// srcFailPublish makes the next publish fail, as a full disk or a failed rename would.
func srcFailPublish(t *testing.T) {
	t.Helper()
	prev := publishFn
	publishFn = func(string, string, string) (string, error) {
		return "", errors.New("publish refused")
	}
	t.Cleanup(func() { publishFn = prev })
}

func (r *srcRig) advance(d time.Duration) {
	r.now = r.now.Add(d)
}

// hubDown makes every request to the fake GitHub fail, as when the network is unavailable.
func (r *srcRig) hubDown(down bool) {
	r.hub.setDown(down)
}

// startSession runs Current, Activated and SessionStarted, as a boot does.
func (r *srcRig) startSession(u *URLSource) Release {
	r.t.Helper()
	rel, err := u.Current(srcCtx)
	srcMust(r.t, err)
	u.Activated(rel)
	u.SessionStarted()
	return rel
}

// promoteLastGood runs the running release for ten minutes, so Tick promotes it.
func (r *srcRig) promoteLastGood(u *URLSource) {
	r.t.Helper()
	u.Launched()
	u.SessionStarted()
	r.advance(10 * time.Minute)
	u.Tick()
}

func (r *srcRig) cachedDir(v string) string {
	return filepath.Join(r.stateDir, "packages", v)
}

func (r *srcRig) cachedZip(v string) string {
	return filepath.Join(r.cachedDir(v), "package.zip")
}

func srcFileExists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}

func srcMajor(s source.State) int {
	if s.BaseMajor == nil {
		return -1
	}
	return *s.BaseMajor
}

// srcStaged returns the staged version and whether it is a rollback ("" when nothing is staged).
func srcStaged(u *URLSource) (string, bool) {
	u.mu.Lock()
	defer u.mu.Unlock()
	if u.staged == nil {
		return "", false
	}
	return u.staged.rel.Version, u.staged.rollback
}

func TestResolveFileAcceptsPinnedPackage(t *testing.T) {
	dir := t.TempDir()
	z := srcBuildPackage(t, srcGood("1.0.0"))
	name := "whatsapp.zip"
	srcMust(t, os.WriteFile(filepath.Join(dir, name), z, 0o600))
	sum := sha256.Sum256(z)
	e := source.Entry{File: name, SHA256: hex.EncodeToString(sum[:])}

	rel, err := ResolveFile(e, dir)
	srcMust(t, err)
	if rel.PluginID != srcTestID || rel.Version != "1.0.0" || rel.Network != "whatsapp" {
		t.Fatalf("release = %+v", rel)
	}
	if !filepath.IsAbs(rel.Archive) || rel.Pin.SHA256 != e.SHA256 {
		t.Fatalf("archive or pin = %q %+v", rel.Archive, rel.Pin)
	}
}

func TestResolveFileRejectsWrongPin(t *testing.T) {
	dir := t.TempDir()
	z := srcBuildPackage(t, srcGood("1.0.0"))
	srcMust(t, os.WriteFile(filepath.Join(dir, "whatsapp.zip"), z, 0o600))
	e := source.Entry{File: "whatsapp.zip", SHA256: strings.Repeat("0", 64)}

	if _, err := ResolveFile(e, dir); !errors.Is(err, pkg.ErrUnauthenticated) || errors.Is(err, pkg.ErrBad) {
		t.Fatalf("wrong pin: %v; want ErrUnauthenticated and not ErrBad", err)
	}
}

func TestResolveFileRefusesUnsupportedAPI(t *testing.T) {
	dir := t.TempDir()
	o := srcGood("1.0.0")
	o.api = 2
	z := srcBuildPackage(t, o)
	srcMust(t, os.WriteFile(filepath.Join(dir, "whatsapp.zip"), z, 0o600))
	sum := sha256.Sum256(z)
	e := source.Entry{File: "whatsapp.zip", SHA256: hex.EncodeToString(sum[:])}

	if _, err := ResolveFile(e, dir); !errors.Is(err, pkg.ErrSkip) {
		t.Fatalf("unsupported pluginApi: %v", err)
	}
}

func TestSourceFirstInstallPicksNewest(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	r.publishGood("1.1.0")
	u := r.open(r.entry())

	rel, err := u.Current(srcCtx)
	srcMust(t, err)
	if rel.Version != "1.1.0" || rel.Network != "whatsapp" || rel.PluginID != srcTestID {
		t.Fatalf("release = %+v", rel)
	}
	if m := srcMajor(u.snapshot()); m != -1 {
		t.Fatalf("baseMajor before activation = %d, want unset", m)
	}
	u.Activated(rel)
	if m := srcMajor(u.snapshot()); m != 1 {
		t.Fatalf("baseMajor after activation = %d", m)
	}
}

func TestSourceFirstInstallPinnedByTag(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	r.publishGood("1.1.0")
	e := r.entry()
	e.Version = "1.0.0"
	u := r.open(e)

	rel, err := u.Current(srcCtx)
	srcMust(t, err)
	if rel.Version != "1.0.0" {
		t.Fatalf("pinned install = %s", rel.Version)
	}
}

func TestSourceFirstInstallOfflineSkips(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	r.hub.setDown(true)
	u := r.open(r.entry())

	_, err := u.Current(srcCtx)
	if !errors.Is(err, source.ErrSkip) {
		t.Fatalf("offline first install: %v", err)
	}
	srcWantPrefix(t, err, "skip: ")
	if s := u.snapshot(); len(s.Bad) != 0 {
		t.Fatalf("offline must not mark bad: %v", s.Bad)
	}
}

func TestSourceFirstInstallUnauthenticatedDownloadIsSkippedNotBad(t *testing.T) {
	r := newSrcRig(t)
	z := srcBuildPackage(t, srcGood("1.0.0"))
	r.hub.publish("whatsapp-v1.0.0", z, srcSign(t, srcNewKey(t), z))
	u := r.open(r.entry())

	_, err := u.Current(srcCtx)
	srcWantPrefix(t, err, "skip: ")
	if !errors.Is(err, source.ErrSkip) || !errors.Is(err, pkg.ErrUnauthenticated) {
		t.Fatalf("unauthenticated download must be a skip wrapping ErrUnauthenticated: %v", err)
	}
	if s := u.snapshot(); len(s.Bad) != 0 {
		t.Fatalf("unauthenticated download marked bad: %v", s.Bad)
	}
	if srcFileExists(r.cachedDir("1.0.0")) {
		t.Fatal("unauthenticated package was published")
	}
}

func TestSourceFirstInstallBindsToConfiguredNetwork(t *testing.T) {
	r := newSrcRig(t)
	r.publish("1.0.0", srcPkgOpts{id: srcTestID, version: "1.0.0", network: "discord", api: 1})
	u := r.open(r.entry())

	_, err := u.Current(srcCtx)
	srcWantPrefix(t, err, "bad: ")
	if !errors.Is(err, pkg.ErrBad) {
		t.Fatalf("other network: %v", err)
	}
	if s := u.snapshot(); !slices.Contains(s.Bad, "1.0.0") {
		t.Fatalf("bad = %v", s.Bad)
	}
}

func TestSourceConfiguredNetworkMustMatchPersistedNetwork(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	r.startSession(r.open(r.entry()))

	e := r.entry()
	e.Network = "discord"
	_, err := NewURLSource(URLOptions{
		Entry: e, PluginDir: r.pluginDir, StateDir: r.stateDir, Client: r.client, Logf: t.Logf,
	})
	if err == nil || !strings.Contains(err.Error(), "network") {
		t.Fatalf("changed network: err = %v", err)
	}
}

func TestSourceFlippedDownloadIsSkippedThenInstallsGoodAsset(t *testing.T) {
	flips := map[string]func(z, sig []byte){
		"package byte":   func(z, _ []byte) { z[len(z)/2] ^= 0xff },
		"signature byte": func(_, sig []byte) { sig[len(sig)/3] ^= 0x01 },
	}
	for name, flip := range flips {
		t.Run(name, func(t *testing.T) {
			r := newSrcRig(t)
			z := srcBuildPackage(t, srcGood("1.0.0"))
			sig := srcSign(t, r.key, z)
			flip(z, sig)
			r.hub.publish("whatsapp-v1.0.0", z, sig)
			u := r.open(r.entry())

			_, err := u.Current(srcCtx)
			srcWantPrefix(t, err, "skip: ")
			if !errors.Is(err, pkg.ErrUnauthenticated) || errors.Is(err, pkg.ErrBad) {
				t.Fatalf("flipped %s: %v", name, err)
			}
			if s := u.snapshot(); len(s.Bad) != 0 {
				t.Fatalf("flipped download marked bad: %v", s.Bad)
			}
			r.publishGood("1.0.0")
			got, err := u.Current(srcCtx)
			srcMust(t, err)
			if got.Version != "1.0.0" {
				t.Fatalf("next round installed %s", got.Version)
			}
		})
	}
}

func TestSourceTamperedCopyIsDeletedAndRefetchedByTag(t *testing.T) {
	setup := func(t *testing.T) *srcRig {
		r := newSrcRig(t)
		r.publishGood("1.0.0")
		u := r.open(r.entry())
		r.startSession(u)
		r.promoteLastGood(u)
		r.publishGood("1.1.0")
		staged, ok, err := u.Check(srcCtx)
		srcMust(t, err)
		if !ok {
			t.Fatal("1.1.0 not staged")
		}
		u.Activated(staged)
		u.SessionStarted()
		data, err := os.ReadFile(r.cachedZip("1.1.0"))
		srcMust(t, err)
		data[len(data)/2] ^= 0xff
		srcMust(t, os.WriteFile(r.cachedZip("1.1.0"), data, 0o600))
		return r
	}

	t.Run("re-fetched while the hub is up", func(t *testing.T) {
		r := setup(t)
		restarted := r.open(r.entry())
		got, err := restarted.Current(srcCtx)
		srcMust(t, err)
		if got.Version != "1.1.0" {
			t.Fatalf("current = %s, want 1.1.0 re-fetched by tag", got.Version)
		}
		if s := restarted.snapshot(); len(s.Bad) != 0 {
			t.Fatalf("tampered copy banned the version: %v", s.Bad)
		}
		if !srcFileExists(r.cachedZip("1.1.0")) {
			t.Fatal("re-fetched copy was not published")
		}
	})

	t.Run("offline falls back to the intact last good", func(t *testing.T) {
		r := setup(t)
		r.hubDown(true)
		restarted := r.open(r.entry())
		got, err := restarted.Current(srcCtx)
		srcMust(t, err)
		if got.Version != "1.0.0" {
			t.Fatalf("offline current = %s, want last good 1.0.0", got.Version)
		}
		if s := restarted.snapshot(); len(s.Bad) != 0 {
			t.Fatalf("tampered copy banned the version: %v", s.Bad)
		}
	})
}

func TestSourceUnreadableStateIsNotReset(t *testing.T) {
	setup := func(t *testing.T) (*srcRig, string) {
		r := newSrcRig(t)
		r.publishGood("1.0.0")
		r.startSession(r.open(r.entry()))
		statePath := filepath.Join(r.stateDir, "source.json")
		srcMust(t, os.Remove(statePath))
		return r, statePath
	}

	t.Run("state path is a directory", func(t *testing.T) {
		r, statePath := setup(t)
		srcMust(t, os.Mkdir(statePath, 0o700))
		_, err := NewURLSource(URLOptions{
			Entry: r.entry(), PluginDir: r.pluginDir, StateDir: r.stateDir, Client: r.client, Logf: t.Logf,
		})
		if err == nil {
			t.Fatal("unreadable state accepted")
		}
		if info, err := os.Stat(statePath); err != nil || !info.IsDir() {
			t.Fatal("state path was replaced")
		}
		if !srcFileExists(r.cachedZip("1.0.0")) {
			t.Fatal("cache was touched")
		}
	})

	t.Run("mode 000 for non-root", func(t *testing.T) {
		if os.Geteuid() == 0 {
			t.Skip("root reads mode-000 files; the directory case covers the same path")
		}
		r, statePath := setup(t)
		r.startSession(r.open(r.entry()))
		before, err := os.ReadFile(statePath)
		srcMust(t, err)
		srcMust(t, os.Chmod(statePath, 0))
		t.Cleanup(func() { _ = os.Chmod(statePath, 0o600) })
		_, err = NewURLSource(URLOptions{
			Entry: r.entry(), PluginDir: r.pluginDir, StateDir: r.stateDir, Client: r.client, Logf: t.Logf,
		})
		if err == nil {
			t.Fatal("unreadable state accepted")
		}
		srcMust(t, os.Chmod(statePath, 0o600))
		after, err := os.ReadFile(statePath)
		srcMust(t, err)
		if string(before) != string(after) {
			t.Fatal("state was reset")
		}
	})
}

func TestSourceMissingStateRecoversCachedVersionIgnoringPin(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	r.publishGood("1.2.0")
	e := r.entry()
	e.Version = "1.0.0"
	r.startSession(r.open(e))
	srcMust(t, os.Remove(filepath.Join(r.stateDir, "source.json")))

	e.Version = "1.2.0"
	restarted := r.open(e)
	got, err := restarted.Current(srcCtx)
	srcMust(t, err)
	if got.Version != "1.0.0" {
		t.Fatalf("recovered %s; the cached 1.0.0 must win over the pin", got.Version)
	}
	if s := restarted.snapshot(); s.Current != "1.0.0" || srcMajor(s) != 1 || s.HighestRun != "1.0.0" {
		t.Fatalf("recovered state = %+v", s)
	}
}

func TestSourceMissingStateNeverBootstrapsFromPin(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.2.0")
	srcMust(t, os.MkdirAll(r.cachedDir("0.9.0"), 0o700))
	srcMust(t, os.WriteFile(r.cachedZip("0.9.0"), []byte("garbage"), 0o600))
	srcMust(t, os.WriteFile(filepath.Join(r.cachedDir("0.9.0"), "package.zip.sig"), []byte("garbage"), 0o600))
	e := r.entry()
	e.Version = "1.2.0"
	u := r.open(e)

	_, err := u.Current(srcCtx)
	srcWantPrefix(t, err, "skip: ")
	if srcFileExists(r.cachedDir("1.2.0")) {
		t.Fatal("the pin was bootstrapped over missing state")
	}
	if srcFileExists(filepath.Join(r.stateDir, "source.json")) {
		t.Fatal("state was written while recovery failed")
	}
}

func TestSourceRestartRunsCacheWithServerDown(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	rel := r.startSession(u)
	r.promoteLastGood(u)

	r.hub.setDown(true)
	restarted := r.open(r.entry())
	got, err := restarted.Current(srcCtx)
	srcMust(t, err)
	if got.Version != rel.Version {
		t.Fatalf("cached version = %s", got.Version)
	}
}

func TestSourceIOErrorDuringCacheLoadDoesNotMarkBad(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	srcMust(t, os.Remove(r.cachedZip("1.0.0")))

	restarted := r.open(r.entry())
	got, err := restarted.Current(srcCtx)
	srcMust(t, err)
	if got.Version != "1.0.0" {
		t.Fatalf("recovered = %s", got.Version)
	}
	if s := restarted.snapshot(); len(s.Bad) != 0 {
		t.Fatalf("I/O error marked a version bad: %v", s.Bad)
	}
}

func TestSourceCachedFIFOIsAnErrorNotABlock(t *testing.T) {
	r := newSrcRig(t)
	u := r.open(r.entry())
	srcMust(t, os.MkdirAll(r.cachedDir("1.0.0"), 0o700))
	srcMust(t, syscall.Mkfifo(filepath.Join(r.cachedDir("1.0.0"), "package.zip.sig"), 0o600))

	done := make(chan error, 1)
	go func() {
		_, err := u.loadCached("1.0.0")
		done <- err
	}()
	select {
	case err := <-done:
		srcWantPrefix(t, err, "io: ")
		if errors.Is(err, pkg.ErrBad) {
			t.Fatalf("FIFO marked as bad content: %v", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("loading a FIFO blocked")
	}
}

func TestSourceUnauthenticatedDownloadIsNeverPublished(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	z := srcBuildPackage(t, srcGood("1.1.0"))
	r.hub.publish("whatsapp-v1.1.0", z, srcSign(t, srcNewKey(t), z))

	_, ok, err := u.Check(srcCtx)
	if ok {
		t.Fatal("unauthenticated release staged")
	}
	srcWantPrefix(t, err, "skip: ")
	entries, err := os.ReadDir(filepath.Join(r.stateDir, "packages"))
	srcMust(t, err)
	for _, e := range entries {
		if e.Name() != "1.0.0" {
			t.Fatalf("unexpected entry under packages/: %s", e.Name())
		}
	}
}

func TestSourceCheckStagesNewerSameMajor(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.publishGood("1.1.0")

	got, ok, err := u.Check(srcCtx)
	srcMust(t, err)
	if !ok || got.Version != "1.1.0" || got.Network != "whatsapp" {
		t.Fatalf("check = %+v, %v", got, ok)
	}
	if !slices.Equal(r.probed, []string{"1.1.0"}) {
		t.Fatalf("probed = %v", r.probed)
	}
	if v, rollback := srcStaged(u); v != "1.1.0" || rollback {
		t.Fatalf("staged = %q rollback=%v", v, rollback)
	}
}

func TestSourceCheckIgnoresOtherMajor(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.publishGood("2.0.0")

	if _, ok, err := u.Check(srcCtx); err != nil || ok {
		t.Fatalf("other major: ok=%v err=%v", ok, err)
	}
}

func TestSourceCheckIgnoresBelowHighestRun(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	u.Activated(Release{Version: "1.2.0", Network: "whatsapp"})
	u.Activated(Release{Version: "1.0.0", Network: "whatsapp"})
	r.publishGood("1.1.0")
	r.hub.remove("whatsapp-v1.0.0")

	if _, ok, err := u.Check(srcCtx); err != nil || ok {
		t.Fatalf("below highestRun: ok=%v err=%v", ok, err)
	}
}

func TestSourceCheckRejectsBadReleases(t *testing.T) {
	tests := []struct {
		name     string
		opts     srcPkgOpts
		probeErr error
		wantBad  bool
	}{
		{name: "manifest version differs from tag", opts: srcGood("1.1.5"), wantBad: true},
		{name: "id mismatch", opts: srcPkgOpts{id: "pro.peppy.other", version: "1.1.0", network: "whatsapp", api: 1}, wantBad: true},
		{name: "network change", opts: srcPkgOpts{id: srcTestID, version: "1.1.0", network: "discord", api: 1}, wantBad: true},
		{name: "plugin refused the probe", opts: srcGood("1.1.0"), probeErr: fmt.Errorf("init refused: %w", ErrPluginFailed), wantBad: true},
		{name: "probe failed for a local reason", opts: srcGood("1.1.0"), probeErr: errors.New("disk full")},
	}
	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			r := newSrcRig(t)
			r.publishGood("1.0.0")
			u := r.open(r.entry())
			r.startSession(u)
			r.publish("1.1.0", tt.opts)
			r.probeErr = tt.probeErr

			got, ok, err := u.Check(srcCtx)
			if err == nil || ok || got.Version != "" {
				t.Fatalf("check = %+v, %v, %v; want a failure", got, ok, err)
			}
			if tt.wantBad {
				srcWantPrefix(t, err, "bad: ")
				if s := u.snapshot(); !slices.Contains(s.Bad, "1.1.0") {
					t.Fatalf("bad = %v", s.Bad)
				}
				if srcFileExists(r.cachedDir("1.1.0")) {
					t.Fatal("bad package still on disk")
				}
			} else {
				srcWantPrefix(t, err, "io: ")
				if s := u.snapshot(); len(s.Bad) != 0 {
					t.Fatalf("local failure marked bad: %v", s.Bad)
				}
			}
			if v, _ := srcStaged(u); v != "" {
				t.Fatalf("failed release staged: %s", v)
			}
		})
	}
}

func TestSourceCheckOfflineSkips(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.publishGood("1.1.0")
	r.hub.setDown(true)

	_, ok, err := u.Check(srcCtx)
	if ok || !errors.Is(err, source.ErrSkip) {
		t.Fatalf("offline check: ok=%v err=%v", ok, err)
	}
	srcWantPrefix(t, err, "skip: ")
	if s := u.snapshot(); len(s.Bad) != 0 {
		t.Fatalf("offline check marked bad: %v", s.Bad)
	}
}

func TestSourceCheckUpdatesOffDoesNothing(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	e := r.entry()
	e.Updates = "off"
	u := r.open(e)
	r.startSession(u)
	r.publishGood("1.1.0")

	if _, ok, err := u.Check(srcCtx); ok || err != nil {
		t.Fatalf("updates off: ok=%v err=%v", ok, err)
	}
}

func TestSourceAutoUpdateIsRefusedOutOf0x(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("0.2.0")
	e := r.entry()
	e.Version = "0.2.0"
	u := r.open(e)
	r.startSession(u)
	if m := srcMajor(u.snapshot()); m != 0 {
		t.Fatalf("baseMajor = %d, want 0 (a real major)", m)
	}
	r.publishGood("1.0.0")

	if _, ok, err := u.Check(srcCtx); ok || err != nil {
		t.Fatalf("automatic update out of 0.x: ok=%v err=%v", ok, err)
	}
}

func TestSourceExplicitPinMovesOutOf0x(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("0.2.0")
	e := r.entry()
	e.Version = "0.2.0"
	u := r.open(e)
	r.startSession(u)
	r.publishGood("1.0.0")

	e.Version = "1.0.0"
	moved := r.open(e)
	got, err := moved.Current(srcCtx)
	srcMust(t, err)
	if got.Version != "1.0.0" {
		t.Fatalf("explicit move = %s", got.Version)
	}
	if m := srcMajor(moved.snapshot()); m != 0 {
		t.Fatalf("move committed before activation: baseMajor = %d", m)
	}
	moved.Activated(got)
	if m := srcMajor(moved.snapshot()); m != 1 {
		t.Fatalf("baseMajor after activation = %d", m)
	}
}

func TestSourceMajorMoveIsCommittedOnlyOnActivation(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.promoteLastGood(u)
	r.publishGood("2.0.0")

	e := r.entry()
	e.Version = "2.0.0"
	moved := r.open(e)
	got, err := moved.Current(srcCtx)
	srcMust(t, err)
	if got.Version != "2.0.0" {
		t.Fatalf("major move = %s", got.Version)
	}
	s := moved.snapshot()
	if srcMajor(s) != 1 || s.Current != "1.0.0" {
		t.Fatalf("move committed before boot: %+v", s)
	}
	moved.Activated(got)
	s = moved.snapshot()
	if srcMajor(s) != 2 || s.HighestRun != "2.0.0" || s.LastGood != "" {
		t.Fatalf("state after activation = %+v", s)
	}
}

func TestSourceFailedMajorMoveKeepsOldCacheAfterRestart(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.publishGood("2.0.0")

	e := r.entry()
	e.Version = "2.0.0"
	moved := r.open(e)
	got, err := moved.Current(srcCtx)
	srcMust(t, err)
	if got.Version != "2.0.0" {
		t.Fatalf("move = %s", got.Version)
	}
	rollback, ok := moved.Failed("2.0.0")
	if !ok || rollback.Version != "1.0.0" {
		t.Fatalf("failed move rollback = %+v, %v", rollback, ok)
	}

	restarted := r.open(e)
	got, err = restarted.Current(srcCtx)
	srcMust(t, err)
	if got.Version != "1.0.0" {
		t.Fatalf("after restart = %s, want the old cache", got.Version)
	}
	s := restarted.snapshot()
	if srcMajor(s) != 1 || s.Current != "1.0.0" || !slices.Contains(s.Bad, "2.0.0") {
		t.Fatalf("state after failed move = %+v", s)
	}
}

func TestSourceCacheLostRecoversCurrentByTagNotPin(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	r.publishGood("1.2.0")
	e := r.entry()
	e.Version = "1.2.0"
	u := r.open(e)
	r.startSession(u)

	srcMust(t, os.RemoveAll(filepath.Join(r.stateDir, "packages")))
	e.Version = "1.0.0"
	restarted := r.open(e)
	got, err := restarted.Current(srcCtx)
	srcMust(t, err)
	if got.Version != "1.2.0" {
		t.Fatalf("recovered %s; the installed 1.2.0 must come back, not the pin", got.Version)
	}
	if s := restarted.snapshot(); s.HighestRun != "1.2.0" {
		t.Fatalf("floor = %s", s.HighestRun)
	}
}

func TestSourceNetworkPersistsAcrossRestart(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)

	restarted := r.open(r.entry())
	if got := restarted.snapshot().Network; got != "whatsapp" {
		t.Fatalf("persisted network = %q", got)
	}
	r.publish("1.1.0", srcPkgOpts{id: srcTestID, version: "1.1.0", network: "discord", api: 1})
	_, ok, err := restarted.Check(srcCtx)
	if ok {
		t.Fatal("other-network release staged")
	}
	srcWantPrefix(t, err, "bad: ")
	if v, _ := srcStaged(restarted); v != "" {
		t.Fatalf("staged = %s", v)
	}
}

func TestSourceExplicitMoveToOtherNetworkIsBad(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.publish("2.0.0", srcPkgOpts{id: srcTestID, version: "2.0.0", network: "discord", api: 1})

	e := r.entry()
	e.Version = "2.0.0"
	moved := r.open(e)
	got, err := moved.Current(srcCtx)
	srcMust(t, err)
	if got.Version != "1.0.0" {
		t.Fatalf("after a bad move = %s, want the old cache", got.Version)
	}
	s := moved.snapshot()
	if !slices.Contains(s.Bad, "2.0.0") || srcMajor(s) != 1 {
		t.Fatalf("state = %+v", s)
	}
}

func TestSourceHealthPromotesLastGoodAfterTenMinutes(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)

	r.advance(9 * time.Minute)
	u.Tick()
	if s := u.snapshot(); s.LastGood != "" {
		t.Fatalf("promoted at 9 minutes: %q", s.LastGood)
	}
	r.advance(time.Minute)
	u.Tick()
	if s := u.snapshot(); s.LastGood != "1.0.0" {
		t.Fatalf("lastGood = %q", s.LastGood)
	}
}

func TestSourceLaunchedRestartsTheHealthClock(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)

	r.advance(9 * time.Minute)
	if _, ok := u.Exited(); ok {
		t.Fatal("one exit rolled back")
	}
	u.Launched()
	u.SessionStarted()
	r.advance(9 * time.Minute)
	u.Tick()
	if s := u.snapshot(); s.LastGood != "" {
		t.Fatalf("promoted 9 minutes after a relaunch: %q", s.LastGood)
	}
	r.advance(time.Minute)
	u.Tick()
	if s := u.snapshot(); s.LastGood != "1.0.0" {
		t.Fatalf("lastGood after ten continuous minutes = %q", s.LastGood)
	}
}

func TestSourcePruneKeepsCurrentLastGoodAndStaged(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.promoteLastGood(u)

	stray := r.cachedDir("0.9.0")
	srcMust(t, os.MkdirAll(stray, 0o700))
	u.Tick()
	if srcFileExists(stray) || !srcFileExists(r.cachedZip("1.0.0")) {
		t.Fatal("prune must remove only the stray version")
	}

	r.publishGood("1.1.0")
	if _, ok, err := u.Check(srcCtx); err != nil || !ok {
		t.Fatalf("check: ok=%v err=%v", ok, err)
	}
	srcMust(t, os.MkdirAll(stray, 0o700))
	u.Tick()
	if srcFileExists(stray) || !srcFileExists(r.cachedZip("1.1.0")) {
		t.Fatal("prune must keep the staged version and drop strays")
	}
}

// rollbackRig runs 1.1.0 with 1.0.0 as the promoted last good release.
func rollbackRig(t *testing.T) (*srcRig, *URLSource) {
	t.Helper()
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.promoteLastGood(u)

	r.publishGood("1.1.0")
	staged, ok, err := u.Check(srcCtx)
	srcMust(t, err)
	if !ok {
		t.Fatal("1.1.0 not staged")
	}
	u.Activated(staged)
	u.SessionStarted()
	return r, u
}

func TestSourceThreeExitsRollBackToLastGood(t *testing.T) {
	r, u := rollbackRig(t)

	for range 2 {
		if _, ok := u.Exited(); ok {
			t.Fatal("rolled back before the third exit")
		}
		r.advance(time.Minute)
	}
	got, ok := u.Exited()
	if !ok || got.Version != "1.0.0" {
		t.Fatalf("exited = %+v, %v; want last good 1.0.0", got, ok)
	}
	if !slices.Contains(u.snapshot().Bad, "1.1.0") {
		t.Fatalf("bad = %v", u.snapshot().Bad)
	}
	if u.Eligible("1.1.0") {
		t.Fatal("an unproven update is still eligible after the threshold")
	}
}

// A promoted (LastGood) version is never banned by exit count: three exits give no target, leave it
// eligible and keep its files, so the supervisor restarts it with backoff.
func TestSourceThreeExitsOnLastGoodAreNotBanned(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.promoteLastGood(u)

	var ok bool
	for range 3 {
		_, ok = u.Exited()
		r.advance(time.Minute)
	}
	if ok {
		t.Fatal("a rollback target was returned for a LastGood version")
	}
	if !u.Eligible("1.0.0") {
		t.Fatal("a LastGood version was banned by exit count")
	}
	if s := u.snapshot(); slices.Contains(s.Bad, "1.0.0") {
		t.Fatalf("bad = %v", s.Bad)
	}
	if !srcFileExists(r.cachedZip("1.0.0")) {
		t.Fatal("the LastGood package was removed")
	}
	if v, _ := srcStaged(u); v != "" {
		t.Fatalf("staged = %s", v)
	}
}

func TestSourceFailedLastGoodNotBanned(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.promoteLastGood(u)
	if _, ok := u.Failed("1.0.0"); ok || !u.Eligible("1.0.0") {
		t.Fatal("last good must remain eligible without rollback")
	}
}

func TestSourceFailedStagedLastGoodRemainsHeldUntilActivation(t *testing.T) {
	r, u := rollbackRig(t)
	var lastGood Release
	var ok bool
	for range 3 {
		lastGood, ok = u.Exited()
	}
	if !ok || lastGood.Version != "1.0.0" || u.Eligible("1.1.0") {
		t.Fatal("expected bad current and staged last good")
	}
	u.mu.Lock()
	u.inFlight = lastGood.Version
	u.mu.Unlock()
	if _, ok := u.Failed(lastGood.Version); ok {
		t.Fatal("failed last good must not return another rollback")
	}
	u.Tick()
	u.mu.Lock()
	held := u.inFlight == lastGood.Version
	u.mu.Unlock()
	if !held || !u.IsStaged(lastGood.Version) || !u.Eligible(lastGood.Version) || !srcFileExists(r.cachedZip(lastGood.Version)) {
		t.Fatal("failed last good must remain staged, held, eligible and cached")
	}
	u.Activated(lastGood)
	u.mu.Lock()
	held = u.inFlight != ""
	u.mu.Unlock()
	if held || u.IsStaged(lastGood.Version) {
		t.Fatal("activation did not settle last good")
	}
}

func TestSourceFailedRollbackCanBeSupersededByProbedUpdate(t *testing.T) {
	r, u := rollbackRig(t)
	var lastGood Release
	for range 3 {
		lastGood, _ = u.Exited()
	}
	u.mu.Lock()
	u.inFlight = lastGood.Version
	u.mu.Unlock()
	u.Failed(lastGood.Version)
	r.publishGood("1.2.0")
	update, ok, err := u.Check(srcCtx)
	if err != nil || !ok || update.Version != "1.2.0" {
		t.Fatalf("check = %+v, %v, %v", update, ok, err)
	}
	u.Tick()
	u.mu.Lock()
	held := u.inFlight
	u.mu.Unlock()
	if held != lastGood.Version || u.IsStaged(lastGood.Version) || !u.IsStaged(update.Version) ||
		!u.Eligible(lastGood.Version) || !srcFileExists(r.cachedZip(lastGood.Version)) {
		t.Fatal("probed update did not supersede failed rollback safely")
	}
}

func TestSourceAbandonedSupersedingUpdateRestoresRollback(t *testing.T) {
	r, u := rollbackRig(t)
	var lastGood Release
	for range 3 {
		lastGood, _ = u.Exited()
	}
	u.Failed(lastGood.Version)
	r.publishGood("1.2.0")
	update, ok, err := u.Check(srcCtx)
	if err != nil || !ok {
		t.Fatalf("check: %v %v", ok, err)
	}
	u.Tick()
	got, ok := u.Abandoned(update.Version)
	if !ok || got.Version != lastGood.Version || !u.IsStaged(lastGood.Version) {
		t.Fatalf("restored = %+v, %v", got, ok)
	}
	u.mu.Lock()
	failures := u.staged.failures
	u.mu.Unlock()
	if failures != 1 || !srcFileExists(r.cachedZip(lastGood.Version)) {
		t.Fatal("rollback failure count or cache not preserved")
	}
}

func TestSourceActivatedSupersedingUpdateClearsFallback(t *testing.T) {
	r, u := rollbackRig(t)
	var lastGood Release
	for range 3 {
		lastGood, _ = u.Exited()
	}
	u.Failed(lastGood.Version)
	r.publishGood("1.2.0")
	update, ok, err := u.Check(srcCtx)
	if err != nil || !ok {
		t.Fatalf("check: %v %v", ok, err)
	}
	u.Activated(update)
	if _, ok := u.Abandoned(update.Version); ok || u.IsStaged(lastGood.Version) {
		t.Fatal("activation retained fallback")
	}
}

func TestSourceColdBootUpdatesOffDoesNotFetchNewer(t *testing.T) {
	r, u := rollbackRig(t)
	for range 3 {
		u.Exited()
	}
	e := r.entry()
	e.Updates = "off"
	restarted := r.open(e)
	first, err := restarted.Current(srcCtx)
	srcMust(t, err)
	restarted.Failed(first.Version)
	r.publishGood("1.2.0")
	next, err := restarted.Current(srcCtx)
	srcMust(t, err)
	if next.Version != first.Version || srcFileExists(r.cachedZip("1.2.0")) {
		t.Fatalf("updates off: got %s", next.Version)
	}
}

func TestSourceAbandonedRollbackCanBeSuperseded(t *testing.T) {
	r, u := rollbackRig(t)
	var lastGood Release
	for range 3 {
		lastGood, _ = u.Exited()
	}
	u.mu.Lock()
	u.inFlight = lastGood.Version
	u.mu.Unlock()
	u.Abandoned(lastGood.Version)
	u.mu.Lock()
	held := u.inFlight == lastGood.Version
	failures := u.staged.failures
	u.mu.Unlock()
	if !held || !u.IsStaged(lastGood.Version) || failures != 1 {
		t.Fatal("local failure did not retain and count rollback")
	}
	r.publishGood("1.2.0")
	update, ok, err := u.Check(srcCtx)
	if err != nil || !ok || update.Version != "1.2.0" || u.IsStaged(lastGood.Version) {
		t.Fatalf("check = %+v, %v, %v", update, ok, err)
	}
	u.Tick()
	if !srcFileExists(r.cachedZip(lastGood.Version)) {
		t.Fatal("last good was pruned")
	}
}

func TestSourceColdBootFailureTriesNewerRelease(t *testing.T) {
	for _, newer := range []bool{false, true} {
		t.Run(fmt.Sprintf("newer=%t", newer), func(t *testing.T) {
			r, u := rollbackRig(t)
			for range 3 {
				u.Exited()
			}
			restarted := r.open(r.entry())
			first, err := restarted.Current(srcCtx)
			srcMust(t, err)
			if first.Version != "1.0.0" {
				t.Fatalf("first boot = %s", first.Version)
			}
			restarted.Failed(first.Version)
			if newer {
				r.publishGood("1.2.0")
			}
			next, err := restarted.Current(srcCtx)
			srcMust(t, err)
			want := "1.0.0"
			if newer {
				want = "1.2.0"
			}
			if next.Version != want || !restarted.Eligible(first.Version) {
				t.Fatalf("next boot = %s, want %s", next.Version, want)
			}
		})
	}
}

func TestSourceActivatedKeepsDifferentStage(t *testing.T) {
	r := newSrcRig(t)
	u := r.open(r.entry())
	u.stage(Release{Version: "1.0.0"}, true)
	u.inFlight = "1.0.0"
	u.Activated(Release{Version: "1.1.0"})
	if !u.IsStaged("1.0.0") || u.inFlight != "1.0.0" {
		t.Fatal("activation cleared a different candidate")
	}
}

func TestSourceRestoresInterruptedAside(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	aside, err := setAside(r.cachedDir("1.0.0"), u.packages)
	srcMust(t, err)
	u.Tick()
	if !srcFileExists(r.cachedZip("1.0.0")) || srcFileExists(aside) {
		t.Fatal("interrupted replacement not restored")
	}
}

func TestSourcePublishPreservesOldPairOnTransientReadError(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	sig := filepath.Join(r.cachedDir("1.0.0"), "package.zip.sig")
	srcMust(t, os.Remove(sig))
	srcMust(t, os.Mkdir(sig, 0o700))
	_, err := u.publish(srcCtx, t.TempDir(), "1.0.0", Release{})
	if err == nil || !srcFileExists(r.cachedZip("1.0.0")) {
		t.Fatal("transient error replaced the existing pair")
	}
}

func TestSourceProbeBadMarksVersion(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.publishGood("1.1.0")
	r.probeErr = fmt.Errorf("invalid program: %w", pkg.ErrBad)
	_, ok, err := u.Check(srcCtx)
	if ok || !errors.Is(err, pkg.ErrBad) || u.Eligible("1.1.0") {
		t.Fatalf("probe result: staged=%v err=%v", ok, err)
	}
}

func TestSourceRollbackSupersedesStagedUpdate(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.promoteLastGood(u)

	r.publishGood("1.1.0")
	staged, ok, err := u.Check(srcCtx)
	srcMust(t, err)
	if !ok {
		t.Fatal("1.1.0 not staged")
	}
	u.Activated(staged)
	u.SessionStarted()

	r.publishGood("1.2.0")
	if _, ok, err := u.Check(srcCtx); err != nil || !ok {
		t.Fatalf("1.2.0 not staged: ok=%v err=%v", ok, err)
	}
	if v, rollback := srcStaged(u); v != "1.2.0" || rollback {
		t.Fatalf("pending update = %q rollback=%v", v, rollback)
	}

	for range 2 {
		u.Exited()
		r.advance(time.Minute)
	}
	target, ok := u.Exited()
	if !ok || target.Version != "1.0.0" {
		t.Fatalf("rollback = %+v, %v", target, ok)
	}
	if v, rollback := srcStaged(u); v != "1.0.0" || !rollback {
		t.Fatalf("rollback must supersede the update: staged %q rollback=%v", v, rollback)
	}
	if _, ok, _ := u.Check(srcCtx); ok {
		t.Fatal("a check staged over a pending rollback")
	}

	u.Activated(target)
	if v, _ := srcStaged(u); v != "" {
		t.Fatalf("activation left a stage: %s", v)
	}
	if _, ok, err := u.Check(srcCtx); err != nil || !ok {
		t.Fatalf("the update could not be staged again: ok=%v err=%v", ok, err)
	}
	if v, rollback := srcStaged(u); v != "1.2.0" || rollback {
		t.Fatalf("restaged = %q rollback=%v", v, rollback)
	}
}

func TestSourceFailedReturnsLastGood(t *testing.T) {
	r, u := rollbackRig(t)

	got, ok := u.Failed("1.1.0")
	if !ok || got.Version != "1.0.0" {
		t.Fatalf("failed = %+v, %v; want last good 1.0.0", got, ok)
	}
	if srcFileExists(r.cachedDir("1.1.0")) {
		t.Fatal("failed version still on disk")
	}
	if !slices.Contains(u.snapshot().Bad, "1.1.0") {
		t.Fatalf("bad = %v", u.snapshot().Bad)
	}
}

func TestSourceStatePersistsAcrossInstances(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.promoteLastGood(u)

	s := r.open(r.entry()).snapshot()
	if s.Current != "1.0.0" || s.LastGood != "1.0.0" || srcMajor(s) != 1 || s.HighestRun != "1.0.0" {
		t.Fatalf("persisted state = %+v", s)
	}
}

func TestSourceStateWrittenToStateDir(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)

	data, err := os.ReadFile(filepath.Join(r.stateDir, "source.json"))
	srcMust(t, err)
	if !strings.Contains(string(data), fmt.Sprintf("%q", "1.0.0")) {
		t.Fatalf("source.json = %s", data)
	}
}

func TestSourceAbandonedStagedSwitchIsRetried(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.publishGood("1.1.0")
	if _, ok, err := u.Check(srcCtx); err != nil || !ok {
		t.Fatalf("1.1.0 not staged: ok=%v err=%v", ok, err)
	}

	// The host could not switch for a local reason.
	u.Abandoned("1.1.0")
	if v, _ := srcStaged(u); v != "" {
		t.Fatalf("abandoned candidate still staged: %s", v)
	}
	if s := u.snapshot(); len(s.Bad) != 0 {
		t.Fatalf("a local failure marked the version bad: %v", s.Bad)
	}
	if _, ok, err := u.Check(srcCtx); err != nil || !ok {
		t.Fatalf("the abandoned update was not offered again: ok=%v err=%v", ok, err)
	}
	if v, rollback := srcStaged(u); v != "1.1.0" || rollback {
		t.Fatalf("restaged = %q rollback=%v", v, rollback)
	}
}

func TestSourceColdStartInstallsNewestEligibleNotPin(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	r.publishGood("1.0.5")
	r.publishGood("1.1.0")
	e := r.entry()
	e.Version = "1.0.0"
	u := r.open(e)
	r.startSession(u)
	r.promoteLastGood(u)
	r.publishGood("1.1.0")
	staged, ok, err := u.Check(srcCtx)
	srcMust(t, err)
	if !ok {
		t.Fatal("1.1.0 not staged")
	}
	u.Activated(staged)
	u.SessionStarted()

	// Both the running and the last good release are now bad or gone.
	u.markBadAndRemove("1.1.0")
	u.markBadAndRemove("1.0.0")
	r.publishGood("1.2.0")

	e.Version = "1.0.5"
	restarted := r.open(e)
	got, err := restarted.Current(srcCtx)
	srcMust(t, err)
	if got.Version != "1.2.0" {
		t.Fatalf("cold start installed %s; want the newest eligible 1.2.0, never the pin", got.Version)
	}
}

func TestSourceTickKeepsInFlightCandidate(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.promoteLastGood(u)

	r.publishGood("2.0.0")
	e := r.entry()
	e.Version = "2.0.0"
	moved := r.open(e)
	got, err := moved.Current(srcCtx)
	srcMust(t, err)
	if got.Version != "2.0.0" {
		t.Fatalf("major move = %s", got.Version)
	}

	stray := r.cachedDir("0.9.0")
	srcMust(t, os.MkdirAll(stray, 0o700))
	moved.Tick()
	if !srcFileExists(r.cachedZip("2.0.0")) {
		t.Fatal("a prune removed the in-flight candidate before it was settled")
	}
	if srcFileExists(stray) {
		t.Fatal("a stray version survived the prune")
	}

	moved.Abandoned("2.0.0")
	moved.Tick()
	if srcFileExists(r.cachedDir("2.0.0")) {
		t.Fatal("a settled candidate that is no longer held was not pruned")
	}
}

func TestSourcePublishFailureRestoresTheOldPair(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.publishGood("1.1.0")
	if _, ok, err := u.Check(srcCtx); err != nil || !ok {
		t.Fatalf("1.1.0 not staged: ok=%v err=%v", ok, err)
	}
	u.Abandoned("1.1.0")

	// The existing 1.1.0 pair no longer verifies, so the new download must replace it.
	data, err := os.ReadFile(r.cachedZip("1.1.0"))
	srcMust(t, err)
	data[len(data)/2] ^= 0xff
	srcMust(t, os.WriteFile(r.cachedZip("1.1.0"), data, 0o600))
	before := append([]byte(nil), data...)

	srcFailPublish(t)
	_, ok, err := u.Check(srcCtx)
	if ok {
		t.Fatal("a failed publish staged a release")
	}
	srcWantPrefix(t, err, "io: ")

	after, err := os.ReadFile(r.cachedZip("1.1.0"))
	srcMust(t, err)
	if !bytes.Equal(before, after) {
		t.Fatal("the previous pair was not restored after a failed publish")
	}
	entries, err := os.ReadDir(filepath.Join(r.stateDir, "packages"))
	srcMust(t, err)
	for _, e := range entries {
		if strings.HasPrefix(e.Name(), asideprefix) {
			t.Fatalf("replacement leftover %s after a failed publish", e.Name())
		}
	}
}

func TestSourceVerifiedExistingPairIsKept(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.publishGood("1.1.0")
	if _, ok, err := u.Check(srcCtx); err != nil || !ok {
		t.Fatalf("1.1.0 not staged: ok=%v err=%v", ok, err)
	}
	u.Abandoned("1.1.0")
	before, err := os.ReadFile(r.cachedZip("1.1.0"))
	srcMust(t, err)

	// The existing pair verifies, so publishing must not even be attempted.
	srcFailPublish(t)
	if _, ok, err := u.Check(srcCtx); err != nil || !ok {
		t.Fatalf("verified pair not reused: ok=%v err=%v", ok, err)
	}
	after, err := os.ReadFile(r.cachedZip("1.1.0"))
	srcMust(t, err)
	if !bytes.Equal(before, after) {
		t.Fatal("the verified pair changed")
	}
}

func TestSourceSymlinkedVersionDirIsRefused(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)

	outside := filepath.Join(t.TempDir(), "elsewhere")
	srcMust(t, os.Rename(r.cachedDir("1.0.0"), outside))
	srcMust(t, os.Symlink(outside, r.cachedDir("1.0.0")))

	if _, err := u.loadCached("1.0.0"); err == nil || errors.Is(err, pkg.ErrBad) {
		t.Fatalf("symlinked version dir: err = %v", err)
	}
	if !srcFileExists(filepath.Join(outside, "package.zip")) {
		t.Fatal("the symlink target was touched")
	}

	restarted := r.open(r.entry())
	got, err := restarted.Current(srcCtx)
	srcMust(t, err)
	if got.Version != "1.0.0" {
		t.Fatalf("after refusing the link, current = %s", got.Version)
	}
}

func TestSourceProbePeerTextStaysOutOfLogs(t *testing.T) {
	r := newSrcRig(t)
	r.publishGood("1.0.0")
	u := r.open(r.entry())
	r.startSession(u)
	r.publishGood("1.1.0")
	r.probeErr = fmt.Errorf("\x1b[31mPEER-SECRET\u202e\u2028 %w", ErrPluginFailed)

	_, ok, err := u.Check(srcCtx)
	if ok {
		t.Fatal("a probe the plugin refused was staged")
	}
	srcWantPrefix(t, err, "bad: ")
	if strings.Contains(err.Error(), "PEER-SECRET") {
		t.Fatalf("peer text in the error: %v", err)
	}
	logs := r.logText()
	if strings.Contains(logs, "PEER-SECRET") {
		t.Fatal("peer text in the logs")
	}
	if strings.ContainsAny(logs, "\x1b\u202e\u2028") {
		t.Fatal("control or format characters in the logs")
	}
	if !strings.Contains(logs, "bad: plugin rejected the handshake") {
		t.Fatalf("the stable reason is missing from the logs:\n%s", logs)
	}
}

func TestSourceConcurrentCheckAndExitedRollbackWins(t *testing.T) {
	r, u := rollbackRig(t)
	r.publishGood("1.2.0")
	r.probeEnter = make(chan struct{})
	r.probeGo = make(chan struct{})

	done := make(chan error, 1)
	go func() {
		_, _, err := u.Check(srcCtx)
		done <- err
	}()
	<-r.probeEnter // the check has fetched 1.2.0 and is about to record it

	var target Release
	var ok bool
	for range 3 {
		target, ok = u.Exited()
		r.advance(time.Minute)
	}
	if !ok || target.Version != "1.0.0" {
		t.Fatalf("rollback = %+v, %v", target, ok)
	}

	r.probeGo <- struct{}{}
	if err := <-done; err != nil {
		t.Fatalf("check: %v", err)
	}
	if v, rollback := srcStaged(u); v != "1.0.0" || !rollback {
		t.Fatalf("the late check replaced the rollback: staged %q rollback=%v", v, rollback)
	}
}
