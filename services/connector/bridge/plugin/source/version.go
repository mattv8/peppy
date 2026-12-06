package source

import (
	"regexp"
	"strconv"
	"strings"
)

// versionPattern accepts strict X.Y.Z with no leading zeros and at most 9 digits per part.
var versionPattern = regexp.MustCompile(`^(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})$`)

func validVersion(v string) bool { return versionPattern.MatchString(v) }

func parseVersion(v string) ([3]int, bool) {
	var parts [3]int
	if !validVersion(v) {
		return parts, false
	}
	for i, field := range strings.Split(v, ".") {
		n, err := strconv.Atoi(field)
		if err != nil {
			return parts, false
		}
		parts[i] = n
	}
	return parts, true
}

func major(v string) int {
	parts, _ := parseVersion(v)
	return parts[0]
}

// CompareVersions compares strict X.Y.Z versions numerically, returning -1, 0 or 1.
// An invalid version sorts lowest.
func CompareVersions(a, b string) int {
	pa, okA := parseVersion(a)
	pb, okB := parseVersion(b)
	switch {
	case !okA && !okB:
		return 0
	case !okA:
		return -1
	case !okB:
		return 1
	}
	for i := range pa {
		if pa[i] != pb[i] {
			if pa[i] < pb[i] {
				return -1
			}
			return 1
		}
	}
	return 0
}
