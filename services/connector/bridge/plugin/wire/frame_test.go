package wire

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"testing"
)

func TestFrame(t *testing.T) {
	const id = "a33d1591-698e-4277-a382-7cb9a5770111"
	valid := Envelope{V: 1, ID: id, M: "init", B: json.RawMessage("{}")}
	var buf bytes.Buffer
	if err := WriteFrame(&buf, valid); err != nil {
		t.Fatal(err)
	}
	got, err := ReadFrame(&buf)
	if err != nil || got.ID != id || got.M != valid.M {
		t.Fatalf("round trip: %+v, %v", got, err)
	}
	for _, body := range []string{
		`{"v":2,"id":"` + id + `","m":"init"}`,
		`{"v":1,"id":"bad","m":"init"}`,
		`{"v":1,"id":"` + id + `","m":"init","re":"` + id + `"}`,
		`{`,
	} {
		var frame bytes.Buffer
		_ = binary.Write(&frame, binary.BigEndian, uint32(len(body)))
		frame.WriteString(body)
		if _, err := ReadFrame(&frame); err == nil {
			t.Errorf("accepted %q", body)
		}
	}
	var oversized bytes.Buffer
	_ = binary.Write(&oversized, binary.BigEndian, uint32(MaxFrame+1))
	if _, err := ReadFrame(&oversized); err == nil {
		t.Fatal("accepted oversized frame")
	}
}
