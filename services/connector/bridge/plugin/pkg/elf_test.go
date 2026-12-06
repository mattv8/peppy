package pkg

import (
	"crypto/elliptic"
	"encoding/binary"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"testing"
)

func minimalELF(machine uint16, interpreter string) []byte {
	count := 1
	if interpreter != "" {
		count++
	}
	b := make([]byte, 64+56*count)
	copy(b, "\x7fELF")
	b[4], b[5], b[6] = 2, 1, 1
	binary.LittleEndian.PutUint16(b[16:], 2)
	binary.LittleEndian.PutUint16(b[18:], machine)
	binary.LittleEndian.PutUint32(b[20:], 1)
	binary.LittleEndian.PutUint64(b[24:], 1)
	binary.LittleEndian.PutUint64(b[32:], 64)
	binary.LittleEndian.PutUint16(b[54:], 56)
	binary.LittleEndian.PutUint16(b[56:], uint16(count))
	binary.LittleEndian.PutUint32(b[64:], 1)
	binary.LittleEndian.PutUint32(b[68:], 5)
	binary.LittleEndian.PutUint64(b[96:], uint64(len(b)))
	binary.LittleEndian.PutUint64(b[104:], uint64(len(b)))
	if interpreter != "" {
		binary.LittleEndian.PutUint32(b[120:], 3)
		binary.LittleEndian.PutUint64(b[128:], uint64(len(b)))
		binary.LittleEndian.PutUint64(b[152:], uint64(len(interpreter)+1))
		b = append(b, []byte(interpreter)...)
		b = append(b, 0)
	}
	return b
}

func TestExtractRejectsSignedInvalidProgram(t *testing.T) {
	program := []byte("#!/bin/sh\n")
	manifest := goodManifest()
	manifest["programs"] = map[string]any{
		"linux/amd64": map[string]any{"path": progRel, "sha256": sha256Hex(program)},
	}
	files := baseFiles(t, manifest)
	files[5].data = program
	archive := buildZip(t, files)
	key := newKey(t, elliptic.P256())
	p, err := Open(writeArchive(t, archive), Pin{PublicKey: &key.PublicKey, Signature: signFile(t, key, archive)})
	if err != nil {
		t.Fatal(err)
	}
	dir := filepath.Join(t.TempDir(), "out")
	makeRemovable(t, dir)
	if _, err := p.Extract(dir, "linux/amd64"); !errors.Is(err, ErrBad) {
		t.Fatalf("Extract: %v, want ErrBad", err)
	}
}

func TestValidateProgram(t *testing.T) {
	dynamic := minimalELF(62, "/lib64/ld-linux-x86-64.so.2")
	wrongMachine := minimalELF(183, "")
	class32 := minimalELF(62, "")
	class32[4] = 1
	bigEndian := minimalELF(62, "")
	bigEndian[5] = 2
	rel := minimalELF(62, "")
	binary.LittleEndian.PutUint16(rel[16:], 1)
	two := append([]byte(nil), dynamic[:176]...)
	two = append(two, dynamic[120:176]...)
	two = append(two, dynamic[176:]...)
	binary.LittleEndian.PutUint16(two[56:], 3)
	binary.LittleEndian.PutUint64(two[128:], 232)
	binary.LittleEndian.PutUint64(two[184:], 232)
	cases := []struct {
		name, platform string
		data           []byte
		good           bool
	}{
		{"script", "linux/amd64", []byte("#!/bin/sh\n"), false},
		{"machine", "linux/amd64", wrongMachine, false},
		{"class", "linux/amd64", class32, false},
		{"endian", "linux/amd64", bigEndian, false},
		{"relocatable", "linux/amd64", rel, false},
		{"musl", "linux/amd64", minimalELF(62, "/lib/ld-musl-x86_64.so.1"), false},
		{"two interpreters", "linux/amd64", two, false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "program")
			if err := os.WriteFile(path, tc.data, 0600); err != nil {
				t.Fatal(err)
			}
			err := validateProgram(path, tc.platform)
			if tc.good && err != nil || !tc.good && !errors.Is(err, ErrBad) {
				t.Fatalf("validateProgram: %v", err)
			}
		})
	}
}

func TestExecutableFixtures(t *testing.T) {
	if runtime.GOOS != "linux" {
		t.Skip("Linux ELF fixtures unavailable on this OS")
	}
	platform := "linux/" + runtime.GOARCH
	t.Run("static Go", func(t *testing.T) {
		goExe, err := exec.LookPath("go")
		if err != nil {
			t.Skip("Go toolchain absent")
		}
		dir := t.TempDir()
		source := filepath.Join(dir, "main.go")
		output := filepath.Join(dir, "program")
		if err := os.WriteFile(source, []byte("package main\nfunc main() {}\n"), 0600); err != nil {
			t.Fatal(err)
		}
		cmd := exec.Command(goExe, "build", "-o", output, source)
		cmd.Env = append(os.Environ(), "CGO_ENABLED=0")
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("go build: %v: %s", err, out)
		}
		if err := validateProgram(output, platform); err != nil {
			t.Fatal(err)
		}
	})
	t.Run("glibc true", func(t *testing.T) {
		if _, err := os.Stat("/bin/true"); os.IsNotExist(err) {
			t.Skip("/bin/true absent")
		} else if err != nil {
			t.Fatal(err)
		}
		if err := validateProgram("/bin/true", platform); err != nil {
			t.Fatal(err)
		}
	})
	t.Run("test binary", func(t *testing.T) {
		path, err := os.Executable()
		if err != nil {
			t.Fatal(err)
		}
		if err := validateProgram(path, platform); err != nil {
			t.Fatal(err)
		}
	})
}

func TestInvalidLoadSegments(t *testing.T) {
	base := minimalELF(62, "")
	cases := map[string]func([]byte){
		"header only": func(b []byte) { binary.LittleEndian.PutUint16(b[56:], 0) },
		"no load":     func(b []byte) { binary.LittleEndian.PutUint32(b[64:], 0) },
		"past end": func(b []byte) {
			binary.LittleEndian.PutUint64(b[72:], uint64(len(b)))
			binary.LittleEndian.PutUint64(b[96:], 1)
		},
		"filesz exceeds memsz": func(b []byte) { binary.LittleEndian.PutUint64(b[104:], 1) },
		"bad alignment":        func(b []byte) { binary.LittleEndian.PutUint64(b[112:], 3) },
		"misaligned":           func(b []byte) { binary.LittleEndian.PutUint64(b[112:], 4096); binary.LittleEndian.PutUint64(b[80:], 1) },
		"entry outside":        func(b []byte) { binary.LittleEndian.PutUint64(b[24:], uint64(len(b))) },
		"not executable":       func(b []byte) { binary.LittleEndian.PutUint32(b[68:], 4) },
		"bad phentsize":        func(b []byte) { binary.LittleEndian.PutUint16(b[54:], 0) },
	}
	for name, mutate := range cases {
		t.Run(name, func(t *testing.T) {
			b := append([]byte(nil), base...)
			mutate(b)
			path := filepath.Join(t.TempDir(), "elf")
			if err := os.WriteFile(path, b, 0600); err != nil {
				t.Fatal(err)
			}
			if err := validateProgram(path, "linux/amd64"); !errors.Is(err, ErrBad) {
				t.Fatalf("expected ErrBad: %v", err)
			}
		})
	}
}
