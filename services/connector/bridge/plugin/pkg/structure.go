package pkg

import (
	"cmp"
	"encoding/binary"
	"slices"
)

// Raw ZIP layout limits. scanStructure runs before archive/zip, so the entry count and directory
// size are bounded before any record is allocated.
const (
	eocdSig        = "PK\x05\x06"
	zip64Locator   = "PK\x06\x07"
	cdhSig         = "PK\x01\x02"
	lfhSig         = "PK\x03\x04"
	ddSig          = "PK\x07\x08"
	eocdLen        = 22
	cdhLen         = 46
	lfhLen         = 30
	maxComment     = 0xFFFF
	maxCDRecord    = cdhLen + 3*0xFFFF
	maxCDBytes     = MaxEntries * maxCDRecord
	flagDescriptor = 0x8
)

// record is one central directory entry, as written. data is the offset of the payload, which
// archive/zip must report as its DataOffset.
type record struct {
	name   string
	flags  uint16
	method uint16
	local  uint64
	csize  uint64
	data   uint64
}

// scanStructure bounds the end of central directory and the central directory, then checks each
// local range (header, payload, data descriptor) is inside the archive body, pairwise disjoint and
// before the central directory. It rejects ZIP64 and multi-disk archives. It returns the records in
// directory order.
func scanStructure(data []byte) ([]record, error) {
	eocd, err := findEOCD(data)
	if err != nil {
		return nil, err
	}
	if eocd >= 20 && string(data[eocd-20:eocd-16]) == zip64Locator {
		return nil, badf("ZIP64 archives are not supported")
	}
	disk := le16(data[eocd+4:])
	cdDisk := le16(data[eocd+6:])
	diskEntries := le16(data[eocd+8:])
	entries := le16(data[eocd+10:])
	cdSize := le32(data[eocd+12:])
	cdOff := le32(data[eocd+16:])
	if disk != 0 || cdDisk != 0 || diskEntries != entries {
		return nil, badf("multi-disk archives are not supported")
	}
	if entries == 0xFFFF || cdSize == 0xFFFFFFFF || cdOff == 0xFFFFFFFF {
		return nil, badf("ZIP64 archives are not supported")
	}
	if entries > MaxEntries {
		return nil, badf("archive declares %d entries, more than %d", entries, MaxEntries)
	}
	if cdSize > maxCDBytes {
		return nil, badf("central directory is larger than %d bytes", maxCDBytes)
	}
	if uint64(cdOff)+uint64(cdSize) != uint64(eocd) {
		return nil, badf("central directory does not end where the end record begins")
	}
	records, err := walkCentralDirectory(data[cdOff:cdOff+cdSize], entries)
	if err != nil {
		return nil, err
	}
	if err := checkLocalRanges(data, records, uint64(cdOff)); err != nil {
		return nil, err
	}
	return records, nil
}

// findEOCD returns the offset of the one end-of-central-directory record. The search window is the
// last 64 KiB plus the record itself. Exactly one end signature may appear in that window, and its
// declared comment length must end exactly at EOF, so no other reader can pick a different record.
func findEOCD(data []byte) (int, error) {
	n := len(data)
	if n < eocdLen {
		return 0, badf("too short to be a ZIP archive")
	}
	lowest := max(0, n-eocdLen-maxComment)
	found := -1
	for i := lowest; i+4 <= n; i++ {
		if string(data[i:i+4]) != eocdSig {
			continue
		}
		if found >= 0 {
			return 0, badf("more than one end of central directory signature")
		}
		found = i
	}
	if found < 0 || found+eocdLen > n {
		return 0, badf("no end of central directory")
	}
	if found+eocdLen+int(le16(data[found+20:])) != n {
		return 0, badf("end of central directory comment does not end at EOF")
	}
	return found, nil
}

// walkCentralDirectory parses exactly want records that fill cd with no trailing bytes.
func walkCentralDirectory(cd []byte, want uint16) ([]record, error) {
	records := make([]record, 0, want)
	for pos := 0; pos < len(cd); {
		if len(records) == int(want) {
			return nil, badf("central directory holds more records than the %d declared", want)
		}
		if len(cd)-pos < cdhLen {
			return nil, badf("truncated central directory record")
		}
		h := cd[pos:]
		if string(h[:4]) != cdhSig {
			return nil, badf("bad central directory signature")
		}
		nl := int(le16(h[28:]))
		el := int(le16(h[30:]))
		cl := int(le16(h[32:]))
		size := cdhLen + nl + el + cl
		if size > len(cd)-pos {
			return nil, badf("truncated central directory record")
		}
		if le32(h[20:]) == 0xFFFFFFFF || le32(h[24:]) == 0xFFFFFFFF || le32(h[42:]) == 0xFFFFFFFF {
			return nil, badf("ZIP64 archives are not supported")
		}
		records = append(records, record{
			name:   string(h[cdhLen : cdhLen+nl]),
			flags:  le16(h[8:]),
			method: le16(h[10:]),
			local:  uint64(le32(h[42:])),
			csize:  uint64(le32(h[20:])),
		})
		pos += size
	}
	if len(records) != int(want) {
		return nil, badf("central directory holds %d records, end of central directory declares %d", len(records), want)
	}
	return records, nil
}

// checkLocalRanges checks each entry's local header, payload and data descriptor, and that the
// resulting ranges lie before the central directory at cd and are pairwise disjoint.
func checkLocalRanges(data []byte, records []record, cd uint64) error {
	type localRange struct {
		start, end uint64
		name       string
	}
	ranges := make([]localRange, 0, len(records))
	for i := range records {
		r := &records[i]
		if r.local+lfhLen > cd {
			return badf("entry %q has a local header outside the archive body", r.name)
		}
		h := data[r.local:]
		if string(h[:4]) != lfhSig {
			return badf("entry %q has a bad local header signature", r.name)
		}
		nl := uint64(le16(h[26:]))
		el := uint64(le16(h[28:]))
		if r.local+lfhLen+nl > cd {
			return badf("entry %q has a local name outside the archive body", r.name)
		}
		if string(h[lfhLen:lfhLen+int(nl)]) != r.name {
			return badf("entry %q local name differs from the central directory", r.name)
		}
		end := r.local + lfhLen + nl + el + r.csize
		if end > cd {
			return badf("entry %q data runs into the central directory", r.name)
		}
		if r.flags&flagDescriptor != 0 {
			end += descriptorLen(data, end, cd)
			if end > cd {
				return badf("entry %q data descriptor runs into the central directory", r.name)
			}
		}
		r.data = r.local + lfhLen + nl + el
		ranges = append(ranges, localRange{start: r.local, end: end, name: r.name})
	}
	slices.SortFunc(ranges, func(a, b localRange) int { return cmp.Compare(a.start, b.start) })
	for i := 1; i < len(ranges); i++ {
		if ranges[i].start < ranges[i-1].end {
			return badf("entries %q and %q overlap", ranges[i-1].name, ranges[i].name)
		}
	}
	return nil
}

// descriptorLen returns the data descriptor length at pos: 16 with a signature, otherwise 12.
// Bytes beyond cd are not read; a truncated descriptor is reported by the caller's bounds check.
func descriptorLen(data []byte, pos, cd uint64) uint64 {
	if pos+4 <= cd && string(data[pos:pos+4]) == ddSig {
		return 16
	}
	return 12
}

func le16(b []byte) uint16 {
	return binary.LittleEndian.Uint16(b)
}

func le32(b []byte) uint32 {
	return binary.LittleEndian.Uint32(b)
}
