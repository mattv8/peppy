package pkg

import (
	"bytes"
	"debug/elf"
	"encoding/binary"
	"io"
	"os"
)

// validateProgram checks bounded ELF headers. The interpreter must be absent or the canonical
// Debian glibc loader for the declared platform; the kernel makes the final format decision.
func validateProgram(path, platform string) error {
	var machine elf.Machine
	var loader string
	switch platform {
	case "linux/amd64":
		machine, loader = elf.EM_X86_64, "/lib64/ld-linux-x86-64.so.2"
	case "linux/arm64":
		machine, loader = elf.EM_AARCH64, "/lib/ld-linux-aarch64.so.1"
	default:
		return badf("invalid executable platform")
	}
	f, err := os.Open(path)
	if err != nil {
		return err
	}
	defer f.Close()
	info, err := f.Stat()
	if err != nil {
		return err
	}
	size := uint64(info.Size())
	if size < 64 {
		return badf("invalid ELF header")
	}
	header := make([]byte, 64)
	if _, err := f.ReadAt(header, 0); err != nil {
		return err
	}
	if !bytes.Equal(header[:4], []byte("\x7fELF")) ||
		header[4] != byte(elf.ELFCLASS64) || header[5] != byte(elf.ELFDATA2LSB) ||
		header[6] != byte(elf.EV_CURRENT) ||
		binary.LittleEndian.Uint32(header[20:24]) != uint32(elf.EV_CURRENT) {
		return badf("invalid ELF header")
	}
	order := binary.LittleEndian
	typ := elf.Type(order.Uint16(header[16:18]))
	if (typ != elf.ET_EXEC && typ != elf.ET_DYN) || elf.Machine(order.Uint16(header[18:20])) != machine {
		return badf("invalid ELF type or machine")
	}
	offset := order.Uint64(header[32:40])
	entrySize := uint64(order.Uint16(header[54:56]))
	count := uint64(order.Uint16(header[56:58]))
	if count > 128 || entrySize != 56 || offset > size || count*entrySize > size-offset {
		return badf("invalid ELF program headers")
	}
	interp := false
	load := false
	entryExecutable := false
	entry := order.Uint64(header[24:32])
	var ph [56]byte
	for i := uint64(0); i < count; i++ {
		if _, err := f.ReadAt(ph[:], int64(offset+i*entrySize)); err != nil {
			if err == io.EOF {
				return badf("invalid ELF program headers")
			}
			return err
		}
		kind := elf.ProgType(order.Uint32(ph[:4]))
		if kind == elf.PT_LOAD {
			load = true
			start, addr := order.Uint64(ph[8:16]), order.Uint64(ph[16:24])
			filesz, memsz, align := order.Uint64(ph[32:40]), order.Uint64(ph[40:48]), order.Uint64(ph[48:56])
			if start > size || filesz > size-start || filesz > memsz ||
				(align > 1 && (align&(align-1) != 0 || start%align != addr%align)) {
				return badf("invalid ELF load segment")
			}
			if elf.ProgFlag(order.Uint32(ph[4:8]))&elf.PF_X != 0 && entry >= addr && entry-addr < memsz {
				entryExecutable = true
			}
		}
		if kind != elf.PT_INTERP {
			continue
		}
		if interp {
			return badf("invalid ELF interpreter")
		}
		interp = true
		start, length := order.Uint64(ph[8:16]), order.Uint64(ph[32:40])
		if length != uint64(len(loader)+1) || start > size || length > size-start {
			return badf("invalid ELF interpreter")
		}
		value := make([]byte, length)
		if _, err := f.ReadAt(value, int64(start)); err != nil {
			if err == io.EOF {
				return badf("invalid ELF interpreter")
			}
			return err
		}
		if !bytes.Equal(value, append([]byte(loader), 0)) {
			return badf("invalid ELF interpreter")
		}
	}
	if !load || !entryExecutable {
		return badf("invalid ELF executable entry")
	}
	return nil
}
