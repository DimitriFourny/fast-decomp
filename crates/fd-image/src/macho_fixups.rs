//! Mach-O fixups: the `LC_DYLD_INFO` rebase and bind opcode streams, and `LC_DYLD_CHAINED_FIXUPS`.
//!
//! Both describe the same two facts per pointer-sized slot: "this holds an address inside the
//! image" (a rebase, recorded as a pointer slot) or "this receives the address of an imported
//! symbol" (a bind, recorded as an import).

use crate::build::{Builder, IMPORT_WEAK, ImportRow, Name};
use crate::macho::{Blob, Libraries, Segment, Slice};
use crate::read::{self, Cursor, le16, le32, le64};
use crate::types::*;

type Parsed = Result<(), (&'static str, u64)>;

const REBASE_TYPE_POINTER: u8 = 1;
const BIND_TYPE_POINTER: u8 = 1;
const BIND_SYMBOL_FLAGS_WEAK_IMPORT: u8 = 1;

/// Where an opcode stream currently points.
struct Position<'a> {
    segments: &'a [Segment],
    /// Bounds of the current segment; a fixup must lie inside them.
    segment: (u64, u64),
    addr: u64,
}

impl<'a> Position<'a> {
    fn new(segments: &'a [Segment]) -> Position<'a> {
        Position { segments, segment: (0, 0), addr: 0 }
    }

    fn set(&mut self, segment: u8, offset: u64) -> Option<()> {
        let seg = self.segments.get(segment as usize).filter(|s| s.mapped)?;
        self.segment = (seg.vmaddr, seg.vmaddr.checked_add(seg.vmsize)?);
        self.addr = seg.vmaddr.wrapping_add(offset);
        Some(())
    }

    /// The current slot address, if a pointer there lies inside the segment.
    fn slot(&self) -> Option<u64> {
        let (start, end) = self.segment;
        (self.addr >= start && self.addr.checked_add(8)? <= end).then_some(self.addr)
    }

    fn advance(&mut self, by: u64) {
        self.addr = self.addr.wrapping_add(by);
    }
}

/// Fixups a stream may produce: a well-formed image has at most one per 8 bytes of file.
fn fixup_budget(b: &Builder<'_>) -> usize {
    b.data.len() / 8 + 1
}

/// Runs the rebase opcodes. An error's offset is relative to the stream.
pub(crate) fn rebase_opcodes(b: &mut Builder<'_>, segments: &[Segment], ops: &[u8]) -> Parsed {
    let mut budget = fixup_budget(b);
    let mut c = Cursor::new(ops);
    let mut pos = Position::new(segments);
    let mut kind = 0u8;
    while let Some(byte) = c.u8() {
        let at = c.pos() as u64 - 1;
        let truncated = ("rebase opcodes truncated", at);
        let (opcode, imm) = (byte & 0xf0, byte & 0x0f);
        // (how many slots, distance from one to the next)
        let (count, step) = match opcode {
            0x00 => break,
            0x10 => {
                kind = imm;
                continue;
            }
            0x20 => {
                let offset = c.uleb().ok_or(truncated)?;
                pos.set(imm, offset).ok_or(("rebase opcode names an invalid segment", at))?;
                continue;
            }
            0x30 => {
                pos.advance(c.uleb().ok_or(truncated)?);
                continue;
            }
            0x40 => {
                pos.advance(imm as u64 * 8);
                continue;
            }
            0x50 => (imm as u64, 8),
            0x60 => (c.uleb().ok_or(truncated)?, 8),
            0x70 => (1, c.uleb().ok_or(truncated)?.wrapping_add(8)),
            0x80 => {
                let count = c.uleb().ok_or(truncated)?;
                (count, c.uleb().ok_or(truncated)?.wrapping_add(8))
            }
            _ => return Err(("unknown rebase opcode", at)),
        };
        for _ in 0..count {
            let slot = pos.slot().ok_or(("rebase outside its segment", at))?;
            budget = budget.checked_sub(1).ok_or(("more rebases than the file can hold", at))?;
            if kind == REBASE_TYPE_POINTER {
                // The slot holds the target for the preferred base; zero-fill holds a null.
                let target = b.va_u64(slot).ok_or(("rebase of unreadable memory", at))?;
                b.t.pointer_slots.push(PointerSlot { slot, target });
            }
            pos.advance(step);
        }
    }
    Ok(())
}

/// Runs a bind opcode stream (`lazy`: the lazy-bind stream, whose entries each end with `DONE`).
pub(crate) fn bind_opcodes(
    b: &mut Builder<'_>,
    slice: Slice<'_>,
    segments: &[Segment],
    blob: Blob,
    lazy: bool,
    libraries: &Libraries,
) -> Parsed {
    let ops = blob.bytes(slice).ok_or(("bind opcodes outside the file", 0))?;
    let stream_file_off = slice.file_off + blob.off as u64;
    let mut budget = fixup_budget(b);
    let mut c = Cursor::new(ops);
    let mut pos = Position::new(segments);
    let (mut kind, mut ordinal, mut addend) = (BIND_TYPE_POINTER, 0i64, 0i64);
    let (mut name, mut weak) = (Name::EMPTY, false);
    while let Some(byte) = c.u8() {
        let at = c.pos() as u64 - 1;
        let truncated = ("bind opcodes truncated", at);
        let (opcode, imm) = (byte & 0xf0, byte & 0x0f);
        let (count, step) = match opcode {
            0x00 => {
                if lazy {
                    continue;
                }
                break;
            }
            0x10 => {
                ordinal = imm as i64;
                continue;
            }
            0x20 => {
                ordinal = c.uleb().ok_or(truncated)? as i64;
                continue;
            }
            0x30 => {
                // 0, or a negative special ordinal stored in the low four bits.
                ordinal = if imm == 0 { 0 } else { (0xf0 | imm) as i8 as i64 };
                continue;
            }
            0x40 => {
                weak = imm & BIND_SYMBOL_FLAGS_WEAK_IMPORT != 0;
                let start = stream_file_off + c.pos() as u64;
                let text = c.cstr().ok_or(truncated)?;
                name = b.cstr_in(start, start + text.len() as u64 + 1).unwrap_or(Name::EMPTY);
                continue;
            }
            0x50 => {
                kind = imm;
                continue;
            }
            0x60 => {
                addend = c.sleb().ok_or(truncated)?;
                continue;
            }
            0x70 => {
                let offset = c.uleb().ok_or(truncated)?;
                pos.set(imm, offset).ok_or(("bind opcode names an invalid segment", at))?;
                continue;
            }
            0x80 => {
                pos.advance(c.uleb().ok_or(truncated)?);
                continue;
            }
            0x90 => (1, 8),
            0xa0 => (1, c.uleb().ok_or(truncated)?.wrapping_add(8)),
            0xb0 => (1, imm as u64 * 8 + 8),
            0xc0 => {
                let count = c.uleb().ok_or(truncated)?;
                (count, c.uleb().ok_or(truncated)?.wrapping_add(8))
            }
            0xd0 => return Err(("threaded bind opcodes (early arm64e) are not supported", at)),
            _ => return Err(("unknown bind opcode", at)),
        };
        for _ in 0..count {
            let slot = pos.slot().ok_or(("bind outside its segment", at))?;
            budget = budget.checked_sub(1).ok_or(("more binds than the file can hold", at))?;
            if kind == BIND_TYPE_POINTER {
                let mut row = ImportRow::new(libraries.name(ordinal), name, slot);
                row.addend = addend;
                if weak {
                    row.flags |= IMPORT_WEAK;
                }
                b.t.imports.push(row);
            }
            pos.advance(step);
        }
    }
    Ok(())
}

// ---- chained fixups ----------------------------------------------------------------------------

const DYLD_CHAINED_PTR_ARM64E: u16 = 1;
const DYLD_CHAINED_PTR_64: u16 = 2;
const DYLD_CHAINED_PTR_64_OFFSET: u16 = 6;
const DYLD_CHAINED_PTR_ARM64E_USERLAND: u16 = 9;
const DYLD_CHAINED_PTR_ARM64E_USERLAND24: u16 = 12;
const DYLD_CHAINED_PTR_START_NONE: u16 = 0xffff;
const DYLD_CHAINED_PTR_START_MULTI: u16 = 0x8000;

const DYLD_CHAINED_IMPORT: u32 = 1;
const DYLD_CHAINED_IMPORT_ADDEND: u32 = 2;
const DYLD_CHAINED_IMPORT_ADDEND64: u32 = 3;

struct ChainedImport {
    ordinal: i64,
    weak: bool,
    name: Name,
    addend: i64,
}

/// What one 64-bit chain entry says.
enum Fixup {
    Rebase { target: u64 },
    Bind { ordinal: u32, addend: i64 },
}

/// Decodes a chain entry; returns the fixup and the distance to the next entry in strides.
fn decode(raw: u64, format: u16, image_base: u64) -> (Fixup, u64) {
    let bits = |lo: u32, width: u32| (raw >> lo) & ((1u64 << width) - 1);
    if matches!(format, DYLD_CHAINED_PTR_64 | DYLD_CHAINED_PTR_64_OFFSET) {
        let next = bits(51, 12);
        if raw >> 63 != 0 {
            return (Fixup::Bind { ordinal: bits(0, 24) as u32, addend: bits(24, 8) as i64 }, next);
        }
        // 36 bits of target and the top byte of the pointer, stored apart.
        let mut target = bits(0, 36) | (bits(36, 8) << 56);
        if format == DYLD_CHAINED_PTR_64_OFFSET {
            target = target.wrapping_add(image_base);
        }
        return (Fixup::Rebase { target }, next);
    }
    // The arm64e formats: bit 63 marks an authenticated pointer, bit 62 a bind.
    let next = bits(51, 11);
    let (auth, bind) = (raw >> 63 != 0, bits(62, 1) != 0);
    let fixup = match (bind, auth) {
        (true, _) => {
            let ordinal_bits = if format == DYLD_CHAINED_PTR_ARM64E_USERLAND24 { 24 } else { 16 };
            // Only plain binds have room for an addend: 19 bits, signed.
            let addend = if auth { 0 } else { ((bits(32, 19) << 45) as i64) >> 45 };
            Fixup::Bind { ordinal: bits(0, ordinal_bits) as u32, addend }
        }
        // An authenticated rebase always stores an offset from the image base.
        (false, true) => Fixup::Rebase { target: image_base.wrapping_add(bits(0, 32)) },
        (false, false) => {
            let mut target = bits(0, 43);
            if format != DYLD_CHAINED_PTR_ARM64E {
                target = target.wrapping_add(image_base);
            }
            Fixup::Rebase { target: target | (bits(43, 8) << 56) }
        }
    };
    (fixup, next)
}

/// Parses `LC_DYLD_CHAINED_FIXUPS`. An error's offset is a file offset or an address.
pub(crate) fn chained(b: &mut Builder<'_>, slice: Slice<'_>, blob: Blob, libraries: &Libraries) -> Parsed {
    let file_off = slice.file_off + blob.off as u64;
    let data = blob.bytes(slice).ok_or(("chained fixups outside the file", file_off))?;
    let header = read::slice(data, 0, 28).ok_or(("chained fixups header truncated", file_off))?;
    let (starts_off, imports_off, symbols_off) =
        (le32(header, 4) as u64, le32(header, 8) as u64, le32(header, 12) as u64);
    let (imports_count, imports_format, symbols_format) =
        (le32(header, 16) as u64, le32(header, 20), le32(header, 24));

    let mut imports: Vec<ChainedImport> = Vec::new();
    let mut import_error = None;
    if symbols_format != 0 {
        import_error = Some(("compressed chained-fixup symbol names are not supported", file_off));
    } else {
        let entry_size = match imports_format {
            DYLD_CHAINED_IMPORT => 4,
            DYLD_CHAINED_IMPORT_ADDEND => 8,
            DYLD_CHAINED_IMPORT_ADDEND64 => 16,
            _ => return Err(("unknown chained import format", file_off)),
        };
        let (entries, clamped) = read::records(data, imports_off, imports_count, entry_size);
        if clamped {
            import_error = Some(("chained import table truncated", file_off + imports_off));
        }
        let names = file_off + symbols_off;
        let names_end = file_off + data.len() as u64;
        imports.reserve(entries.len());
        for e in entries {
            // lib_ordinal, weak_import, name_offset bit-fields; ordinals are signed.
            let (ordinal, weak, name_off, addend) = match imports_format {
                DYLD_CHAINED_IMPORT_ADDEND64 => {
                    let v = le64(e, 0);
                    (v as u16 as i16 as i64, (v >> 16) & 1 != 0, v >> 32, le64(e, 8) as i64)
                }
                _ => {
                    let v = le32(e, 0);
                    let addend = if entry_size == 8 { le32(e, 4) as i32 as i64 } else { 0 };
                    (v as u8 as i8 as i64, (v >> 8) & 1 != 0, (v >> 9) as u64, addend)
                }
            };
            let name = b.cstr_in(names + name_off, names_end).unwrap_or(Name::EMPTY);
            imports.push(ChainedImport { ordinal, weak, name, addend });
        }
    }

    let starts = read::tail(data, starts_off).ok_or(("chained fixup starts outside the table", file_off))?;
    let segment_count = read::u32(starts, 0).ok_or(("chained fixup starts truncated", file_off))? as u64;
    let (offsets, _) = read::records(starts, 4, segment_count, 4);
    let image_base = b.t.image_base;
    let budget = fixup_budget(b);
    let mut fixups = 0usize;
    let mut bad_ordinals = 0u32;
    for seg_off in offsets.map(|o| le32(o, 0) as u64).filter(|&o| o != 0) {
        let seg = read::slice(starts, seg_off, 22)
            .ok_or(("chained segment info truncated", file_off + starts_off + seg_off))?;
        let (page_size, format) = (le16(seg, 4) as u64, le16(seg, 6));
        let (segment_offset, page_count) = (le64(seg, 8), le16(seg, 20) as u64);
        let stride = match format {
            DYLD_CHAINED_PTR_64 | DYLD_CHAINED_PTR_64_OFFSET => 4,
            DYLD_CHAINED_PTR_ARM64E
            | DYLD_CHAINED_PTR_ARM64E_USERLAND
            | DYLD_CHAINED_PTR_ARM64E_USERLAND24 => 8,
            _ => return Err(("unsupported chained pointer format", file_off + starts_off + seg_off)),
        };
        let (page_starts, _) = read::records(starts, seg_off + 22, page_count, 2);
        for (page, start) in page_starts.map(|s| le16(s, 0)).enumerate() {
            if start == DYLD_CHAINED_PTR_START_NONE {
                continue;
            }
            if start & DYLD_CHAINED_PTR_START_MULTI != 0 {
                return Err(("multi-start chained pages (32-bit) are not supported", file_off));
            }
            let page_va = image_base.wrapping_add(segment_offset).wrapping_add(page as u64 * page_size);
            let mut slot = page_va.wrapping_add(start as u64);
            loop {
                fixups += 1;
                if fixups > budget {
                    return Err(("more chained fixups than the file can hold", slot));
                }
                let raw = b
                    .va_slice(slot, 8)
                    .map(|s| le64(s, 0))
                    .ok_or(("chained fixup outside file-backed memory", slot))?;
                let (fixup, next) = decode(raw, format, image_base);
                match fixup {
                    Fixup::Rebase { target } => b.t.pointer_slots.push(PointerSlot { slot, target }),
                    Fixup::Bind { ordinal, addend } => match imports.get(ordinal as usize) {
                        Some(import) => {
                            let mut row = ImportRow::new(libraries.name(import.ordinal), import.name, slot);
                            row.addend = import.addend.wrapping_add(addend);
                            if import.weak {
                                row.flags |= IMPORT_WEAK;
                            }
                            b.t.imports.push(row);
                        }
                        None => bad_ordinals += 1,
                    },
                }
                if next == 0 {
                    break;
                }
                slot = slot.wrapping_add(next * stride);
            }
        }
    }
    if bad_ordinals > 0 {
        b.warn(Table::Imports, "chained binds naming an import outside the import table skipped", file_off);
    }
    match import_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x1_0000_0000;

    fn rebase(raw: u64, format: u16) -> (u64, u64) {
        match decode(raw, format, BASE) {
            (Fixup::Rebase { target }, next) => (target, next),
            (Fixup::Bind { .. }, _) => panic!("{raw:#x} decoded as a bind"),
        }
    }

    fn bind(raw: u64, format: u16) -> (u32, i64, u64) {
        match decode(raw, format, BASE) {
            (Fixup::Bind { ordinal, addend }, next) => (ordinal, addend, next),
            (Fixup::Rebase { .. }, _) => panic!("{raw:#x} decoded as a rebase"),
        }
    }

    #[test]
    fn generic_64_bit_pointers() {
        // target:36, high8:8, reserved:7, next:12, bind:1
        let raw = 0x1_0000_4010 | 0xab << 36 | 5 << 51;
        assert_eq!(rebase(raw, DYLD_CHAINED_PTR_64), (0x1_0000_4010 | 0xab << 56, 5), "an absolute address");
        let raw = 0x4010 | 0xab << 36 | 0xfff << 51;
        assert_eq!(
            rebase(raw, DYLD_CHAINED_PTR_64_OFFSET),
            ((BASE + 0x4010) | 0xab << 56, 0xfff),
            "an offset from the base"
        );
        // ordinal:24, addend:8, reserved:19, next:12, bind:1
        let raw = 1 << 63 | 0x12_3456 | 0x7f << 24 | 2 << 51;
        assert_eq!(bind(raw, DYLD_CHAINED_PTR_64), (0x12_3456, 0x7f, 2));
        assert_eq!(bind(raw, DYLD_CHAINED_PTR_64_OFFSET), (0x12_3456, 0x7f, 2));
    }

    #[test]
    fn arm64e_pointers() {
        // Plain rebase: target:43, high8:8, next:11, bind:0, auth:0.
        let raw = 0x1_0000_8000 | 0x80 << 43 | 0x7ff << 51;
        assert_eq!(
            rebase(raw, DYLD_CHAINED_PTR_ARM64E),
            (0x1_0000_8000 | 0x80 << 56, 0x7ff),
            "a virtual address"
        );
        assert_eq!(
            rebase(0x8000 | 3 << 51, DYLD_CHAINED_PTR_ARM64E_USERLAND),
            (BASE + 0x8000, 3),
            "an offset"
        );
        // Authenticated rebase: target:32 (always an offset), diversity:16, addrDiv:1, key:2, next:11.
        let raw = 1 << 63 | 0x8010 | 0xbeef << 32 | 1 << 48 | 2 << 49 | 1 << 51;
        for format in
            [DYLD_CHAINED_PTR_ARM64E, DYLD_CHAINED_PTR_ARM64E_USERLAND, DYLD_CHAINED_PTR_ARM64E_USERLAND24]
        {
            assert_eq!(rebase(raw, format), (BASE + 0x8010, 1));
        }
        // Plain bind: ordinal:16, zero:16, addend:19 (signed), next:11, bind:1.
        let raw = 1 << 62 | 0x1234 | 0x7_ffff << 32 | 4 << 51;
        assert_eq!(bind(raw, DYLD_CHAINED_PTR_ARM64E), (0x1234, -1, 4));
        assert_eq!(bind(1 << 62 | 7 | 0x100 << 32, DYLD_CHAINED_PTR_ARM64E_USERLAND), (7, 0x100, 0));
        // Authenticated bind: no addend; the diversity bits are not an addend.
        let raw = 1 << 63 | 1 << 62 | 0x42 | 0xffff << 32 | 1 << 51;
        assert_eq!(bind(raw, DYLD_CHAINED_PTR_ARM64E_USERLAND), (0x42, 0, 1));
        // The 24-bit ordinal format.
        let raw = 1 << 62 | 0xab_cdef;
        assert_eq!(bind(raw, DYLD_CHAINED_PTR_ARM64E_USERLAND24).0, 0xab_cdef);
        assert_eq!(bind(raw, DYLD_CHAINED_PTR_ARM64E_USERLAND).0, 0xcdef);
    }

    #[test]
    fn opcode_position_stays_inside_its_segment() {
        let segments = [
            Segment { vmaddr: 0, vmsize: BASE, mapped: false },
            Segment { vmaddr: BASE, vmsize: 0x1000, mapped: true },
        ];
        let mut pos = Position::new(&segments);
        assert_eq!(pos.slot(), None, "no segment selected yet");
        assert_eq!(pos.set(0, 0), None, "__PAGEZERO holds no fixups");
        assert_eq!(pos.set(2, 0), None);
        assert_eq!(pos.set(1, 0xff8), Some(()));
        assert_eq!(pos.slot(), Some(BASE + 0xff8));
        pos.advance(8);
        assert_eq!(pos.slot(), None, "a pointer no longer fits");
        // An addend that wraps the address to below the segment.
        pos.advance(u64::MAX - 0x2000);
        assert_eq!(pos.slot(), None);
        pos.advance(0x2001 - 0x1000);
        assert_eq!(pos.slot(), Some(BASE));
    }
}
