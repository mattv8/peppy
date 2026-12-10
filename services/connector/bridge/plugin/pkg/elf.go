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
	machine, loader, err := elfTarget(platform)
	if err != nil {
		return err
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
	if size < elfHeaderSize {
		return badf("invalid ELF header")
	}
	header := make([]byte, elfHeaderSize)
	if _, err := f.ReadAt(header, 0); err != nil {
		return err
	}
	if err := checkELFIdent(header); err != nil {
		return err
	}
	if err := checkELFTypeAndMachine(header, machine); err != nil {
		return err
	}
	table, err := readProgramTable(header, size)
	if err != nil {
		return err
	}
	return scanProgramHeaders(f, header, table, size, loader)
}

const (
	elfHeaderSize        = 64
	elfProgramHeaderSize = 56
	elfProgramHeadersMax = 128
)

// elfTarget returns the machine and the canonical interpreter path for a supported platform.
func elfTarget(platform string) (elf.Machine, string, error) {
	switch platform {
	case "linux/amd64":
		return elf.EM_X86_64, "/lib64/ld-linux-x86-64.so.2", nil
	case "linux/arm64":
		return elf.EM_AARCH64, "/lib/ld-linux-aarch64.so.1", nil
	default:
		return 0, "", badf("invalid executable platform")
	}
}

// checkELFIdent requires a little-endian 64-bit current-version ELF identity.
func checkELFIdent(header []byte) error {
	if !bytes.Equal(header[:4], []byte("\x7fELF")) ||
		header[4] != byte(elf.ELFCLASS64) || header[5] != byte(elf.ELFDATA2LSB) ||
		header[6] != byte(elf.EV_CURRENT) ||
		binary.LittleEndian.Uint32(header[20:24]) != uint32(elf.EV_CURRENT) {
		return badf("invalid ELF header")
	}
	return nil
}

// checkELFTypeAndMachine requires an executable or position-independent image for machine.
func checkELFTypeAndMachine(header []byte, machine elf.Machine) error {
	order := binary.LittleEndian
	typ := elf.Type(order.Uint16(header[16:18]))
	if (typ != elf.ET_EXEC && typ != elf.ET_DYN) || elf.Machine(order.Uint16(header[18:20])) != machine {
		return badf("invalid ELF type or machine")
	}
	return nil
}

// programTable locates the program header table: its file offset, entry size and entry count.
type programTable struct {
	offset, entrySize, count uint64
}

// readProgramTable bounds the program header table by the file size.
func readProgramTable(header []byte, size uint64) (programTable, error) {
	order := binary.LittleEndian
	table := programTable{
		offset:    order.Uint64(header[32:40]),
		entrySize: uint64(order.Uint16(header[54:56])),
		count:     uint64(order.Uint16(header[56:58])),
	}
	if table.count > elfProgramHeadersMax || table.entrySize != elfProgramHeaderSize ||
		table.offset > size || table.count*table.entrySize > size-table.offset {
		return programTable{}, badf("invalid ELF program headers")
	}
	return table, nil
}

// scanProgramHeaders checks every program header. It requires one valid PT_LOAD segment that
// contains the entry point as executable code, and at most one PT_INTERP that names the loader.
func scanProgramHeaders(f *os.File, header []byte, table programTable, size uint64, loader string) error {
	order := binary.LittleEndian
	entry := order.Uint64(header[24:32])
	interp := false
	load := false
	entryExecutable := false
	ph := make([]byte, elfProgramHeaderSize)
	for i := uint64(0); i < table.count; i++ {
		if err := readELFAt(f, ph, int64(table.offset+i*table.entrySize), "invalid ELF program headers"); err != nil {
			return err
		}
		kind := elf.ProgType(order.Uint32(ph[:4]))
		if kind == elf.PT_LOAD {
			load = true
			executable, err := checkLoadSegment(ph, size, entry)
			if err != nil {
				return err
			}
			entryExecutable = entryExecutable || executable
		}
		if kind != elf.PT_INTERP {
			continue
		}
		if interp {
			return badf("invalid ELF interpreter")
		}
		interp = true
		if err := checkInterpreter(f, ph, size, loader); err != nil {
			return err
		}
	}
	if !load || !entryExecutable {
		return badf("invalid ELF executable entry")
	}
	return nil
}

// checkLoadSegment bounds a PT_LOAD header and reports whether it maps the entry point executable.
func checkLoadSegment(ph []byte, size, entry uint64) (bool, error) {
	order := binary.LittleEndian
	start, addr := order.Uint64(ph[8:16]), order.Uint64(ph[16:24])
	filesz, memsz, align := order.Uint64(ph[32:40]), order.Uint64(ph[40:48]), order.Uint64(ph[48:56])
	if start > size || filesz > size-start || filesz > memsz ||
		(align > 1 && (align&(align-1) != 0 || start%align != addr%align)) {
		return false, badf("invalid ELF load segment")
	}
	executable := elf.ProgFlag(order.Uint32(ph[4:8]))&elf.PF_X != 0 && entry >= addr && entry-addr < memsz
	return executable, nil
}

// checkInterpreter requires the PT_INTERP string to be exactly the platform loader path.
func checkInterpreter(f *os.File, ph []byte, size uint64, loader string) error {
	order := binary.LittleEndian
	start, length := order.Uint64(ph[8:16]), order.Uint64(ph[32:40])
	if length != uint64(len(loader)+1) || start > size || length > size-start {
		return badf("invalid ELF interpreter")
	}
	value := make([]byte, length)
	if err := readELFAt(f, value, int64(start), "invalid ELF interpreter"); err != nil {
		return err
	}
	if !bytes.Equal(value, append([]byte(loader), 0)) {
		return badf("invalid ELF interpreter")
	}
	return nil
}

// readELFAt fills buf from off. A short file reports invalid with the given message.
func readELFAt(f *os.File, buf []byte, off int64, invalid string) error {
	if _, err := f.ReadAt(buf, off); err != nil {
		if err == io.EOF {
			return badf("%s", invalid)
		}
		return err
	}
	return nil
}
