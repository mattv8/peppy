package protocol

import (
	"encoding/base64"
	"unicode/utf8"
)

// exactBase64 checks standard padded base64 that decodes to exactly size bytes.
func exactBase64(value string, size int) error {
	if len(value) != (size+2)/3*4 {
		return invalid("base64 length")
	}
	decoded, err := base64.StdEncoding.DecodeString(value)
	if err != nil || len(decoded) != size || base64.StdEncoding.EncodeToString(decoded) != value {
		return invalid("base64")
	}
	return nil
}

// decodeChunk bounds a media chunk by its encoded and decoded sizes and returns the bytes.
func decodeChunk(value string) ([]byte, error) {
	if len(value) > MediaChunkBase64MaxChars {
		return nil, invalid("media chunk size")
	}
	decoded, err := base64.StdEncoding.DecodeString(value)
	if err != nil || base64.StdEncoding.EncodeToString(decoded) != value {
		return nil, invalid("media chunk base64")
	}
	if len(decoded) > MediaChunkMaxBytes {
		return nil, invalid("media chunk size")
	}
	return decoded, nil
}

// checkText requires non-NUL text whose length in characters lies in min..max.
func checkText(value string, min, max int) error {
	chars := utf8.RuneCountInString(value)
	if chars < min || chars > max {
		return invalid("text bounds")
	}
	for i := 0; i < len(value); i++ {
		if value[i] == 0 {
			return invalid("text bounds")
		}
	}
	return nil
}

func checkOptionalText(value *string, min, max int) error {
	if value == nil {
		return nil
	}
	return checkText(*value, min, max)
}

// checkSnakeID requires 1 to max bytes of [a-z0-9_].
func checkSnakeID(value string, max int) error {
	if len(value) < 1 || len(value) > max {
		return invalid("identifier")
	}
	for i := 0; i < len(value); i++ {
		c := value[i]
		if !(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '_') {
			return invalid("identifier")
		}
	}
	return nil
}

// validateNetworkID requires 1 to 32 bytes of [a-z0-9-].
func validateNetworkID(value string) error {
	if len(value) < 1 || len(value) > 32 {
		return invalid("network id")
	}
	for i := 0; i < len(value); i++ {
		c := value[i]
		if !(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '-') {
			return invalid("network id")
		}
	}
	return nil
}

func validateNetworkIDs(networks []string) error {
	if len(networks) > NetworksMax {
		return invalid("networks")
	}
	for _, network := range networks {
		if err := validateNetworkID(network); err != nil {
			return err
		}
	}
	return nil
}

func oneOf(value string, allowed ...string) bool {
	for _, candidate := range allowed {
		if value == candidate {
			return true
		}
	}
	return false
}
