package source

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"sync/atomic"
	"testing"
)

// newTestServer starts an HTTPS server and returns a Client that trusts it and may only
// reach its host (127.0.0.1).
func newTestServer(t *testing.T, h http.Handler) (*Client, *httptest.Server) {
	t.Helper()
	srv := httptest.NewTLSServer(h)
	t.Cleanup(srv.Close)
	c := NewClient(ClientOptions{
		HTTPClient:   srv.Client(),
		APIBase:      srv.URL,
		AllowedHosts: []string{"127.0.0.1"},
	})
	return c, srv
}

func mustLink(t *testing.T, s string) Link {
	t.Helper()
	l, err := ParseLink(s)
	if err != nil {
		t.Fatal(err)
	}
	return l
}

// releaseJSON builds a GitHub release document whose assets point back at host.
func releaseJSON(host, tag string, draft, pre bool, assets ...string) map[string]any {
	list := make([]map[string]string, 0, len(assets))
	for _, name := range assets {
		list = append(list, map[string]string{
			"name":                 name,
			"browser_download_url": "https://" + host + "/assets/" + name,
		})
	}
	return map[string]any{"tag_name": tag, "draft": draft, "prerelease": pre, "assets": list}
}

func writeJSON(w http.ResponseWriter, v any) {
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(v)
}

const whatsappLink = "https://github.com/acme/plugins#whatsapp"

func TestReleaseByVersion(t *testing.T) {
	c, _ := newTestServer(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/repos/acme/plugins/releases/tags/whatsapp-v1.2.0" {
			http.NotFound(w, r)
			return
		}
		writeJSON(w, releaseJSON(r.Host, "whatsapp-v1.2.0", false, false, "whatsapp.zip", "whatsapp.zip.sig"))
	}))
	rel, err := c.ReleaseByVersion(context.Background(), mustLink(t, whatsappLink), "1.2.0")
	if err != nil {
		t.Fatalf("ReleaseByVersion: %v", err)
	}
	if rel.Version != "1.2.0" || rel.Tag != "whatsapp-v1.2.0" {
		t.Fatalf("release = %+v", rel)
	}
	if rel.ZipURL == "" || rel.SigURL == "" || rel.SHA256URL != "" {
		t.Fatalf("assets = %+v", rel)
	}
}

func TestReleaseByVersionMissingTagAndAssetsSkip(t *testing.T) {
	c, _ := newTestServer(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/repos/acme/plugins/releases/tags/whatsapp-v9.0.0" {
			writeJSON(w, releaseJSON(r.Host, "whatsapp-v9.0.0", false, false, "whatsapp.zip"))
			return
		}
		http.NotFound(w, r)
	}))
	l := mustLink(t, whatsappLink)
	if _, err := c.ReleaseByVersion(context.Background(), l, "1.0.0"); !errors.Is(err, ErrSkip) {
		t.Fatalf("missing tag: err = %v, want ErrSkip", err)
	}
	if _, err := c.ReleaseByVersion(context.Background(), l, "9.0.0"); !errors.Is(err, ErrSkip) {
		t.Fatalf("missing sig asset: err = %v, want ErrSkip", err)
	}
}

func TestReleasesPaginationAndFilters(t *testing.T) {
	c, _ := newTestServer(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Query().Get("page") {
		case "":
			next := fmt.Sprintf("https://%s/repos/acme/plugins/releases?per_page=100&page=2", r.Host)
			w.Header().Set("Link", `<`+next+`>; rel="next", <https://`+r.Host+`/last>; rel="last"`)
			writeJSON(w, []any{
				releaseJSON(r.Host, "whatsapp-v2.0.0", true, false, "whatsapp.zip", "whatsapp.zip.sig"),
				releaseJSON(r.Host, "whatsapp-v1.5.0", false, true, "whatsapp.zip", "whatsapp.zip.sig"),
				releaseJSON(r.Host, "whatsapp-v1.2", false, false, "whatsapp.zip", "whatsapp.zip.sig"),
				releaseJSON(r.Host, "whatsapp2-v1.0.0", false, false, "whatsapp.zip", "whatsapp.zip.sig"),
				releaseJSON(r.Host, "whatsapp-v1.0.0-rc1", false, false, "whatsapp.zip", "whatsapp.zip.sig"),
				releaseJSON(r.Host, "whatsapp-v1.0.0", false, false, "whatsapp.zip", "whatsapp.zip.sig"),
			})
		case "2":
			writeJSON(w, []any{
				releaseJSON(r.Host, "whatsapp-v1.1.0", false, false, "whatsapp.zip", "whatsapp.zip.sig"),
			})
		default:
			http.NotFound(w, r)
		}
	}))
	got, err := c.Releases(context.Background(), mustLink(t, whatsappLink))
	if err != nil {
		t.Fatalf("Releases: %v", err)
	}
	var versions []string
	for _, r := range got {
		versions = append(versions, r.Version)
	}
	want := []string{"1.1.0", "1.0.0"}
	if fmt.Sprint(versions) != fmt.Sprint(want) {
		t.Fatalf("versions = %v, want %v", versions, want)
	}
}

func TestReleasesStopsAfterTenPages(t *testing.T) {
	var hits atomic.Int32
	c, _ := newTestServer(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits.Add(1)
		page := r.URL.Query().Get("page")
		n := 1
		if page != "" {
			n, _ = strconv.Atoi(page)
		}
		next := fmt.Sprintf("https://%s/repos/acme/plugins/releases?per_page=100&page=%d", r.Host, n+1)
		w.Header().Set("Link", `<`+next+`>; rel="next"`)
		writeJSON(w, []any{})
	}))
	if _, err := c.Releases(context.Background(), mustLink(t, whatsappLink)); err != nil {
		t.Fatalf("Releases: %v", err)
	}
	if got := hits.Load(); got != maxReleasePages {
		t.Fatalf("pages fetched = %d, want %d", got, maxReleasePages)
	}
}

func TestReleasesRefusesNextPageOnOtherHost(t *testing.T) {
	c, _ := newTestServer(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Link", `<https://example.com/releases?page=2>; rel="next"`)
		writeJSON(w, []any{})
	}))
	if _, err := c.Releases(context.Background(), mustLink(t, whatsappLink)); err == nil {
		t.Fatal("next page on another host followed")
	}
}

// artifactHandler serves zip, sig and optional sha256 bodies at /assets/whatsapp.zip(.sig|.sha256).
func artifactHandler(zip, sig []byte, sha string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/assets/whatsapp.zip":
			_, _ = w.Write(zip)
		case "/assets/whatsapp.zip.sig":
			_, _ = w.Write(sig)
		case "/assets/whatsapp.zip.sha256":
			if sha == "" {
				http.NotFound(w, r)
				return
			}
			_, _ = w.Write([]byte(sha))
		default:
			http.NotFound(w, r)
		}
	}
}

func releaseFor(srvURL string, withSHA bool) Release {
	r := Release{
		Tag:     "whatsapp-v1.2.0",
		Version: "1.2.0",
		ZipURL:  srvURL + "/assets/whatsapp.zip",
		SigURL:  srvURL + "/assets/whatsapp.zip.sig",
	}
	if withSHA {
		r.SHA256URL = srvURL + "/assets/whatsapp.zip.sha256"
	}
	return r
}

func sha256Hex(b []byte) string {
	sum := sha256.Sum256(b)
	return hex.EncodeToString(sum[:])
}

func listDir(t *testing.T, dir string) []string {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, e := range entries {
		names = append(names, e.Name())
	}
	return names
}

func TestDownloadStagesWithoutPublishing(t *testing.T) {
	zip := []byte("zip-bytes")
	sig := []byte("c2lnbmF0dXJl")
	sum := sha256Hex(zip) + "  whatsapp.zip\n"
	c, srv := newTestServer(t, artifactHandler(zip, sig, sum))
	dir := t.TempDir()
	tmpDir, zipPath, sigPath, err := c.Download(context.Background(), releaseFor(srv.URL, true), dir)
	if err != nil {
		t.Fatalf("Download: %v", err)
	}
	if filepath.Dir(tmpDir) != dir || filepath.Base(tmpDir)[:4] != ".dl-" {
		t.Fatalf("tmpDir = %q, want a .dl-* directory inside %q", tmpDir, dir)
	}
	if zipPath != filepath.Join(tmpDir, "package.zip") || sigPath != filepath.Join(tmpDir, "package.zip.sig") {
		t.Fatalf("paths = %q, %q", zipPath, sigPath)
	}
	if got, _ := os.ReadFile(zipPath); string(got) != string(zip) {
		t.Fatalf("zip content = %q", got)
	}
	if got, _ := os.ReadFile(sigPath); string(got) != string(sig) {
		t.Fatalf("sig content = %q", got)
	}
	if names := listDir(t, dir); len(names) != 1 || names[0] != filepath.Base(tmpDir) {
		t.Fatalf("dir has %v, want only the staging directory (nothing published)", names)
	}
}

func TestPublishIsAtomicAndKeepsExisting(t *testing.T) {
	zip := []byte("zip-bytes")
	c, srv := newTestServer(t, artifactHandler(zip, []byte("sig"), ""))
	dir := t.TempDir()

	tmpDir, _, _, err := c.Download(context.Background(), releaseFor(srv.URL, false), dir)
	if err != nil {
		t.Fatalf("Download: %v", err)
	}
	published, err := Publish(tmpDir, dir, "1.2.0")
	if err != nil {
		t.Fatalf("Publish: %v", err)
	}
	if published != filepath.Join(dir, "1.2.0") {
		t.Fatalf("published = %q", published)
	}
	zipPath, sigPath := PackagePaths(dir, "1.2.0")
	if got, _ := os.ReadFile(zipPath); string(got) != string(zip) {
		t.Fatalf("published zip = %q", got)
	}
	if _, err := os.Stat(sigPath); err != nil {
		t.Fatalf("published sig: %v", err)
	}
	if names := listDir(t, dir); len(names) != 1 || names[0] != "1.2.0" {
		t.Fatalf("dir = %v, want only 1.2.0", names)
	}

	// A second staging of the same version keeps the existing directory.
	marker := filepath.Join(dir, "1.2.0", "marker")
	if err := os.WriteFile(marker, []byte("old"), 0o600); err != nil {
		t.Fatal(err)
	}
	tmpDir, _, _, err = c.Download(context.Background(), releaseFor(srv.URL, false), dir)
	if err != nil {
		t.Fatalf("second Download: %v", err)
	}
	if _, err := Publish(tmpDir, dir, "1.2.0"); err != nil {
		t.Fatalf("second Publish: %v", err)
	}
	if _, err := os.Stat(marker); err != nil {
		t.Fatalf("existing version dir was replaced: %v", err)
	}
	if names := listDir(t, dir); len(names) != 1 {
		t.Fatalf("staging dir not removed: %v", names)
	}
	if _, err := Publish(t.TempDir(), dir, "../x"); err == nil {
		t.Fatal("bad version accepted by Publish")
	}
}

func TestDownloadWithoutSHA256Asset(t *testing.T) {
	c, srv := newTestServer(t, artifactHandler([]byte("z"), []byte("s"), ""))
	dir := t.TempDir()
	if _, _, _, err := c.Download(context.Background(), releaseFor(srv.URL, false), dir); err != nil {
		t.Fatalf("Download without sha256: %v", err)
	}
}

func TestDownloadChecksumMismatchLeavesNothing(t *testing.T) {
	zip := []byte("zip-bytes")
	wrong := sha256Hex([]byte("other")) + "  whatsapp.zip\n"
	c, srv := newTestServer(t, artifactHandler(zip, []byte("s"), wrong))
	dir := t.TempDir()
	_, _, _, err := c.Download(context.Background(), releaseFor(srv.URL, true), dir)
	if err == nil {
		t.Fatal("checksum mismatch accepted")
	}
	if errors.Is(err, ErrSkip) {
		t.Fatal("checksum mismatch must not be a skip")
	}
	if names := listDir(t, dir); len(names) != 0 {
		t.Fatalf("files left behind: %v", names)
	}
}

func TestDownloadMalformedChecksumIsError(t *testing.T) {
	c, srv := newTestServer(t, artifactHandler([]byte("z"), []byte("s"), "not-a-hash\n"))
	dir := t.TempDir()
	_, _, _, err := c.Download(context.Background(), releaseFor(srv.URL, true), dir)
	if err == nil || errors.Is(err, ErrSkip) {
		t.Fatalf("malformed checksum: err = %v", err)
	}
	if names := listDir(t, dir); len(names) != 0 {
		t.Fatalf("files left behind: %v", names)
	}
}

func TestDownloadMissingAssetSkips(t *testing.T) {
	c, srv := newTestServer(t, artifactHandler([]byte("z"), []byte("s"), ""))
	r := releaseFor(srv.URL, false)
	r.SigURL = ""
	if _, _, _, err := c.Download(context.Background(), r, t.TempDir()); !errors.Is(err, ErrSkip) {
		t.Fatalf("missing sig: err = %v, want ErrSkip", err)
	}
}

func TestDownloadOversizedSigIsError(t *testing.T) {
	big := make([]byte, maxSigBytes+1)
	c, srv := newTestServer(t, artifactHandler([]byte("z"), big, ""))
	dir := t.TempDir()
	_, _, _, err := c.Download(context.Background(), releaseFor(srv.URL, false), dir)
	if err == nil || errors.Is(err, ErrSkip) {
		t.Fatalf("oversized sig: err = %v", err)
	}
	if names := listDir(t, dir); len(names) != 0 {
		t.Fatalf("files left behind: %v", names)
	}
}

func TestDownloadOversizedZipIsError(t *testing.T) {
	if testing.Short() {
		t.Skip("streams 128 MiB")
	}
	c, srv := newTestServer(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/assets/whatsapp.zip" {
			_, _ = w.Write([]byte("s"))
			return
		}
		chunk := make([]byte, 1<<20)
		for i := 0; i <= 128; i++ { // 128 MiB + 1 byte
			if i == 128 {
				chunk = chunk[:1]
			}
			if _, err := w.Write(chunk); err != nil {
				return
			}
		}
	}))
	dir := t.TempDir()
	_, _, _, err := c.Download(context.Background(), releaseFor(srv.URL, false), dir)
	if err == nil || errors.Is(err, ErrSkip) {
		t.Fatalf("oversized zip: err = %v", err)
	}
	if names := listDir(t, dir); len(names) != 0 {
		t.Fatalf("files left behind: %v", names)
	}
}

func TestRateLimitAndServerErrorsSkip(t *testing.T) {
	for _, code := range []int{http.StatusForbidden, http.StatusTooManyRequests, http.StatusInternalServerError} {
		t.Run(strconv.Itoa(code), func(t *testing.T) {
			c, _ := newTestServer(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				w.WriteHeader(code)
			}))
			_, err := c.ReleaseByVersion(context.Background(), mustLink(t, whatsappLink), "1.2.0")
			if !errors.Is(err, ErrSkip) {
				t.Fatalf("HTTP %d: err = %v, want ErrSkip", code, err)
			}
		})
	}
}

func TestRedirectPolicy(t *testing.T) {
	// /hop?left=N redirects N times to /hop?left=N-1, then serves the zip.
	hop := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/hop":
			left, _ := strconv.Atoi(r.URL.Query().Get("left"))
			if left > 0 {
				http.Redirect(w, r, "/hop?left="+strconv.Itoa(left-1), http.StatusFound)
				return
			}
			_, _ = w.Write([]byte("zip"))
		case "/to-disallowed":
			http.Redirect(w, r, "https://example.com/x.zip", http.StatusFound)
		default:
			_, _ = w.Write([]byte("sig"))
		}
	})
	c, srv := newTestServer(t, hop)
	sigURL := srv.URL + "/sig"
	download := func(zipURL string) error {
		r := Release{Version: "1.2.0", ZipURL: zipURL, SigURL: sigURL}
		_, _, _, err := c.Download(context.Background(), r, t.TempDir())
		return err
	}

	if err := download(srv.URL + "/hop?left=5"); err != nil {
		t.Fatalf("five redirects should be followed: %v", err)
	}
	if err := download(srv.URL + "/hop?left=6"); err == nil {
		t.Fatal("sixth redirect followed")
	}
	if err := download(srv.URL + "/to-disallowed"); err == nil || errors.Is(err, ErrSkip) {
		t.Fatalf("redirect to disallowed host: err = %v", err)
	}
}

func TestPolicyRefusesNonHTTPSAndForeignHosts(t *testing.T) {
	c, _ := newTestServer(t, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {}))
	for _, u := range []string{
		"http://127.0.0.1/assets/whatsapp.zip",
		"https://example.com/assets/whatsapp.zip",
	} {
		r := Release{Version: "1.2.0", ZipURL: u, SigURL: u}
		_, _, _, err := c.Download(context.Background(), r, t.TempDir())
		if err == nil || errors.Is(err, ErrSkip) {
			t.Fatalf("%s: err = %v, want a plain policy error", u, err)
		}
	}
}

func TestDefaultHostPolicy(t *testing.T) {
	c := NewClient(ClientOptions{})
	allowed := []string{"https://github.com/x", "https://api.github.com/x", "https://objects.githubusercontent.com/x", "https://release-assets.githubusercontent.com/x"}
	denied := []string{
		"https://example.com/x",
		"https://githubusercontent.com.evil.com/x",
		"https://evilgithub.com/x",
		"https://api.github.com.evil.io/x",
		"https://gist.github.com/x",
		// Explicit ports are refused in production, even on allowed hosts.
		"https://github.com:8443/mattv8/peppy-plugins",
		"https://github.com:443/mattv8/peppy-plugins",
		"https://api.github.com:443/repos/x/y",
		"https://github.com:/x",
	}
	for _, raw := range allowed {
		if err := c.checkURL(mustURL(t, raw)); err != nil {
			t.Errorf("%s should be allowed: %v", raw, err)
		}
	}
	for _, raw := range denied {
		if err := c.checkURL(mustURL(t, raw)); err == nil {
			t.Errorf("%s should be refused", raw)
		}
	}
	if c.apiBase != apiBaseDefault || c.userAgent != userAgentDefault {
		t.Fatalf("defaults: base %q agent %q", c.apiBase, c.userAgent)
	}
}

func mustURL(t *testing.T, raw string) *url.URL {
	t.Helper()
	u, err := url.Parse(raw)
	if err != nil {
		t.Fatal(err)
	}
	return u
}

// The test override may name host:port; a bare hostname still matches any port.
func TestTestOverrideMatchesHostPort(t *testing.T) {
	c := NewClient(ClientOptions{AllowedHosts: []string{"127.0.0.1:9443"}})
	if err := c.checkURL(mustURL(t, "https://127.0.0.1:9443/x")); err != nil {
		t.Fatalf("host:port entry refused: %v", err)
	}
	if err := c.checkURL(mustURL(t, "https://127.0.0.1:9444/x")); err == nil {
		t.Fatal("other port accepted by host:port entry")
	}
	c = NewClient(ClientOptions{AllowedHosts: []string{"127.0.0.1"}})
	if err := c.checkURL(mustURL(t, "https://127.0.0.1:9444/x")); err != nil {
		t.Fatalf("bare hostname entry refused: %v", err)
	}
}

func TestDownloadRejectsBadVersion(t *testing.T) {
	c := NewClient(ClientOptions{})
	_, _, _, err := c.Download(context.Background(), Release{Version: "../1.0.0", ZipURL: "https://github.com/a", SigURL: "https://github.com/b"}, t.TempDir())
	if err == nil {
		t.Fatal("path-like version accepted")
	}
}
