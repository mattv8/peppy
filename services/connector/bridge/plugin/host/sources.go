package host

import (
	"context"
	"crypto/ecdsa"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io/fs"
	"log"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode"

	"github.com/mattv8/peppy/services/connector/bridge/plugin/pkg"
	"github.com/mattv8/peppy/services/connector/bridge/plugin/source"
)

const (
	maxPublisherKeyBytes = 16 << 10
	maxSigBytes          = 4 << 10
	maxBadVersions       = 64
	packagesSubdir       = "packages"
	accountsSubdir       = "accounts"
	sourceStateName      = "source.json"
	asideprefix          = ".old-"
	maxLogRunes          = 300
)

// Error categories, the prefix of every error a URLSource returns. The host logs one line per
// attempt from them.
const (
	classBad  = "bad"  // content or binding after authentication, or a plugin-caused failure
	classSkip = "skip" // routine, or unauthenticated bytes that were discarded: retried later
	classIO   = "io"   // local failure, or a cancelled context: retried, never marks a version bad
)

// publishFn publishes a verified download directory. A variable only so a test can make it fail.
var publishFn = source.Publish

var (
	pluginIDPattern   = regexp.MustCompile(`^[a-z0-9][a-z0-9.-]{0,127}$`)
	versionDirPattern = regexp.MustCompile(`^(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$`)
)

// ResolveFile verifies a file source's package against its pinned SHA-256 and returns it as a
// Release. Errors keep their pkg.ErrBad, pkg.ErrUnauthenticated or pkg.ErrSkip wrapping.
func ResolveFile(e source.Entry, pluginDir string) (Release, error) {
	path := filepath.Join(pluginDir, e.File)
	var out Release
	err := withPackage(context.Background(), path, pkg.Pin{SHA256: e.SHA256}, func(p *pkg.Package) error {
		if err := p.Bind(pkg.Expect{}); err != nil {
			return err
		}
		m := p.Manifest()
		if !validPluginID(m.ID) {
			return fmt.Errorf("%w: plugin id %q", pkg.ErrBad, m.ID)
		}
		abs, err := filepath.Abs(path)
		if err != nil {
			return err
		}
		out = Release{PluginID: m.ID, Version: m.Version, Network: m.Network, Archive: abs, Pin: pkg.Pin{SHA256: e.SHA256}}
		return nil
	})
	return out, err
}

func validPluginID(id string) bool {
	return pluginIDPattern.MatchString(id) && !strings.Contains(id, "..")
}

// URLOptions configures a URLSource.
type URLOptions struct {
	Entry     source.Entry // a url entry, with its network
	PluginDir string       // the read-only operator folder (publisher key)
	StateDir  string       // <state>/plugins/<id>: source.json, packages/ and accounts/
	Client    *source.Client
	Probe     func(ctx context.Context, r Release) error // dry init handshake; nil skips it (tests)
	Now       func() time.Time                           // nil → time.Now
	Logf      func(format string, args ...any)
}

// pendingRelease is the release this source asked the supervisor to stage: an update from Check,
// or a rollback from Exited or Failed. A rollback supersedes a pending update.
type pendingRelease struct {
	rel      Release
	rollback bool
	failures int
}

// URLSource manages one url plugin: its cached packages, its source.json and the update, rollback
// and major decisions of spec §6. Network calls and verification run under op; mu guards the state
// and is never held across them.
//
// Candidate lifecycle. A candidate is a version this source handed out and the host has not yet
// settled. It is held (never pruned) from the moment it is returned until one terminal outcome:
// Activated (it runs), Failed (the plugin failed it: bad), Abandoned (a local failure: retried later),
// or a rollback supersedes a staged update.
type URLSource struct {
	entry      source.Entry
	link       source.Link
	client     *source.Client
	key        *ecdsa.PublicKey
	probe      func(ctx context.Context, r Release) error
	now        func() time.Time
	logf       func(format string, args ...any)
	packages   string // <state>/plugins/<id>/packages
	accounts   string // <state>/plugins/<id>/accounts
	statePath  string
	recovering bool // source.json is missing while the plugin has cached packages or accounts

	op sync.Mutex // serializes Current, Check, publishing and pruning

	mu             sync.Mutex // guards the fields below
	state          source.State
	staged         *pendingRelease // the staged switch, recorded under mu
	fallback       *pendingRelease // rollback superseded by the staged update
	inFlight       string          // the candidate handed out and not yet settled
	bootFailures   map[string]int  // failures of candidates returned by Current
	startedAt      time.Time
	sessionStarted bool
}

// NewURLSource loads the publisher key and the saved state of one url plugin. Any state error
// other than a missing file is returned, never reset. A saved network that differs from the
// configured one is refused.
func NewURLSource(o URLOptions) (*URLSource, error) {
	if !o.Entry.IsURL() {
		return nil, errors.New("plugin source: entry is not a url source")
	}
	if o.Entry.Network == "" {
		return nil, fmt.Errorf("plugin %s: plugins.json must name the plugin's network", o.Entry.ID)
	}
	key, err := readPublisherKey(filepath.Join(o.PluginDir, o.Entry.PublisherKey))
	if err != nil {
		return nil, err
	}
	link, err := source.ParseLink(o.Entry.URL)
	if err != nil {
		return nil, err
	}
	stateDir, err := filepath.Abs(o.StateDir)
	if err != nil {
		return nil, err
	}
	u := &URLSource{
		entry:     o.Entry,
		link:      link,
		client:    o.Client,
		key:       key,
		probe:     o.Probe,
		now:       o.Now,
		logf:      o.Logf,
		packages:  filepath.Join(stateDir, packagesSubdir),
		accounts:  filepath.Join(stateDir, accountsSubdir),
		statePath: filepath.Join(stateDir, sourceStateName),
	}
	if err := os.MkdirAll(u.packages, 0o700); err != nil {
		return nil, err
	}
	if u.client == nil {
		u.client = source.NewClient(source.ClientOptions{})
	}
	if u.now == nil {
		u.now = time.Now
	}
	if u.logf == nil {
		u.logf = log.Printf
	}
	st, err := source.LoadState(u.statePath)
	if err != nil {
		return nil, fmt.Errorf("plugin %s: update state is unreadable and was not reset: %s", u.entry.ID, sanitize(err))
	}
	if st.Network != "" && st.Network != u.entry.Network {
		return nil, fmt.Errorf("plugin %s: state records network %q but plugins.json names %q; changing a plugin's network needs its state removed",
			u.entry.ID, st.Network, u.entry.Network)
	}
	u.state = st
	u.recovering = missingStateWithCache(u.statePath, u.packages, u.accounts)
	return u, nil
}

// missingStateWithCache reports whether source.json is absent while the plugin has cached packages
// or accounts. Such a state is recovered from the cache, never bootstrapped from the pin.
func missingStateWithCache(statePath string, dirs ...string) bool {
	if _, err := os.Lstat(statePath); !errors.Is(err, fs.ErrNotExist) {
		return false
	}
	for _, d := range dirs {
		if nonEmptyDir(d) {
			return true
		}
	}
	return false
}

// nonEmptyDir reports whether dir has entries. A directory that exists but cannot be read counts as
// non-empty, so the caller stays on the safe side.
func nonEmptyDir(dir string) bool {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return !errors.Is(err, fs.ErrNotExist)
	}
	return len(entries) > 0
}

func readPublisherKey(path string) (*ecdsa.PublicKey, error) {
	data, err := pkg.ReadFileBounded(path, maxPublisherKeyBytes)
	if err != nil {
		return nil, err
	}
	return pkg.ParsePublicKey(data)
}

// Current returns the release to run at a session start. It returns an explicit major move
// without committing it; Activated commits it. Otherwise it uses the first cached release that
// verifies, then recovers the installed versions by tag, then the newest eligible release, and only
// bootstraps from the pin when nothing is recorded. The returned version is held until it is settled.
func (u *URLSource) Current(ctx context.Context) (Release, error) {
	u.op.Lock()
	defer u.op.Unlock()
	r, err := u.current(ctx)
	if err != nil {
		u.logf("plugin %s: start: %s", u.entry.ID, sanitize(err))
		return Release{}, err
	}
	u.mu.Lock()
	u.inFlight = r.Version
	u.mu.Unlock()
	return r, nil
}

func (u *URLSource) current(ctx context.Context) (Release, error) {
	u.restoreAsides()
	if u.recovering {
		if err := u.recoverMissingState(); err != nil {
			return Release{}, err
		}
	}
	s := u.snapshot()
	if target, ok := u.majorMoveTarget(s); ok {
		r, err := u.fetchByTag(ctx, target)
		if err == nil {
			return r, nil
		}
		// The old cache keeps running; nothing was committed.
		u.logf("plugin %s: major move to %s deferred: %s", u.entry.ID, target, sanitize(err))
	}
	r, usable, tampered := u.cachedRelease(s)
	if tampered {
		// Current failed authentication and was deleted: re-fetch it by tag. An intact cached
		// release stays as the offline fallback.
		rr, err := u.reinstall(ctx, s)
		if err == nil {
			return rr, nil
		}
		if usable {
			u.logf("plugin %s: re-fetch failed, running cached version %s: %s", u.entry.ID, r.Version, sanitize(err))
			return u.afterBootFailure(ctx, r), nil
		}
		return Release{}, err
	}
	if usable {
		return u.afterBootFailure(ctx, r), nil
	}
	return u.fresh(ctx, s)
}

// afterBootFailure tries a newer eligible release after a cached candidate fails to boot,
// unless automatic updates are off.
func (u *URLSource) afterBootFailure(ctx context.Context, cached Release) Release {
	if u.entry.Updates == "off" {
		return cached
	}
	u.mu.Lock()
	failed := u.bootFailures[cached.Version] > 0
	u.mu.Unlock()
	if !failed {
		return cached
	}
	rel, ok, err := u.latest(ctx, u.snapshot())
	if err != nil || !ok || source.CompareVersions(rel.Version, cached.Version) <= 0 {
		return cached
	}
	candidate, err := u.fetch(ctx, rel)
	if err == nil {
		err = u.probeRelease(ctx, candidate)
	}
	if err != nil {
		u.logf("plugin %s: recovery update: %s", u.entry.ID, sanitize(classify(err)))
		return cached
	}
	return candidate
}

// recoverMissingState rebuilds source.json from the cache: the highest cached version that verifies
// becomes Current and the floor. The bootstrap pin is never used. Nothing is written unless a version
// verifies, so a failed attempt is retried on the next start and never bootstraps.
func (u *URLSource) recoverMissingState() error {
	for _, v := range u.cachedVersions() {
		if _, err := u.loadCached(v); err != nil {
			u.logf("plugin %s: cached version %s not used for recovery: %s", u.entry.ID, v, sanitize(err))
			if errors.Is(err, pkg.ErrBad) {
				u.removeVersion(v)
			}
			continue
		}
		u.mu.Lock()
		u.state.Current = v
		u.state.HighestRun = v
		u.state.BaseMajor = majorPtr(versionMajor(v))
		u.state.Network = u.entry.Network
		u.saveLocked()
		u.mu.Unlock()
		u.recovering = false
		u.logf("plugin %s: source.json missing; recovered cached version %s", u.entry.ID, v)
		return nil
	}
	return classify(fmt.Errorf("%w: source.json is missing and no cached version verifies", source.ErrSkip))
}

// cachedVersions lists the version directories under packages/, newest first.
func (u *URLSource) cachedVersions() []string {
	entries, err := os.ReadDir(u.packages)
	if err != nil {
		return nil
	}
	var versions []string
	for _, e := range entries {
		if e.IsDir() && versionDirPattern.MatchString(e.Name()) {
			versions = append(versions, e.Name())
		}
	}
	slices.SortFunc(versions, func(a, b string) int { return source.CompareVersions(b, a) })
	return versions
}

// majorMoveTarget returns the pinned version when it names another major than the committed one
// and is not bad. A bad target is skipped with a log line, so the old cache is used.
func (u *URLSource) majorMoveTarget(s source.State) (string, bool) {
	pin := u.entry.Version
	if pin == "" || s.BaseMajor == nil || versionMajor(pin) == *s.BaseMajor {
		return "", false
	}
	if slices.Contains(s.Bad, pin) {
		u.logf("plugin %s: major move to %s skipped: version is marked bad", u.entry.ID, pin)
		return "", false
	}
	return pin, true
}

// cachedRelease returns the first cached package (current, then last good) that verifies. A
// package that fails authentication was deleted (tampered reports it, so the caller re-fetches
// it). A package that verifies but fails binding or content is marked bad.
func (u *URLSource) cachedRelease(s source.State) (r Release, usable, tampered bool) {
	for _, v := range []string{s.Current, s.LastGood} {
		if v == "" || !cachedEligible(v, s) {
			continue
		}
		rel, err := u.loadCached(v)
		if err == nil {
			return rel, true, tampered
		}
		u.logf("plugin %s: cached version %s not used: %s", u.entry.ID, v, sanitize(err))
		switch {
		case errors.Is(err, pkg.ErrUnauthenticated):
			tampered = tampered || v == s.Current
		case errors.Is(err, pkg.ErrBad):
			u.markBadAndRemove(v)
		}
	}
	return Release{}, false, tampered
}

// fresh runs when no cached package is usable. Installed versions are recovered by tag, never
// through the bootstrap pin. Only a state with nothing installed bootstraps.
func (u *URLSource) fresh(ctx context.Context, s source.State) (Release, error) {
	switch {
	case s.Current != "" || s.LastGood != "":
		return u.reinstall(ctx, s)
	case s.HighestRun != "":
		return u.installLatest(ctx, s)
	case u.entry.Version != "":
		return u.fetchByTag(ctx, u.entry.Version)
	default:
		return u.installLatest(ctx, s)
	}
}

// reinstall recovers the installed versions by tag, Current first, then LastGood, both subject to
// the bad list and the committed major. When neither can be installed (both bad or unavailable), it
// installs the newest eligible release at or above the floor. It never uses the bootstrap pin.
func (u *URLSource) reinstall(ctx context.Context, s source.State) (Release, error) {
	var last error
	for _, v := range []string{s.Current, s.LastGood} {
		if v == "" || !cachedEligible(v, s) {
			continue
		}
		r, err := u.fetchByTag(ctx, v)
		if err == nil {
			return r, nil
		}
		last = err
	}
	r, err := u.installLatest(ctx, s)
	if err == nil {
		return r, nil
	}
	if last != nil {
		return Release{}, last
	}
	return Release{}, err
}

// installLatest downloads the newest release Choose accepts for s: committed major, at or above the
// floor, not bad.
func (u *URLSource) installLatest(ctx context.Context, s source.State) (Release, error) {
	rel, ok, err := u.latest(ctx, s)
	if err != nil {
		return Release{}, classify(err)
	}
	if !ok {
		return Release{}, classify(fmt.Errorf("%w: no eligible release", source.ErrSkip))
	}
	return u.fetch(ctx, rel)
}

// latest returns the release Choose selects from the source's releases, if any.
func (u *URLSource) latest(ctx context.Context, s source.State) (source.Release, bool, error) {
	releases, err := u.client.Releases(ctx, u.link)
	if err != nil {
		return source.Release{}, false, err
	}
	rel, ok := source.Choose(releases, s, "")
	return rel, ok, nil
}

// fetchByTag installs one version by its tag.
func (u *URLSource) fetchByTag(ctx context.Context, version string) (Release, error) {
	if u.markedBad(version) {
		return Release{}, &classedError{class: classBad, err: fmt.Errorf("version %s is marked bad", version)}
	}
	rel, err := u.client.ReleaseByVersion(ctx, u.link, version)
	if err != nil {
		return Release{}, classify(err)
	}
	return u.fetch(ctx, rel)
}

// fetch downloads rel into a temporary directory, verifies the pair there and binds it to the
// configured network, then publishes it. Nothing unverified reaches packages/. An authentication
// failure discards the download and is a skip; a content or binding failure marks the version bad.
func (u *URLSource) fetch(ctx context.Context, rel source.Release) (Release, error) {
	tmp, zipTmp, sigTmp, err := u.client.Download(ctx, rel, u.packages)
	if err != nil {
		return Release{}, classify(err)
	}
	defer os.RemoveAll(tmp)
	sig, err := readSig(sigTmp)
	if err != nil {
		return Release{}, classify(err)
	}
	fresh, err := u.open(ctx, zipTmp, sig, pkg.Expect{ID: u.entry.ID, Version: rel.Version, Network: u.entry.Network})
	if err != nil {
		err = classify(err)
		if errors.Is(err, pkg.ErrBad) {
			u.markBadAndRemove(rel.Version)
		}
		return Release{}, err
	}
	for _, p := range []string{zipTmp, sigTmp, tmp} {
		if err := syncPath(p); err != nil {
			return Release{}, classify(err)
		}
	}
	r, err := u.publish(ctx, tmp, rel.Version, fresh)
	if err != nil {
		return Release{}, classify(err)
	}
	return r, nil
}

// publish moves the verified download tmp to packages/<version>/ without losing the previous copy.
// An existing copy that still verifies is kept (the caller discards tmp). Otherwise the existing
// directory is renamed aside, tmp is published, and the old directory is removed. If publishing
// fails, the old directory is restored.
func (u *URLSource) publish(ctx context.Context, tmp, version string, fresh Release) (Release, error) {
	target := u.versionDir(version)
	aside := ""
	if _, err := os.Lstat(target); err == nil {
		if existing, verr := u.verifyPublished(ctx, version); verr == nil {
			return existing, nil
		} else if !errors.Is(verr, fs.ErrNotExist) && !errors.Is(verr, pkg.ErrBad) && !errors.Is(verr, pkg.ErrUnauthenticated) {
			return Release{}, verr
		}
		if aside, err = setAside(target, u.packages); err != nil {
			return Release{}, err
		}
	} else if !errors.Is(err, fs.ErrNotExist) {
		return Release{}, err
	}
	if _, err := publishFn(tmp, u.packages, version); err != nil {
		if aside != "" {
			if restoreErr := os.Rename(aside, target); restoreErr != nil {
				u.logf("plugin %s: io: cache recovery failed", u.entry.ID)
			}
		}
		return Release{}, err
	}
	if aside != "" {
		if _, err := u.verifyPublished(ctx, version); err != nil {
			return Release{}, err
		}
		_ = os.RemoveAll(aside)
	}
	fresh.Archive, _ = source.PackagePaths(u.packages, version)
	return fresh, nil
}

// setAside renames target to a unique name in dir, so a replacement can be published in its place.
func setAside(target, dir string) (string, error) {
	var rnd [8]byte
	if _, err := rand.Read(rnd[:]); err != nil {
		return "", err
	}
	aside := filepath.Join(dir, asideprefix+filepath.Base(target)+"-"+hex.EncodeToString(rnd[:]))
	return aside, os.Rename(target, aside)
}

// syncPath fsyncs a file or directory so a publication survives a crash.
func syncPath(path string) error {
	f, err := os.Open(path)
	if err != nil {
		return err
	}
	defer f.Close()
	return f.Sync()
}

// probeRelease runs the dry handshake on a verified release. A failure caused by the plugin marks
// the version bad. Its log line carries a fixed reason, never the plugin's own text. A cancelled
// context and local failures never mark bad.
func (u *URLSource) probeRelease(ctx context.Context, r Release) error {
	if u.probe == nil {
		return nil
	}
	err := u.probe(ctx, r)
	if err == nil {
		return nil
	}
	if ctx.Err() != nil {
		return &classedError{class: classIO, err: &reasonError{reason: "probe cancelled", err: err}}
	}
	if errors.Is(err, ErrPluginFailed) || errors.Is(err, pkg.ErrBad) {
		u.markBadAndRemove(r.Version)
		return classify(&reasonError{reason: "plugin rejected the handshake", err: err})
	}
	return classify(&reasonError{reason: "probe failed locally", err: err})
}

// open verifies the package at zipPath with the publisher key and binds it to the expected identity.
// The package is held while it is bound, behind the package slots.
func (u *URLSource) open(ctx context.Context, zipPath string, sig []byte, e pkg.Expect) (Release, error) {
	pin := pkg.Pin{PublicKey: u.key, Signature: sig}
	var out Release
	err := withPackage(ctx, zipPath, pin, func(p *pkg.Package) error {
		if err := p.Bind(e); err != nil {
			return err
		}
		m := p.Manifest()
		if _, ok := m.Programs[pkg.Platform()]; !ok {
			return fmt.Errorf("%w: no program for %s", pkg.ErrSkip, pkg.Platform())
		}
		out = Release{PluginID: u.entry.ID, Version: m.Version, Network: m.Network, Archive: zipPath, Pin: pin}
		return nil
	})
	return out, err
}

// readSig reads a signature file with the bounded, non-blocking reader.
func readSig(path string) ([]byte, error) {
	return pkg.ReadFileBounded(path, maxSigBytes)
}

func (u *URLSource) versionDir(v string) string {
	return filepath.Join(u.packages, v)
}

// verifyPublished verifies packages/<version>/ without changing it. The version directory must be a
// plain directory (a symlink or any other file type is unauthenticated); its files are read with the
// bounded, non-blocking reader, which refuses symlinks.
func (u *URLSource) verifyPublished(ctx context.Context, v string) (Release, error) {
	info, err := os.Lstat(u.versionDir(v))
	if err != nil {
		return Release{}, err
	}
	if !info.IsDir() {
		return Release{}, fmt.Errorf("%w: version directory is not a plain directory", pkg.ErrUnauthenticated)
	}
	zipPath, sigPath := source.PackagePaths(u.packages, v)
	sig, err := readSig(sigPath)
	if err != nil {
		return Release{}, err
	}
	return u.open(ctx, zipPath, sig, pkg.Expect{ID: u.entry.ID, Version: v, Network: u.entry.Network})
}

// loadCached opens the published package for version v. A copy that fails authentication is deleted
// (the caller re-fetches it by tag). A missing or non-regular file is an I/O error and never blocks.
func (u *URLSource) loadCached(v string) (Release, error) {
	r, err := u.verifyPublished(context.Background(), v)
	if errors.Is(err, pkg.ErrUnauthenticated) {
		u.removeVersion(v)
	}
	return r, classify(err)
}

// rollbackTarget returns the last good release, then the current one, when either is usable,
// differs from exclude, is not bad, is in the same major and verifies.
func (u *URLSource) rollbackTarget(exclude string) (Release, bool) {
	s := u.snapshot()
	for _, v := range []string{s.LastGood, s.Current} {
		if v == "" || v == exclude || !cachedEligible(v, s) {
			continue
		}
		r, err := u.loadCached(v)
		if err == nil {
			return r, true
		}
		u.logf("plugin %s: rollback candidate %s not used: %s", u.entry.ID, v, sanitize(err))
		if errors.Is(err, pkg.ErrBad) {
			u.markBadAndRemove(v)
		}
	}
	return Release{}, false
}

// Check stages a verified and probed newer release. Only a rollback that has failed can be replaced.
func (u *URLSource) Check(ctx context.Context) (Release, bool, error) {
	if u.entry.Updates == "off" {
		return Release{}, false, nil
	}
	u.op.Lock()
	defer u.op.Unlock()
	if u.hasStaged() {
		return Release{}, false, nil
	}
	s := u.snapshot()
	rel, ok, err := u.latest(ctx, s)
	if err != nil {
		return Release{}, false, u.checkFailed(err)
	}
	if !ok || source.CompareVersions(rel.Version, s.Current) <= 0 {
		return Release{}, false, nil
	}
	r, err := u.fetch(ctx, rel)
	if err == nil {
		err = u.probeRelease(ctx, r)
	}
	if err != nil {
		return Release{}, false, u.checkFailed(err)
	}
	if !u.stageIfIdle(r) {
		return Release{}, false, nil
	}
	return r, true, nil
}

func (u *URLSource) checkFailed(err error) error {
	err = classify(err)
	u.logf("plugin %s: update check: %s", u.entry.ID, sanitize(err))
	return err
}

// Activated records that r now runs. It commits the major (the first one, or an explicit move),
// the floor, the network and Current, clears the health clock, and settles the candidate: the
// staged record and the in-flight hold are cleared.
func (u *URLSource) Activated(r Release) {
	u.mu.Lock()
	defer u.mu.Unlock()
	if r.Version != u.state.Current {
		u.state.Exits = nil
	}
	u.state.Current = r.Version
	u.commitMajorLocked(r.Version)
	if u.state.Network == "" {
		u.state.Network = u.entry.Network
	}
	u.startedAt = u.now()
	u.sessionStarted = false
	delete(u.bootFailures, r.Version)
	if u.staged != nil && u.staged.rel.Version == r.Version {
		u.staged = nil
		if u.fallback != nil && u.inFlight == u.fallback.rel.Version {
			u.inFlight = ""
		}
		u.fallback = nil
	}
	if u.inFlight == r.Version {
		u.inFlight = ""
	}
	u.saveLocked()
}

// Abandoned records a local failure and returns a superseded rollback, if restored.
func (u *URLSource) Abandoned(version string) (Release, bool) {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.recordBootFailureLocked(version)
	if u.staged != nil && u.staged.rel.Version == version {
		if u.staged.rollback {
			u.staged.failures++
			return Release{}, false
		}
		u.staged = nil
		if u.fallback != nil {
			if u.inFlight == version {
				u.inFlight = ""
			}
			u.staged = u.fallback
			u.fallback = nil
			return u.staged.rel, true
		}
	}
	if u.inFlight == version {
		u.inFlight = ""
	}
	return Release{}, false
}

// commitMajorLocked sets BaseMajor on the first activation. A new major resets the floor and drops
// the older major's last good version, because a rollback must stay in one major.
func (u *URLSource) commitMajorLocked(v string) {
	major := versionMajor(v)
	if u.state.BaseMajor != nil && *u.state.BaseMajor != major {
		u.state.BaseMajor = majorPtr(major)
		u.state.LastGood = ""
		u.state.HighestRun = v
		return
	}
	u.state.BaseMajor = majorPtr(major)
	if source.CompareVersions(v, u.state.HighestRun) > 0 {
		u.state.HighestRun = v
	}
}

// Launched records that the running release's process launched or relaunched. It restarts the
// health clock: promotion needs ten continuous minutes with a session start since the last launch.
func (u *URLSource) Launched() {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.startedAt = u.now()
	u.sessionStarted = false
}

// SessionStarted records that a session start succeeded on the live process.
func (u *URLSource) SessionStarted() {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.sessionStarted = true
}

// Eligible reports whether the supervisor may run version. A bad version is not eligible.
func (u *URLSource) Eligible(version string) bool {
	return !u.markedBad(version)
}

// Exited records an unexpected exit of the running release. Exit counts ban only a version that has
// not yet proved healthy, the ten minutes after an update. When the exits cross the rollback
// threshold for such a version, it is marked bad and a rollback target is returned if one exists in
// the same major, is not bad and verifies; the rollback is staged and so supersedes a pending update.
// A version that equals LastGood (it was promoted) is never banned by exit count and yields no
// target: the supervisor keeps restarting it with backoff.
func (u *URLSource) Exited() (Release, bool) {
	u.mu.Lock()
	now := u.now()
	u.state = source.RecordExit(u.state, now)
	u.sessionStarted = false
	s := u.snapshotLocked()
	if s.Current == "" || !source.ShouldRollback(s, now) {
		u.saveLocked()
		u.mu.Unlock()
		return Release{}, false
	}
	if s.Current == s.LastGood {
		u.saveLocked()
		u.mu.Unlock()
		u.logf("plugin %s: version %s exited repeatedly; it ran healthy before, so it is not banned", u.entry.ID, s.Current)
		return Release{}, false
	}
	bad := s.Current
	u.markBadLocked(bad)
	u.mu.Unlock()
	u.logf("plugin %s: version %s exited repeatedly", u.entry.ID, bad)
	u.removeVersion(bad)
	target, ok := u.rollbackTarget(bad)
	if ok {
		u.stage(target, true)
	}
	return target, ok
}

// Failed records a plugin-caused launch, init or start failure. LastGood remains eligible and
// retains its stage and in-flight hold for retry. Other versions are marked bad and settled; a
// usable rollback target is staged, superseding a pending update.
func (u *URLSource) Failed(version string) (Release, bool) {
	u.mu.Lock()
	u.recordBootFailureLocked(version)
	if version == u.state.LastGood && version != "" {
		if u.staged != nil && u.staged.rollback && u.staged.rel.Version == version {
			u.staged.failures++
		}
		u.mu.Unlock()
		return Release{}, false
	}
	u.markBadLocked(version)
	if u.staged != nil && u.staged.rel.Version == version {
		u.staged = nil
		if u.fallback != nil && u.inFlight == u.fallback.rel.Version {
			u.inFlight = ""
		}
		u.fallback = nil
	}
	if u.inFlight == version {
		u.inFlight = ""
	}
	u.mu.Unlock()
	u.removeVersion(version)
	target, ok := u.rollbackTarget(version)
	if ok {
		u.stage(target, true)
	}
	return target, ok
}

func (u *URLSource) recordBootFailureLocked(version string) {
	if version == "" || version != u.inFlight {
		return
	}
	if u.bootFailures == nil {
		u.bootFailures = make(map[string]int)
	}
	u.bootFailures[version]++
}

// Tick promotes the running release to last good once it is healthy, then prunes packages. It keeps
// Current, LastGood, the staged version and the in-flight candidate. It waits while a check or
// publish runs, and it removes leftovers of an interrupted replacement.
func (u *URLSource) Tick() {
	u.promote()
	if !u.op.TryLock() {
		return
	}
	defer u.op.Unlock()
	u.mu.Lock()
	s := u.snapshotLocked()
	keep := []string{s.Current, s.LastGood, u.inFlight}
	if u.staged != nil {
		keep = append(keep, u.staged.rel.Version)
	}
	if u.fallback != nil {
		keep = append(keep, u.fallback.rel.Version)
	}
	u.mu.Unlock()
	u.restoreAsides()
	if err := source.Prune(u.packages, keep); err != nil {
		u.logf("plugin %s: prune packages: %s", u.entry.ID, sanitize(err))
	}
}

// restoreAsides preserves or restores prior pairs left by an interrupted replacement.
func (u *URLSource) restoreAsides() {
	entries, err := os.ReadDir(u.packages)
	if err != nil {
		return
	}
	for _, e := range entries {
		name := strings.TrimPrefix(e.Name(), asideprefix)
		if name == e.Name() {
			continue
		}
		version, _, ok := strings.Cut(name, "-")
		if !ok || !versionDirPattern.MatchString(version) {
			continue
		}
		aside := filepath.Join(u.packages, e.Name())
		target := u.versionDir(version)
		_, err := u.verifyPublished(context.Background(), version)
		if err == nil {
			_ = os.RemoveAll(aside)
			continue
		}
		if !errors.Is(err, fs.ErrNotExist) && !errors.Is(err, pkg.ErrBad) && !errors.Is(err, pkg.ErrUnauthenticated) {
			continue
		}
		if err := os.RemoveAll(target); err != nil {
			u.logf("plugin %s: io: cache recovery failed", u.entry.ID)
			continue
		}
		if err := os.Rename(aside, target); err != nil {
			u.logf("plugin %s: io: cache recovery failed", u.entry.ID)
		}
	}
}

// promote marks Current as last good after ten continuous minutes with a session start.
func (u *URLSource) promote() {
	u.mu.Lock()
	defer u.mu.Unlock()
	if u.state.Current == "" || u.state.LastGood == u.state.Current {
		return
	}
	if !source.Healthy(u.startedAt, u.now(), u.sessionStarted) {
		return
	}
	u.state.LastGood = u.state.Current
	u.saveLocked()
}

// stage records a rollback: it replaces any pending update and is returned under the same lock.
func (u *URLSource) stage(r Release, rollback bool) {
	u.mu.Lock()
	defer u.mu.Unlock()
	u.staged = &pendingRelease{rel: r, rollback: rollback}
}

// stageIfIdle records an update when idle or when the held rollback has failed.
func (u *URLSource) stageIfIdle(r Release) bool {
	u.mu.Lock()
	defer u.mu.Unlock()
	if u.staged != nil {
		if !u.staged.rollback || u.staged.failures == 0 {
			return false
		}
		u.fallback = u.staged
	}
	u.staged = &pendingRelease{rel: r}
	return true
}

func (u *URLSource) hasStaged() bool {
	u.mu.Lock()
	defer u.mu.Unlock()
	return u.staged != nil && (!u.staged.rollback || u.staged.failures == 0)
}

// IsStaged reports whether version is the current pending release.
func (u *URLSource) IsStaged(version string) bool {
	u.mu.Lock()
	defer u.mu.Unlock()
	return u.staged != nil && u.staged.rel.Version == version
}

// markBadAndRemove records v as bad and removes its published files.
func (u *URLSource) markBadAndRemove(v string) {
	u.mu.Lock()
	u.markBadLocked(v)
	u.mu.Unlock()
	u.removeVersion(v)
}

func (u *URLSource) markedBad(v string) bool {
	u.mu.Lock()
	defer u.mu.Unlock()
	return slices.Contains(u.state.Bad, v)
}

// markBadLocked appends v to the bad versions, keeping the newest maxBadVersions.
func (u *URLSource) markBadLocked(v string) {
	if v == "" || slices.Contains(u.state.Bad, v) {
		return
	}
	u.state.Bad = append(u.state.Bad, v)
	if n := len(u.state.Bad); n > maxBadVersions {
		u.state.Bad = slices.Clone(u.state.Bad[n-maxBadVersions:])
	}
	u.saveLocked()
}

// removeVersion deletes the published directory entry of v. For a symlink it removes only the link.
func (u *URLSource) removeVersion(v string) {
	if v == "" {
		return
	}
	_ = os.RemoveAll(u.versionDir(v))
}

func (u *URLSource) snapshot() source.State {
	u.mu.Lock()
	defer u.mu.Unlock()
	return u.snapshotLocked()
}

func (u *URLSource) snapshotLocked() source.State {
	s := u.state
	s.Bad = slices.Clone(s.Bad)
	s.Exits = slices.Clone(s.Exits)
	if s.BaseMajor != nil {
		s.BaseMajor = majorPtr(*s.BaseMajor)
	}
	return s
}

// saveLocked writes source.json. A failed save is logged; the in-memory state stays authoritative.
func (u *URLSource) saveLocked() {
	if err := source.SaveState(u.statePath, u.state); err != nil {
		u.logf("plugin %s: save update state: %s", u.entry.ID, sanitize(err))
	}
}

// cachedEligible is the admission rule for an installed version: not bad and in the committed
// major. The floor (HighestRun) does not apply, so a rollback to an older last good version runs.
func cachedEligible(v string, s source.State) bool {
	return !slices.Contains(s.Bad, v) && sameMajor(v, s)
}

func sameMajor(v string, s source.State) bool {
	return s.BaseMajor == nil || versionMajor(v) == *s.BaseMajor
}

// versionMajor returns the major number of a validated X.Y.Z version.
func versionMajor(v string) int {
	n, _, _ := strings.Cut(v, ".")
	m, _ := strconv.Atoi(n)
	return m
}

func majorPtr(m int) *int {
	return &m
}

// classedError is an error with a category prefix ("bad: ", "skip: ", "io: ").
type classedError struct {
	class string
	err   error
}

func (e *classedError) Error() string { return e.class + ": " + e.err.Error() }
func (e *classedError) Unwrap() error { return e.err }

// reasonError replaces the text of its cause with a fixed, log-safe reason. The cause stays in the
// chain, so errors.Is still matches it.
type reasonError struct {
	reason string
	err    error
}

func (e *reasonError) Error() string { return e.reason }
func (e *reasonError) Unwrap() error { return e.err }

// classify assigns a category: bad for content, binding and plugin-caused failures; skip for
// unauthenticated bytes and routine failures; io for everything else. An error that already has a
// category is kept.
func classify(err error) error {
	if err == nil {
		return nil
	}
	var ce *classedError
	if errors.As(err, &ce) {
		return err
	}
	switch {
	case errors.Is(err, pkg.ErrBad), errors.Is(err, ErrPluginFailed):
		return &classedError{class: classBad, err: err}
	case errors.Is(err, pkg.ErrUnauthenticated):
		return &classedError{class: classSkip, err: &reasonError{
			reason: "signature or pin did not match",
			err:    fmt.Errorf("%w: %w", source.ErrSkip, err),
		}}
	case errors.Is(err, pkg.ErrSkip), errors.Is(err, source.ErrSkip):
		return &classedError{class: classSkip, err: asSkip(err)}
	default:
		return &classedError{class: classIO, err: err}
	}
}

// asSkip makes a package skip (unsupported API, no program) also match source.ErrSkip.
func asSkip(err error) error {
	if errors.Is(err, pkg.ErrSkip) && !errors.Is(err, source.ErrSkip) {
		return fmt.Errorf("%w: %w", source.ErrSkip, err)
	}
	return err
}

// sanitize renders an error as one bounded log line: no control, line-separator or format
// characters, and at most maxLogRunes runes.
func sanitize(err error) string {
	var b strings.Builder
	n := 0
	for _, r := range err.Error() {
		if unicode.IsControl(r) || unicode.In(r, unicode.Zl, unicode.Zp, unicode.Cf) {
			r = ' '
		}
		b.WriteRune(r)
		n++
		if n >= maxLogRunes {
			break
		}
	}
	return b.String()
}
