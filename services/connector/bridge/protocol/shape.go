package protocol

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"reflect"
	"strings"
	"unicode/utf8"
)

// rawMessageType marks a field whose shape is checked by its own decoder.
var rawMessageType = reflect.TypeOf(json.RawMessage{})

// checkStrictJSON refuses invalid UTF-8, malformed JSON, trailing data and duplicate object keys
// at every depth. encoding/json alone keeps the last duplicate silently.
// maxJSONDepth matches serde_json's default recursion limit, so both peers refuse the same
// deep documents.
const maxJSONDepth = 128

func checkStrictJSON(data []byte) error {
	if !utf8.Valid(data) {
		return ErrMalformed
	}
	if err := checkSurrogateEscapes(data); err != nil {
		return err
	}
	decoder := json.NewDecoder(bytes.NewReader(data))
	if err := walkJSONValue(decoder, 0); err != nil {
		return err
	}
	if _, err := decoder.Token(); err != io.EOF {
		return fmt.Errorf("%w: trailing data", ErrMalformed)
	}
	return nil
}

// checkSurrogateEscapes refuses lone surrogate escapes. encoding/json replaces them with U+FFFD,
// where serde_json refuses them.
func checkSurrogateEscapes(data []byte) error {
	inString := false
	for i := 0; i < len(data); i++ {
		switch c := data[i]; {
		case !inString:
			inString = c == '"'
		case c == '"':
			inString = false
		case c == '\\':
			if i+1 >= len(data) {
				return ErrMalformed
			}
			if data[i+1] != 'u' {
				i++
				continue
			}
			unit, ok := hex4(data, i+2)
			if !ok {
				return ErrMalformed
			}
			i += 5
			switch {
			case unit >= 0xDC00 && unit <= 0xDFFF:
				return ErrMalformed
			case unit >= 0xD800 && unit <= 0xDBFF:
				if i+6 >= len(data) || data[i+1] != '\\' || data[i+2] != 'u' {
					return ErrMalformed
				}
				low, ok := hex4(data, i+3)
				if !ok || low < 0xDC00 || low > 0xDFFF {
					return ErrMalformed
				}
				i += 6
			}
		}
	}
	return nil
}

func hex4(data []byte, start int) (int, bool) {
	if start < 0 || start+4 > len(data) {
		return 0, false
	}
	value := 0
	for _, c := range data[start : start+4] {
		switch {
		case c >= '0' && c <= '9':
			value = value*16 + int(c-'0')
		case c >= 'a' && c <= 'f':
			value = value*16 + int(c-'a') + 10
		case c >= 'A' && c <= 'F':
			value = value*16 + int(c-'A') + 10
		default:
			return 0, false
		}
	}
	return value, true
}

func walkJSONValue(decoder *json.Decoder, depth int) error {
	token, err := decoder.Token()
	if err != nil {
		return ErrMalformed
	}
	delimiter, isDelimiter := token.(json.Delim)
	if !isDelimiter {
		return nil
	}
	if depth >= maxJSONDepth {
		return fmt.Errorf("%w: nesting too deep", ErrMalformed)
	}
	switch delimiter {
	case '{':
		seen := map[string]struct{}{}
		for decoder.More() {
			keyToken, err := decoder.Token()
			if err != nil {
				return ErrMalformed
			}
			key, ok := keyToken.(string)
			if !ok {
				return ErrMalformed
			}
			if _, duplicate := seen[key]; duplicate {
				return fmt.Errorf("%w: duplicate object key", ErrMalformed)
			}
			seen[key] = struct{}{}
			if err := walkJSONValue(decoder, depth+1); err != nil {
				return err
			}
		}
	case '[':
		for decoder.More() {
			if err := walkJSONValue(decoder, depth+1); err != nil {
				return err
			}
		}
	}
	if _, err := decoder.Token(); err != nil {
		return ErrMalformed
	}
	return nil
}

// targetType returns the struct, slice or map type a decode target points at.
func targetType(target any) reflect.Type {
	return reflect.TypeOf(target).Elem()
}

// fieldSpec describes one exact JSON key of a struct.
type fieldSpec struct {
	typ      reflect.Type
	required bool
}

// structFields maps exact JSON names to their types. A field is required unless it is a
// pointer or is tagged omitempty, matching serde's Option handling in the Rust codec.
func structFields(t reflect.Type) map[string]fieldSpec {
	specs := make(map[string]fieldSpec, t.NumField())
	for i := 0; i < t.NumField(); i++ {
		field := t.Field(i)
		if !field.IsExported() {
			continue
		}
		tag := field.Tag.Get("json")
		if tag == "-" {
			continue
		}
		name, options, _ := strings.Cut(tag, ",")
		if name == "" {
			name = field.Name
		}
		omitEmpty := strings.Contains(","+options+",", ",omitempty,")
		specs[name] = fieldSpec{
			typ:      field.Type,
			required: !omitEmpty && field.Type.Kind() != reflect.Pointer,
		}
	}
	return specs
}

func isNull(raw json.RawMessage) bool {
	return string(bytes.TrimSpace(raw)) == "null"
}

// checkShape enforces what serde enforces on the Rust side: exact (case-sensitive) keys, required
// fields, object-only structs, and no null for non-optional values. encoding/json does none of
// these by default.
func checkShape(raw json.RawMessage, t reflect.Type) error {
	if t == rawMessageType {
		return nil
	}
	if t.Kind() == reflect.Pointer {
		if isNull(raw) {
			return nil
		}
		return checkShape(raw, t.Elem())
	}
	if isNull(raw) {
		return fmt.Errorf("%w: null is not allowed", ErrInvalid)
	}
	switch t.Kind() {
	case reflect.Struct:
		var fields map[string]json.RawMessage
		if err := json.Unmarshal(raw, &fields); err != nil || fields == nil {
			return fmt.Errorf("%w: expected an object", ErrInvalid)
		}
		specs := structFields(t)
		for name, value := range fields {
			spec, known := specs[name]
			if !known {
				return fmt.Errorf("%w: unknown field %q", ErrInvalid, name)
			}
			if err := checkShape(value, spec.typ); err != nil {
				return err
			}
		}
		for name, spec := range specs {
			if _, present := fields[name]; !present && spec.required {
				return fmt.Errorf("%w: missing field %q", ErrInvalid, name)
			}
		}
	case reflect.Slice:
		var items []json.RawMessage
		if err := json.Unmarshal(raw, &items); err != nil {
			return fmt.Errorf("%w: expected an array", ErrInvalid)
		}
		for _, item := range items {
			if err := checkShape(item, t.Elem()); err != nil {
				return err
			}
		}
	case reflect.Map:
		var entries map[string]json.RawMessage
		if err := json.Unmarshal(raw, &entries); err != nil || entries == nil {
			return fmt.Errorf("%w: expected an object", ErrInvalid)
		}
		for _, value := range entries {
			if err := checkShape(value, t.Elem()); err != nil {
				return err
			}
		}
	}
	return nil
}
