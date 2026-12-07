//go:build linux

package integration

import (
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/mattv8/peppy/services/connector/bridge/plugin/source"
)

const (
	fakeRepoPath  = "/repos/peppy-test/fake-plugins"
	fakeRepoURL   = "https://github.com/peppy-test/fake-plugins#fake"
	publisherPath = "keys/test.pub"
	// settleBoundary is longer than the boundary's two-minute cool-down; a test advances its clock
	// by it.
	settleBoundary = 3 * time.Minute
)

// hub is a TLS fake of the GitHub release API for the fake plugin repository. Releases are
// published per version; each carries a zip, a signature and a sha256 asset. The test-only client
// reaches it through source.ClientOptions.
type hub struct {
	srv *httptest.Server
	key *ecdsa.PrivateKey

	mu       sync.Mutex
	releases map[string]hubRelease
	sigGets  map[string]int
}

type hubRelease struct {
	zip, sig []byte
}

// releaseJSON and assetJSON are the parts of the GitHub release JSON the bridge reads.
type releaseJSON struct {
	TagName string      `json:"tag_name"`
	Assets  []assetJSON `json:"assets"`
}

type assetJSON struct {
	Name               string `json:"name"`
	BrowserDownloadURL string `json:"browser_download_url"`
}

// newHub starts the fake for the test and signs with a fresh P-256 key.
func newHub(t *testing.T) *hub {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	h := &hub{key: key, releases: map[string]hubRelease{}, sigGets: map[string]int{}}
	h.srv = httptest.NewTLSServer(http.HandlerFunc(h.serve))
	t.Cleanup(h.srv.Close)
	return h
}

// client returns the bridge's source client for this hub: its TLS trust and API base, and an
// allow-list naming the hub's host:port for the asset URLs.
func (h *hub) client() *source.Client {
	u, err := url.Parse(h.srv.URL)
	if err != nil {
		panic(err)
	}
	return source.NewClient(source.ClientOptions{
		HTTPClient:   h.srv.Client(),
		APIBase:      h.srv.URL,
		AllowedHosts: []string{u.Host},
	})
}

// publish makes version downloadable with a correct signature.
func (h *hub) publish(version string, zip []byte) {
	h.publishWithSig(version, zip, h.sign(zip))
}

// publishWithSig makes version downloadable with the given .sig asset.
func (h *hub) publishWithSig(version string, zip, sig []byte) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.releases[version] = hubRelease{zip: zip, sig: sig}
}

// sign returns the .sig asset for data: standard base64 of an ASN.1 ECDSA P-256 signature over the
// SHA-256 of data, with a trailing newline (spec §6).
func (h *hub) sign(data []byte) []byte {
	digest := sha256.Sum256(data)
	der, err := ecdsa.SignASN1(rand.Reader, h.key, digest[:])
	if err != nil {
		panic(err)
	}
	return []byte(base64.StdEncoding.EncodeToString(der) + "\n")
}

// sigFetches counts how many times the .sig asset of version was downloaded.
func (h *hub) sigFetches(version string) int {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.sigGets[version]
}

// serve answers the release list, the tag lookup and the asset downloads.
func (h *hub) serve(w http.ResponseWriter, r *http.Request) {
	h.mu.Lock()
	defer h.mu.Unlock()
	switch {
	case r.URL.Path == fakeRepoPath+"/releases":
		list := []releaseJSON{}
		for version := range h.releases {
			list = append(list, h.releaseFor(version))
		}
		writeJSON(w, list)
	case strings.HasPrefix(r.URL.Path, fakeRepoPath+"/releases/tags/fake-v"):
		version := strings.TrimPrefix(r.URL.Path, fakeRepoPath+"/releases/tags/fake-v")
		if _, ok := h.releases[version]; !ok {
			http.NotFound(w, r)
			return
		}
		writeJSON(w, h.releaseFor(version))
	case strings.HasPrefix(r.URL.Path, "/assets/"):
		h.asset(w, r, strings.TrimPrefix(r.URL.Path, "/assets/"))
	default:
		http.NotFound(w, r)
	}
}

// releaseFor builds the GitHub JSON of one published version.
func (h *hub) releaseFor(version string) releaseJSON {
	base := h.srv.URL + "/assets/" + version + "/"
	return releaseJSON{
		TagName: "fake-v" + version,
		Assets: []assetJSON{
			{Name: "fake.zip", BrowserDownloadURL: base + "fake.zip"},
			{Name: "fake.zip.sig", BrowserDownloadURL: base + "fake.zip.sig"},
			{Name: "fake.zip.sha256", BrowserDownloadURL: base + "fake.zip.sha256"},
		},
	}
}

// asset serves one file of a release; rest is "<version>/<name>".
func (h *hub) asset(w http.ResponseWriter, r *http.Request, rest string) {
	version, name, ok := strings.Cut(rest, "/")
	release, found := h.releases[version]
	if !ok || !found {
		http.NotFound(w, r)
		return
	}
	switch name {
	case "fake.zip":
		_, _ = w.Write(release.zip)
	case "fake.zip.sig":
		h.sigGets[version]++
		_, _ = w.Write(release.sig)
	case "fake.zip.sha256":
		sum := sha256.Sum256(release.zip)
		_, _ = w.Write([]byte(hex.EncodeToString(sum[:]) + "  fake.zip\n"))
	default:
		http.NotFound(w, r)
	}
}

func writeJSON(w http.ResponseWriter, v any) {
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(v)
}

// useHub points the bridge at the hub: the url plugins.json entry, its PEM publisher key, the
// source client, and the clock the host reads (nil keeps real time).
func (b *bridge) useHub(h *hub, now func() time.Time) {
	b.t.Helper()
	b.client = h.client()
	b.now = now
	der, err := x509.MarshalPKIXPublicKey(&h.key.PublicKey)
	if err != nil {
		b.t.Fatal(err)
	}
	keyPath := filepath.Join(b.pluginDir, publisherPath)
	if err := os.MkdirAll(filepath.Dir(keyPath), 0o755); err != nil {
		b.t.Fatal(err)
	}
	if err := os.WriteFile(keyPath, pem.EncodeToMemory(&pem.Block{Type: "PUBLIC KEY", Bytes: der}), 0o444); err != nil {
		b.t.Fatal(err)
	}
	config, err := json.Marshal(map[string]any{
		"schema": 1,
		"plugins": []map[string]string{{
			"id":           pluginID,
			"url":          fakeRepoURL,
			"network":      fakeNetwork,
			"publisherKey": publisherPath,
		}},
	})
	if err != nil {
		b.t.Fatal(err)
	}
	if err := os.WriteFile(b.pluginsFile, config, 0o444); err != nil {
		b.t.Fatal(err)
	}
}

// sourceState reads the plugin's source.json.
func (b *bridge) sourceState() source.State {
	b.t.Helper()
	st, err := source.LoadState(filepath.Join(b.pluginRoot(), "source.json"))
	if err != nil {
		b.t.Fatal(err)
	}
	return st
}

// packagePath is where the installed package of version lives.
func (b *bridge) packagePath(version string) string {
	return filepath.Join(b.pluginRoot(), "packages", version, "package.zip")
}

// offsetClock is real time plus an offset the test can advance, for the health window and the
// boundary cool-down. Both read the host's clock.
type offsetClock struct {
	mu     sync.Mutex
	offset time.Duration
}

func (c *offsetClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return time.Now().Add(c.offset)
}

func (c *offsetClock) Advance(d time.Duration) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.offset += d
}

// waitUntil polls cond until it holds, and fails after timeout.
func waitUntil(t *testing.T, what string, timeout time.Duration, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for !cond() {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(100 * time.Millisecond)
	}
}

// helloName returns the name of the one network hello_ok lists, after checking its id. The name
// tells which plugin version runs: 1.0.0 is "Fake network", the test-data 1.1.0 is "Fake network
// 1.1.0".
func helloName(t *testing.T, w *worker) string {
	t.Helper()
	if len(w.hello.Networks) != 1 || w.hello.Networks[0].ID != fakeNetwork {
		t.Fatalf("hello_ok lists %+v, want the fake network", w.hello.Networks)
	}
	return w.hello.Networks[0].Name
}

// The in-process servers temporarily change the process-wide socket umask, so these fixture cases
// must not run in parallel: overlapping umask changes make 0700 directories fail with EACCES.

// TestUpdateSwitchesAtSessionBoundary: 1.0.0 is installed; 1.1.0 is published; the check at Run
// start stages it while a session is active; the boundary tick ends the idle session; the worker
// reconnects to the 1.1.0 process.
func TestUpdateSwitchesAtSessionBoundary(t *testing.T) {
	b := newBridge(t)
	hub := newHub(t)
	hub.publish("1.0.0", fakePackage)
	b.useHub(hub, nil)
	b.open(t)
	w := b.connect(nil)
	if name := helloName(t, w); name != "Fake network" {
		t.Fatalf("before the update the plugin is %q, want 1.0.0", name)
	}

	hub.publish("1.1.0", v11Package)
	b.run()
	// The check stages 1.1.0 and the boundary ends the idle session. Nothing calls the network, so
	// the session is quiet.
	w.waitClosed(90 * time.Second)

	w2 := b.connect(nil)
	if name := helloName(t, w2); name != "Fake network 1.1.0" {
		t.Fatalf("after the switch the plugin is %q, want 1.1.0", name)
	}
	waitUntil(t, "source.json to record 1.1.0", 10*time.Second, func() bool {
		st := b.sourceState()
		return st.Current == "1.1.0" && st.HighestRun == "1.1.0"
	})
	if !fileExists(t, b.packagePath("1.1.0")) {
		t.Fatal("the 1.1.0 package was not installed")
	}
	if pids := b.pluginPIDs(); len(pids) != 1 {
		t.Fatalf("%d plugin processes after the switch, want 1", len(pids))
	}
}

// TestCrashingUpdateRollsBack: 1.0.0 is healthy and becomes lastGood; a 1.1.0 whose Start exits is
// switched to; the failed start marks it bad; the bridge returns to 1.0.0, and the worker works.
func TestCrashingUpdateRollsBack(t *testing.T) {
	b := newBridge(t)
	hub := newHub(t)
	hub.publish("1.0.0", fakePackage)
	clock := &offsetClock{}
	b.useHub(hub, clock.Now)

	// 1.0.0 becomes lastGood: a healthy session for ten continuous minutes. The clock jump stands
	// in for the wait; the promotion itself runs on the host's tick.
	b.open(t)
	w := b.connect(nil)
	clock.Advance(11 * time.Minute)
	b.run()
	waitUntil(t, "1.0.0 to become lastGood", 90*time.Second, func() bool {
		return b.sourceState().LastGood == "1.0.0"
	})
	w.close()
	b.stopHost()

	// The crashing 1.1.0 is published. The restarted host stages it at Run start, while the first
	// worker session is still active.
	hub.publish("1.1.0", crashPackage)
	b.open(t)
	w1 := b.connect(nil)
	b.run()
	w1.waitClosed(90 * time.Second)
	clock.Advance(settleBoundary)

	// The reconnect starts 1.1.0, whose Start exits. The failure marks 1.1.0 bad and stages 1.0.0;
	// the boundary returns the host to 1.0.0 once the worker is idle.
	w2 := b.connect(nil)
	w2.waitClosed(90 * time.Second)

	w3 := b.connect(nil)
	if name := helloName(t, w3); name != "Fake network" {
		t.Fatalf("after the rollback the plugin is %q, want 1.0.0", name)
	}
	acct := loginFake(t, w3)
	if res := sendText(t, w3, acct, "chat-1", "after rollback"); res.Outcome != "sent" {
		t.Fatalf("send after the rollback: %q", res.Outcome)
	}
	st := b.sourceState()
	if !containsString(st.Bad, "1.1.0") {
		t.Fatalf("1.1.0 is not marked bad: bad=%v", st.Bad)
	}
	if st.Current != "1.0.0" {
		t.Fatalf("current is %q after the rollback, want 1.0.0", st.Current)
	}
}

// TestUnauthenticatedDownloadIsNotSticky: a 1.1.0 with a wrong signature is not installed and not
// marked bad; with the correct signature published, the next check installs it.
func TestUnauthenticatedDownloadIsNotSticky(t *testing.T) {
	b := newBridge(t)
	hub := newHub(t)
	hub.publish("1.0.0", fakePackage)
	b.useHub(hub, nil)
	b.open(t)
	b.stopHost()

	hub.publishWithSig("1.1.0", v11Package, hub.sign([]byte("a different package")))
	b.open(t)
	b.run()
	waitUntil(t, "the check to download the unsigned 1.1.0", 90*time.Second, func() bool {
		return hub.sigFetches("1.1.0") > 0
	})
	// The check verifies after the download; the verification runs before anything is published
	// or marked, so a short settle is enough for the rest of its work.
	time.Sleep(2 * time.Second)
	if fileExists(t, b.packagePath("1.1.0")) {
		t.Fatal("an unsigned 1.1.0 was installed")
	}
	st := b.sourceState()
	if len(st.Bad) != 0 {
		t.Fatalf("an unauthenticated download marked a version bad: %v", st.Bad)
	}
	if st.Current != "1.0.0" {
		t.Fatalf("current is %q, want 1.0.0", st.Current)
	}
	b.stopHost()

	hub.publish("1.1.0", v11Package)
	b.open(t)
	w := b.connect(nil)
	b.run()
	waitUntil(t, "the signed 1.1.0 to install", 90*time.Second, func() bool {
		return fileExists(t, b.packagePath("1.1.0"))
	})
	if bad := b.sourceState().Bad; len(bad) != 0 {
		t.Fatalf("a version was marked bad after the signed install: %v", bad)
	}
	w.waitClosed(90 * time.Second)
	w2 := b.connect(nil)
	if name := helloName(t, w2); name != "Fake network 1.1.0" {
		t.Fatalf("after the signed install the plugin is %q, want 1.1.0", name)
	}
}

func containsString(list []string, want string) bool {
	for _, s := range list {
		if s == want {
			return true
		}
	}
	return false
}
