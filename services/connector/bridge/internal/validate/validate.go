// Package validate holds the predicates shared by the bridge's validators. Each package keeps its
// own error text and wraps these predicates, so messages and accepted values stay per package.
package validate

import (
	"strings"
	"unicode/utf8"

	"github.com/google/uuid"
)

// Text reports valid UTF-8 without NUL whose length in characters lies in min..max.
func Text(value string, min, max int) bool {
	chars := utf8.RuneCountInString(value)
	return utf8.ValidString(value) && chars >= min && chars <= max && strings.IndexByte(value, 0) < 0
}

// SnakeID reports 1 to max bytes of [a-z0-9_].
func SnakeID(value string, max int) bool {
	return asciiID(value, max, '_')
}

// NetworkID reports 1 to 32 bytes of [a-z0-9-].
func NetworkID(value string) bool {
	return asciiID(value, 32, '-')
}

// UUID reports the canonical lowercase hyphenated form.
func UUID(value string) bool {
	id, err := uuid.Parse(value)
	return err == nil && id.String() == value
}

// OneOf reports whether value equals one of allowed.
func OneOf[T ~string](value T, allowed ...T) bool {
	for _, candidate := range allowed {
		if value == candidate {
			return true
		}
	}
	return false
}

// asciiID reports 1 to max bytes of [a-z0-9] plus separator.
func asciiID(value string, max int, separator byte) bool {
	if len(value) < 1 || len(value) > max {
		return false
	}
	for i := 0; i < len(value); i++ {
		c := value[i]
		if !(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == separator) {
			return false
		}
	}
	return true
}
