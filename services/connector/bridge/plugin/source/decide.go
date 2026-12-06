package source

import (
	"slices"
	"time"
)

const (
	exitWindow    = 10 * time.Minute
	maxExits      = 16
	rollbackExits = 3
	healthyAfter  = 10 * time.Minute
)

// Choose returns the release to run. A non-empty pinned version selects that release
// exactly, or fails when it is absent. Otherwise it returns the newest release of
// s.BaseMajor (any major when BaseMajor is nil; 0 is a real major) that is not below
// s.HighestRun and not in s.Bad.
func Choose(releases []Release, s State, pinned string) (Release, bool) {
	if pinned != "" {
		for _, r := range releases {
			if r.Version == pinned {
				return r, true
			}
		}
		return Release{}, false
	}
	var best Release
	found := false
	for _, r := range releases {
		if !eligible(r.Version, s) {
			continue
		}
		if !found || CompareVersions(r.Version, best.Version) > 0 {
			best, found = r, true
		}
	}
	return best, found
}

func eligible(version string, s State) bool {
	if !validVersion(version) {
		return false
	}
	if s.BaseMajor != nil && major(version) != *s.BaseMajor {
		return false
	}
	if s.HighestRun != "" && CompareVersions(version, s.HighestRun) < 0 {
		return false
	}
	return !slices.Contains(s.Bad, version)
}

// recentExits returns the exits no older than exitWindow before now.
func recentExits(exits []time.Time, now time.Time) []time.Time {
	cutoff := now.Add(-exitWindow)
	var out []time.Time
	for _, t := range exits {
		if !t.Before(cutoff) {
			out = append(out, t)
		}
	}
	return out
}

// RecordExit appends an exit at now, keeping the last 10 minutes and at most 16 exits.
func RecordExit(s State, now time.Time) State {
	exits := append(recentExits(s.Exits, now), now)
	if len(exits) > maxExits {
		exits = exits[len(exits)-maxExits:]
	}
	s.Exits = exits
	return s
}

// ShouldRollback reports whether there were 3 or more exits within the last 10 minutes.
func ShouldRollback(s State, now time.Time) bool {
	return len(recentExits(s.Exits, now)) >= rollbackExits
}

// Healthy reports whether a session started and ran for at least 10 minutes.
func Healthy(startedAt, now time.Time, sessionStarted bool) bool {
	return sessionStarted && now.Sub(startedAt) >= healthyAfter
}
