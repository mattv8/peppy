package validate

import (
	"strings"
	"testing"
)

func TestAccountID(t *testing.T) {
	cases := []struct {
		name  string
		value string
		want  bool
	}{
		{"empty", "", false},
		{"ascii", "acct-1", true},
		{"nul", "a\x00b", false},
		{"invalid utf8", "\xff", false},
		{"ascii at rune cap", strings.Repeat("a", AccountIDMaxRunes), true},
		{"ascii over rune cap", strings.Repeat("a", AccountIDMaxRunes+1), false},
		{"two-byte at both caps", strings.Repeat("é", AccountIDMaxRunes), true},
		{"two-byte over rune cap", strings.Repeat("é", AccountIDMaxRunes+1), false},
		{"four-byte at byte cap", strings.Repeat("🦄", AccountIDMaxBytes/4), true},
		{"four-byte just over byte cap", strings.Repeat("🦄", AccountIDMaxBytes/4+1), false},
		{"astral plane triggers the bug window", strings.Repeat("🦄", 65), false},
		{"three-byte over byte cap", strings.Repeat("あ", 86), false},
	}
	for _, c := range cases {
		if got := AccountID(c.value); got != c.want {
			t.Errorf("%q (bytes=%d runes=%d): AccountID = %v, want %v",
				c.value, len(c.value), runeLen(c.value), got, c.want)
		}
	}
}

// runeLen is a small helper so the failure message reports both length units.
func runeLen(s string) int {
	n := 0
	for range s {
		n++
	}
	return n
}

func TestAccountIDByteCapMatchesRuneWindow(t *testing.T) {
	if AccountIDMaxBytes < AccountIDMaxRunes {
		t.Fatalf("byte cap %d below rune cap %d: ASCII IDs at the rune cap would be rejected",
			AccountIDMaxBytes, AccountIDMaxRunes)
	}
	for n := 1; n <= AccountIDMaxRunes; n++ {
		if !AccountID(strings.Repeat("a", n)) {
			t.Fatalf("ASCII account id of %d runes rejected", n)
		}
	}
}
