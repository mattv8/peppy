package source

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"
)

// Local file names inside a version directory (and Download's temporary directory).
const (
	packageZipName = "package.zip"
	packageSigName = "package.zip.sig"
)

const (
	apiBaseDefault   = "https://api.github.com"
	userAgentDefault = "peppy-connector-bridge"
	apiTimeout       = 20 * time.Second
	downloadTimeout  = 120 * time.Second
	maxAPIBody       = 4 << 20
	maxZipBytes      = 128 << 20
	maxSigBytes      = 4 << 10
	maxSHABytes      = 1 << 10
	maxRedirects     = 5
	maxReleasePages  = 10
	releasesPerPage  = 100
)

// errRedirect marks a redirect refused by policy. It is a plain error, not ErrSkip.
var errRedirect = errors.New("plugin source: refused redirect")

// Release is one published plugin version. SHA256URL is empty when the asset is absent.
// ZipURL or SigURL missing makes Download return ErrSkip.
type Release struct {
	Tag, Version              string
	ZipURL, SigURL, SHA256URL string
}

// ClientOptions configures a Client. The zero value is the production configuration.
type ClientOptions struct {
	UserAgent string
	// Test-only: never set in production code.
	HTTPClient   *http.Client
	APIBase      string
	AllowedHosts []string
}

// Client fetches plugin releases from GitHub under the bridge's transport policy.
type Client struct {
	http      *http.Client
	apiBase   string
	userAgent string
	hosts     []string // nil selects the production host policy
}

// NewClient returns a Client. Redirect policy is always applied, even to a test HTTPClient.
func NewClient(opts ClientOptions) *Client {
	c := &Client{
		apiBase:   strings.TrimSuffix(opts.APIBase, "/"),
		userAgent: opts.UserAgent,
		hosts:     opts.AllowedHosts,
	}
	if c.apiBase == "" {
		c.apiBase = apiBaseDefault
	}
	if c.userAgent == "" {
		c.userAgent = userAgentDefault
	}
	base := opts.HTTPClient
	if base == nil {
		base = &http.Client{}
	}
	hc := *base
	hc.CheckRedirect = c.checkRedirect
	c.http = &hc
	return c
}

// ghRelease and ghAsset are the parts of the GitHub release JSON the bridge reads.
type ghRelease struct {
	TagName    string    `json:"tag_name"`
	Draft      bool      `json:"draft"`
	Prerelease bool      `json:"prerelease"`
	Assets     []ghAsset `json:"assets"`
}

type ghAsset struct {
	Name               string `json:"name"`
	BrowserDownloadURL string `json:"browser_download_url"`
}

// releaseFrom maps a GitHub release to a Release. It returns false for drafts,
// prereleases and tags other than exactly <package>-v<X.Y.Z>.
func releaseFrom(l Link, g ghRelease) (Release, bool) {
	version, ok := strings.CutPrefix(g.TagName, l.Package+"-v")
	if !ok || !validVersion(version) || g.Draft || g.Prerelease {
		return Release{}, false
	}
	r := Release{Tag: g.TagName, Version: version}
	zipName, sigName, shaName := l.Package+".zip", l.Package+".zip.sig", l.Package+".zip.sha256"
	for _, a := range g.Assets {
		switch a.Name {
		case zipName:
			r.ZipURL = a.BrowserDownloadURL
		case sigName:
			r.SigURL = a.BrowserDownloadURL
		case shaName:
			r.SHA256URL = a.BrowserDownloadURL
		}
	}
	return r, true
}

// ReleaseByVersion fetches the release tagged <package>-v<version>.
func (c *Client) ReleaseByVersion(ctx context.Context, l Link, version string) (Release, error) {
	if !validVersion(version) {
		return Release{}, fmt.Errorf("plugin release: %q is not X.Y.Z", version)
	}
	body, _, err := c.getJSON(ctx, c.apiBase+"/repos/"+l.Owner+"/"+l.Repo+"/releases/tags/"+l.Tag(version))
	if err != nil {
		return Release{}, err
	}
	var g ghRelease
	if err := json.Unmarshal(body, &g); err != nil {
		return Release{}, fmt.Errorf("plugin release: decode: %w", err)
	}
	r, ok := releaseFrom(l, g)
	if !ok || r.Version != version {
		return Release{}, fmt.Errorf("plugin release: %s is not a published release", l.Tag(version))
	}
	if r.ZipURL == "" || r.SigURL == "" {
		return Release{}, fmt.Errorf("%w: %s has no %s.zip or .zip.sig asset", ErrSkip, r.Tag, l.Package)
	}
	return r, nil
}

// Releases lists the published releases of a plugin, newest first. It follows
// Link rel="next" for at most 10 pages.
func (c *Client) Releases(ctx context.Context, l Link) ([]Release, error) {
	next := fmt.Sprintf("%s/repos/%s/%s/releases?per_page=%d", c.apiBase, l.Owner, l.Repo, releasesPerPage)
	var out []Release
	for page := 0; next != "" && page < maxReleasePages; page++ {
		body, header, err := c.getJSON(ctx, next)
		if err != nil {
			return nil, err
		}
		var items []ghRelease
		if err := json.Unmarshal(body, &items); err != nil {
			return nil, fmt.Errorf("plugin releases: decode: %w", err)
		}
		for _, g := range items {
			if r, ok := releaseFrom(l, g); ok {
				out = append(out, r)
			}
		}
		if next, err = c.nextPage(header.Values("Link"), next); err != nil {
			return nil, err
		}
	}
	slices.SortFunc(out, func(a, b Release) int { return CompareVersions(b.Version, a.Version) })
	return out, nil
}

// nextPage returns the rel="next" URL from Link headers, or "" when there is none.
// The next page must stay on the current host.
func (c *Client) nextPage(links []string, current string) (string, error) {
	cur, err := url.Parse(current)
	if err != nil {
		return "", fmt.Errorf("plugin releases: bad url: %w", err)
	}
	for _, header := range links {
		for _, part := range strings.Split(header, ",") {
			fields := strings.Split(part, ";")
			if len(fields) < 2 {
				continue
			}
			target := strings.TrimSpace(fields[0])
			if !strings.HasPrefix(target, "<") || !strings.HasSuffix(target, ">") {
				continue
			}
			if !isNextRel(fields[1:]) {
				continue
			}
			u, err := cur.Parse(target[1 : len(target)-1])
			if err != nil {
				return "", fmt.Errorf("plugin releases: bad Link: %w", err)
			}
			if u.Host != cur.Host {
				return "", fmt.Errorf("plugin releases: next page on another host %q", u.Host)
			}
			if err := c.checkURL(u); err != nil {
				return "", err
			}
			return u.String(), nil
		}
	}
	return "", nil
}

func isNextRel(params []string) bool {
	for _, p := range params {
		switch strings.TrimSpace(p) {
		case `rel="next"`, "rel=next":
			return true
		}
	}
	return false
}

// Download fetches the release's zip and signature into a fresh temporary directory
// dir/.dl-<random>/ (files package.zip and package.zip.sig). It checks the sha256 asset when
// present. Nothing is published: the caller verifies the pair and then calls Publish.
// On error the temporary directory is removed.
func (c *Client) Download(ctx context.Context, r Release, dir string) (tmpDir, zipPath, sigPath string, err error) {
	if !validVersion(r.Version) {
		return "", "", "", fmt.Errorf("plugin download: %q is not X.Y.Z", r.Version)
	}
	if r.ZipURL == "" || r.SigURL == "" {
		return "", "", "", fmt.Errorf("%w: %s has no zip or sig asset", ErrSkip, r.Tag)
	}
	ctx, cancel := context.WithTimeout(ctx, downloadTimeout)
	defer cancel()

	tmpDir, err = os.MkdirTemp(dir, ".dl-")
	if err != nil {
		return "", "", "", err
	}
	if err := c.fetchPair(ctx, r, tmpDir); err != nil {
		_ = os.RemoveAll(tmpDir)
		return "", "", "", err
	}
	return tmpDir, filepath.Join(tmpDir, packageZipName), filepath.Join(tmpDir, packageSigName), nil
}

// fetchPair writes the zip and sig into tmpDir and checks them against the sha256 asset.
func (c *Client) fetchPair(ctx context.Context, r Release, tmpDir string) error {
	want := ""
	if r.SHA256URL != "" {
		sum, err := c.fetchChecksum(ctx, r.SHA256URL)
		if err != nil {
			return err
		}
		want = sum
	}
	zipSum, err := c.fetchToFile(ctx, r.ZipURL, maxZipBytes, filepath.Join(tmpDir, packageZipName))
	if err != nil {
		return err
	}
	if _, err := c.fetchToFile(ctx, r.SigURL, maxSigBytes, filepath.Join(tmpDir, packageSigName)); err != nil {
		return err
	}
	if want != "" && want != zipSum {
		return errors.New("plugin download: zip does not match its sha256 asset")
	}
	return syncDir(tmpDir)
}

// Publish atomically renames the verified tmpDir to dir/<version>. If dir/<version> already
// exists, the existing directory is kept and tmpDir is removed. It returns the published dir.
func Publish(tmpDir, dir, version string) (string, error) {
	if !validVersion(version) {
		return "", fmt.Errorf("plugin publish: %q is not X.Y.Z", version)
	}
	target := filepath.Join(dir, version)
	if exists, err := pathExists(target); err != nil {
		return "", err
	} else if exists {
		_ = os.RemoveAll(tmpDir)
		return target, nil
	}
	if err := os.Rename(tmpDir, target); err != nil {
		if exists, serr := pathExists(target); serr == nil && exists {
			_ = os.RemoveAll(tmpDir)
			return target, nil
		}
		return "", err
	}
	if err := syncDir(dir); err != nil {
		return "", err
	}
	return target, nil
}

func pathExists(p string) (bool, error) {
	_, err := os.Lstat(p)
	if err == nil {
		return true, nil
	}
	if errors.Is(err, fs.ErrNotExist) {
		return false, nil
	}
	return false, err
}

// PackagePaths returns the zip and signature paths of a published version directory.
func PackagePaths(dir, version string) (zipPath, sigPath string) {
	return filepath.Join(dir, version, packageZipName), filepath.Join(dir, version, packageSigName)
}

// fetchChecksum reads the first field of a .sha256 asset as 64 lowercase hex digits.
func (c *Client) fetchChecksum(ctx context.Context, rawURL string) (string, error) {
	resp, err := c.get(ctx, rawURL, "")
	if err != nil {
		return "", err
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(io.LimitReader(resp.Body, maxSHABytes+1))
	if err != nil {
		return "", transportError(err)
	}
	if len(data) > maxSHABytes {
		return "", fmt.Errorf("plugin download: checksum asset larger than %d bytes", maxSHABytes)
	}
	fields := strings.Fields(string(data))
	if len(fields) == 0 {
		return "", errors.New("plugin download: checksum asset is empty")
	}
	sum := strings.ToLower(fields[0])
	if !isLowerHex64(sum) {
		return "", errors.New("plugin download: checksum asset is not a 64-hex sha256")
	}
	return sum, nil
}

// fetchToFile streams a response into a new file at path (created exclusively), fsyncs and
// closes it, and returns its SHA-256. Bodies over limit bytes are an error and leave no file.
func (c *Client) fetchToFile(ctx context.Context, rawURL string, limit int64, path string) (string, error) {
	resp, err := c.get(ctx, rawURL, "")
	if err != nil {
		return "", err
	}
	defer resp.Body.Close()
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return "", err
	}
	done := false
	defer func() {
		if !done {
			_ = f.Close()
			_ = os.Remove(path)
		}
	}()
	h := sha256.New()
	n, err := io.Copy(io.MultiWriter(f, h), io.LimitReader(resp.Body, limit+1))
	if err != nil {
		return "", transportError(err)
	}
	if n > limit {
		return "", fmt.Errorf("plugin download: %s larger than %d bytes", rawURL, limit)
	}
	if err := f.Sync(); err != nil {
		return "", err
	}
	if err := f.Close(); err != nil {
		return "", err
	}
	done = true
	return hex.EncodeToString(h.Sum(nil)), nil
}

// getJSON fetches an API document under the 20 s API timeout and the 4 MiB body limit.
func (c *Client) getJSON(ctx context.Context, rawURL string) ([]byte, http.Header, error) {
	ctx, cancel := context.WithTimeout(ctx, apiTimeout)
	defer cancel()
	resp, err := c.get(ctx, rawURL, "application/vnd.github+json")
	if err != nil {
		return nil, nil, err
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(io.LimitReader(resp.Body, maxAPIBody+1))
	if err != nil {
		return nil, nil, transportError(err)
	}
	if len(data) > maxAPIBody {
		return nil, nil, fmt.Errorf("plugin source: response larger than %d bytes", maxAPIBody)
	}
	return data, resp.Header, nil
}

// get performs a GET after checking the URL. Non-2xx responses and transport failures
// wrap ErrSkip; policy violations are plain errors.
func (c *Client) get(ctx context.Context, rawURL, accept string) (*http.Response, error) {
	u, err := url.Parse(rawURL)
	if err != nil {
		return nil, fmt.Errorf("plugin source: bad url: %w", err)
	}
	if err := c.checkURL(u); err != nil {
		return nil, err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, rawURL, nil)
	if err != nil {
		return nil, err
	}
	req.Header.Set("User-Agent", c.userAgent)
	if accept != "" {
		req.Header.Set("Accept", accept)
	}
	resp, err := c.http.Do(req)
	if err != nil {
		if errors.Is(err, errRedirect) {
			return nil, err
		}
		return nil, transportError(err)
	}
	if resp.StatusCode < 200 || resp.StatusCode > 299 {
		_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 4<<10))
		_ = resp.Body.Close()
		return nil, statusError(resp.StatusCode)
	}
	return resp, nil
}

func statusError(code int) error {
	if code == http.StatusForbidden || code == http.StatusTooManyRequests {
		return fmt.Errorf("%w: rate limited (HTTP %d)", ErrSkip, code)
	}
	return fmt.Errorf("%w: HTTP %d", ErrSkip, code)
}

func transportError(err error) error {
	return fmt.Errorf("%w: %w", ErrSkip, err)
}

// checkURL requires https and an allowed host.
func (c *Client) checkURL(u *url.URL) error {
	if u.Scheme != "https" {
		return fmt.Errorf("plugin source: %s is not https", u.Host)
	}
	if u.User != nil {
		return errors.New("plugin source: URL has user info")
	}
	if !c.allowedHost(u) {
		return fmt.Errorf("plugin source: host %q is not allowed", u.Host)
	}
	return nil
}

// checkRedirect applies the redirect policy: at most 5 redirects, https, allowed hosts.
func (c *Client) checkRedirect(req *http.Request, via []*http.Request) error {
	if len(via) > maxRedirects {
		return fmt.Errorf("%w: more than %d redirects", errRedirect, maxRedirects)
	}
	if err := c.checkURL(req.URL); err != nil {
		return fmt.Errorf("%w: %w", errRedirect, err)
	}
	return nil
}

// allowedHost applies the host policy to u. Production refuses any explicit port. The test-only
// override matches each entry against either host:port or the bare hostname.
func (c *Client) allowedHost(u *url.URL) bool {
	name := strings.ToLower(u.Hostname())
	if c.hosts != nil {
		hostport := strings.ToLower(u.Host)
		for _, h := range c.hosts {
			if h = strings.ToLower(h); h == hostport || h == name {
				return true
			}
		}
		return false
	}
	if strings.Contains(u.Host, ":") {
		return false
	}
	return name == "github.com" || name == "api.github.com" || strings.HasSuffix(name, ".githubusercontent.com")
}
