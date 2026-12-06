package source

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

var t0 = time.Date(2026, 12, 5, 10, 0, 0, 0, time.UTC)

func intp(n int) *int { return &n }

func TestCompareVersions(t *testing.T) {
	cases := []struct {
		a, b string
		want int
	}{
		{"1.2.3", "1.2.3", 0},
		{"1.10.0", "1.9.9", 1},
		{"1.0.0", "2.0.0", -1},
		{"0.0.2", "0.0.1", 1},
		{"bogus", "1.0.0", -1},
		{"1.0.0", "bogus", 1},
		{"bogus", "bogus", 0},
		{"1.0.0-rc1", "1.0.0", -1},
		{"1.02.0", "1.1.0", -1},
	}
	for _, tc := range cases {
		if got := CompareVersions(tc.a, tc.b); got != tc.want {
			t.Errorf("CompareVersions(%q, %q) = %d, want %d", tc.a, tc.b, got, tc.want)
		}
	}
}

func rel(v string) Release { return Release{Tag: "whatsapp-v" + v, Version: v} }

func TestChoose(t *testing.T) {
	releases := []Release{rel("0.9.0"), rel("1.0.0"), rel("1.2.0"), rel("1.3.0"), rel("2.0.0"), rel("2.1.0")}
	cases := []struct {
		name   string
		s      State
		pinned string
		want   string // "" means not found
	}{
		{"newest of major", State{BaseMajor: intp(1)}, "", "1.3.0"},
		{"nil base means any major", State{}, "", "2.1.0"},
		{"zero is a real major", State{BaseMajor: intp(0)}, "", "0.9.0"},
		{"bad versions skipped", State{BaseMajor: intp(1), Bad: []string{"1.3.0"}}, "", "1.2.0"},
		{"highest run is a floor", State{BaseMajor: intp(1), HighestRun: "1.2.0"}, "", "1.3.0"},
		{"highest run equal allowed", State{BaseMajor: intp(1), HighestRun: "1.3.0"}, "", "1.3.0"},
		{"highest run above all", State{BaseMajor: intp(1), HighestRun: "1.3.1"}, "", ""},
		{"no major matches", State{BaseMajor: intp(3)}, "", ""},
		{"pinned wins over newest", State{BaseMajor: intp(1)}, "1.0.0", "1.0.0"},
		{"pinned absent", State{BaseMajor: intp(1)}, "9.9.9", ""},
		{"pinned ignores bad list", State{BaseMajor: intp(1), Bad: []string{"1.0.0"}}, "1.0.0", "1.0.0"},
		{"empty list", State{BaseMajor: intp(1)}, "", ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			list := releases
			if tc.name == "empty list" {
				list = nil
			}
			got, ok := Choose(list, tc.s, tc.pinned)
			if tc.want == "" {
				if ok {
					t.Fatalf("Choose = %s, want none", got.Version)
				}
				return
			}
			if !ok || got.Version != tc.want {
				t.Fatalf("Choose = %+v, %v; want %s", got, ok, tc.want)
			}
		})
	}
}

// A 1.0.0 release is refused when the base major is 0 and accepted when no major is chosen.
func TestChooseZeroIsNotUnset(t *testing.T) {
	releases := []Release{rel("0.2.0"), rel("1.0.0")}
	if got, ok := Choose(releases, State{BaseMajor: intp(0)}, ""); !ok || got.Version != "0.2.0" {
		t.Fatalf("base 0: Choose = %+v, %v; want 0.2.0", got, ok)
	}
	if got, ok := Choose(releases, State{}, ""); !ok || got.Version != "1.0.0" {
		t.Fatalf("nil base: Choose = %+v, %v; want 1.0.0", got, ok)
	}
}

func TestChooseIgnoresUnsortedInput(t *testing.T) {
	got, ok := Choose([]Release{rel("1.1.0"), rel("1.4.0"), rel("1.2.0")}, State{BaseMajor: intp(1)}, "")
	if !ok || got.Version != "1.4.0" {
		t.Fatalf("Choose = %+v, %v", got, ok)
	}
}

func makeVersionDirs(t *testing.T, dir string, names ...string) {
	t.Helper()
	for _, n := range names {
		p := filepath.Join(dir, n)
		if err := os.MkdirAll(p, 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(p, "package.zip"), []byte("x"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
}

func TestPruneKeepsListedVersionsAndDropsStagingLeftovers(t *testing.T) {
	dir := t.TempDir()
	makeVersionDirs(t, dir, "1.0.0", "1.1.0", "1.2.0", ".dl-leftover")
	if err := os.WriteFile(filepath.Join(dir, ".dl-file"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "notes.txt"), []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := Prune(dir, []string{"1.2.0", "1.1.0"}); err != nil {
		t.Fatalf("Prune: %v", err)
	}
	kept := map[string]bool{}
	for _, e := range listDir(t, dir) {
		kept[e] = true
	}
	for _, gone := range []string{"1.0.0", ".dl-leftover", ".dl-file"} {
		if kept[gone] {
			t.Errorf("%s should be removed", gone)
		}
	}
	for _, stay := range []string{"1.1.0", "1.2.0", "notes.txt"} {
		if !kept[stay] {
			t.Errorf("%s should be kept", stay)
		}
	}
}

func TestPruneMissingDirIsNoop(t *testing.T) {
	if err := Prune(filepath.Join(t.TempDir(), "absent"), nil); err != nil {
		t.Fatalf("Prune on missing dir: %v", err)
	}
}

func TestRecordExitKeepsTenMinutes(t *testing.T) {
	var s State
	s = RecordExit(s, t0)
	s = RecordExit(s, t0.Add(4*time.Minute))
	s = RecordExit(s, t0.Add(9*time.Minute))
	if len(s.Exits) != 3 {
		t.Fatalf("exits = %d, want 3", len(s.Exits))
	}
	if !ShouldRollback(s, t0.Add(9*time.Minute)) {
		t.Fatal("three exits in 9 minutes should roll back")
	}

	s = RecordExit(s, t0.Add(15*time.Minute))
	if len(s.Exits) != 2 {
		t.Fatalf("after 15m: exits = %d, want the 2 within the window", len(s.Exits))
	}
	if ShouldRollback(s, t0.Add(15*time.Minute)) {
		t.Fatal("two exits must not roll back")
	}
}

func TestShouldRollbackNeedsThreeInWindow(t *testing.T) {
	s := State{Exits: []time.Time{t0, t0.Add(time.Minute)}}
	if ShouldRollback(s, t0.Add(11*time.Minute)) {
		t.Fatal("only one exit is still inside the window; no rollback expected")
	}
	s = RecordExit(s, t0.Add(2*time.Minute))
	if !ShouldRollback(s, t0.Add(2*time.Minute)) {
		t.Fatal("three exits within 2 minutes should roll back")
	}
}

func TestRecordExitCapsAtSixteen(t *testing.T) {
	var s State
	for i := 0; i < 20; i++ {
		s = RecordExit(s, t0.Add(time.Duration(i)*time.Second))
	}
	if len(s.Exits) != maxExits {
		t.Fatalf("exits = %d, want %d", len(s.Exits), maxExits)
	}
	if !s.Exits[len(s.Exits)-1].Equal(t0.Add(19 * time.Second)) {
		t.Fatalf("newest exit not kept: %v", s.Exits[len(s.Exits)-1])
	}
}

func TestHealthy(t *testing.T) {
	cases := []struct {
		name    string
		now     time.Time
		started bool
		want    bool
	}{
		{"nine minutes fifty-nine seconds", t0.Add(10*time.Minute - time.Second), true, false},
		{"exactly ten minutes", t0.Add(10 * time.Minute), true, true},
		{"no session start", t0.Add(time.Hour), false, false},
	}
	for _, tc := range cases {
		if got := Healthy(t0, tc.now, tc.started); got != tc.want {
			t.Errorf("%s: Healthy = %v, want %v", tc.name, got, tc.want)
		}
	}
}

func TestStateRoundTrip(t *testing.T) {
	path := filepath.Join(t.TempDir(), "source.json")
	in := State{
		Current:    "1.2.0",
		LastGood:   "1.1.0",
		HighestRun: "1.2.0",
		BaseMajor:  intp(0),
		Network:    "whatsapp-1",
		Bad:        []string{"1.3.0"},
		Exits:      []time.Time{t0, t0.Add(time.Minute)},
	}
	if err := SaveState(path, in); err != nil {
		t.Fatalf("SaveState: %v", err)
	}
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	if info.Mode().Perm() != 0o600 {
		t.Fatalf("mode = %v, want 0600", info.Mode().Perm())
	}
	out, err := LoadState(path)
	if err != nil {
		t.Fatalf("LoadState: %v", err)
	}
	if out.Current != in.Current || out.LastGood != in.LastGood || out.HighestRun != in.HighestRun ||
		out.BaseMajor == nil || *out.BaseMajor != 0 || out.Network != in.Network ||
		len(out.Bad) != 1 || out.Bad[0] != "1.3.0" || len(out.Exits) != 2 {
		t.Fatalf("round trip: got %+v, want %+v", out, in)
	}
	for i := range in.Exits {
		if !out.Exits[i].Equal(in.Exits[i]) {
			t.Fatalf("exit %d: got %v, want %v", i, out.Exits[i], in.Exits[i])
		}
	}
	if matches, _ := filepath.Glob(filepath.Join(filepath.Dir(path), ".*tmp*")); len(matches) != 0 {
		t.Fatalf("temp files left behind: %v", matches)
	}
}

func TestStateNilBaseMajorRoundTrips(t *testing.T) {
	path := filepath.Join(t.TempDir(), "source.json")
	if err := SaveState(path, State{Current: "1.0.0"}); err != nil {
		t.Fatal(err)
	}
	out, err := LoadState(path)
	if err != nil {
		t.Fatal(err)
	}
	if out.BaseMajor != nil || out.Network != "" {
		t.Fatalf("unset fields came back set: %+v", out)
	}
}

func TestStateRejectsBadNetwork(t *testing.T) {
	for _, n := range []string{"WhatsApp", "a/b", "../x", strings.Repeat("a", 33), "net work"} {
		if err := SaveState(filepath.Join(t.TempDir(), "source.json"), State{Network: n}); err == nil {
			t.Errorf("SaveState accepted network %q", n)
		}
	}
	path := filepath.Join(t.TempDir(), "source.json")
	if err := os.WriteFile(path, []byte(`{"network":"Bad_Net"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := LoadState(path); err == nil {
		t.Fatal("LoadState accepted a bad network")
	}
}

func TestLoadStateMissingIsZero(t *testing.T) {
	s, err := LoadState(filepath.Join(t.TempDir(), "source.json"))
	if err != nil || s.Current != "" || s.BaseMajor != nil {
		t.Fatalf("missing state: %+v, %v", s, err)
	}
}

func TestLoadStateRejectsBadFiles(t *testing.T) {
	cases := map[string]string{
		"corrupt":         `{"current":`,
		"unknown field":   `{"current":"1.0.0","extra":1}`,
		"bad version":     `{"current":"1.0"}`,
		"bad last good":   `{"lastGood":"v1.0.0"}`,
		"bad highest run": `{"highestRun":"1.0.0-rc1"}`,
		"negative base":   `{"baseMajor":-1}`,
		"bad network":     `{"network":"A"}`,
		"bad entry":       `{"bad":["1.0.0","x"]}`,
		"too many bad":    `{"bad":[` + strings.TrimSuffix(strings.Repeat(`"1.0.0",`, 65), ",") + `]}`,
		"too many exits":  `{"exits":[` + strings.TrimSuffix(strings.Repeat(`"2026-12-05T10:00:00Z",`, 17), ",") + `]}`,
		"trailing data":   `{"current":"1.0.0"} {}`,
		"oversized":       strings.Repeat(" ", maxStateBytes) + `{}`,
	}
	for name, body := range cases {
		t.Run(name, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "source.json")
			if err := os.WriteFile(path, []byte(body), 0o600); err != nil {
				t.Fatal(err)
			}
			s, err := LoadState(path)
			if err == nil {
				t.Fatal("invalid state accepted")
			}
			if s.Current != "" || len(s.Bad) != 0 || len(s.Exits) != 0 || s.BaseMajor != nil || s.Network != "" {
				t.Fatalf("invalid state returned non-zero value: %+v", s)
			}
		})
	}
}
