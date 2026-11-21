//! Minimal `.eh_frame` reader: FDE address ranges and LSDA pointers.
//!
//! Call-frame instructions are not interpreted; only what bounds functions is read. Handles the
//! 32 and 64-bit record lengths, CIE versions 1, 3 and 4, the `z`, `R`, `P`, `L`, `S`, `B`, `G` and
//! `eh` augmentations, and every pointer encoding except the text- and function-relative bases
//! (which compilers for x86-64 do not emit in `.eh_frame`).

use crate::build::Builder;
use crate::read::{self, Cursor};
use crate::types::*;

const DW_EH_PE_OMIT: u8 = 0xff;
const DW_EH_PE_PCREL: u8 = 0x10;
const DW_EH_PE_DATAREL: u8 = 0x30;
const DW_EH_PE_ALIGNED: u8 = 0x50;
const DW_EH_PE_INDIRECT: u8 = 0x80;

/// What an FDE needs from its CIE.
#[derive(Clone, Copy)]
struct Cie {
    fde_encoding: u8,
    lsda_encoding: u8,
    /// The CIE has a `z` augmentation, so its FDEs carry an augmentation length.
    sized_augmentation: bool,
}

struct Encoded {
    /// The stored number before the base is applied: 0 conventionally means "none".
    raw: u64,
    value: u64,
}

/// Reads a `DW_EH_PE_*` encoded pointer at the cursor. `field_va` is the address of the field
/// itself, `datarel` the base of data-relative values.
fn read_encoded(
    b: &Builder<'_>,
    c: &mut Cursor<'_>,
    encoding: u8,
    field_va: u64,
    datarel: u64,
) -> Option<Encoded> {
    if encoding == DW_EH_PE_OMIT {
        return None;
    }
    let base = match encoding & 0x70 {
        0 => 0,
        DW_EH_PE_PCREL => field_va,
        DW_EH_PE_DATAREL => datarel,
        DW_EH_PE_ALIGNED => {
            c.skip(field_va.wrapping_neg() & 7)?;
            0
        }
        _ => return None,
    };
    let raw = match encoding & 0x0f {
        0x00 | 0x04 | 0x0c => c.u64()?,
        0x01 => c.uleb()?,
        0x02 => c.u16()? as u64,
        0x03 => c.u32()? as u64,
        0x09 => c.sleb()? as u64,
        0x0a => c.u16()? as i16 as u64,
        0x0b => c.u32()? as i32 as u64,
        _ => return None,
    };
    let mut value = base.wrapping_add(raw);
    if encoding & DW_EH_PE_INDIRECT != 0 && raw != 0 {
        value = b.va_pointer(value)?;
    }
    Some(Encoded { raw, value })
}

/// Address of `.eh_frame` as recorded in `.eh_frame_hdr` (the `PT_GNU_EH_FRAME` segment).
pub(crate) fn start_from_hdr(b: &Builder<'_>, hdr_va: u64) -> Option<u64> {
    let hdr = b.va_slice(hdr_va, 4)?;
    let (version, ptr_encoding) = (hdr[0], hdr[1]);
    if version != 1 {
        return None;
    }
    let field_va = hdr_va.checked_add(4)?;
    let mut c = Cursor::new(b.t.map.tail(b.data, field_va)?);
    read_encoded(b, &mut c, ptr_encoding, field_va, hdr_va).map(|p| p.value)
}

/// Record header: returns the body range `(id_offset, end)` of the record at `pos`, or `None` at
/// a terminator or when the record leaves the table.
fn record_body(table: &[u8], pos: usize) -> Option<(usize, usize)> {
    let len32 = read::u32(table, pos as u64)?;
    let (body, len) = match len32 {
        0 => return None,
        0xffff_ffff => (pos.checked_add(12)?, usize::try_from(read::u64(table, pos as u64 + 4)?).ok()?),
        n => (pos.checked_add(4)?, n as usize),
    };
    let end = body.checked_add(len)?;
    (end <= table.len() && len >= 4).then_some((body, end))
}

fn parse_cie(b: &Builder<'_>, table: &[u8], table_va: u64, pos: usize, datarel: u64) -> Option<Cie> {
    let (body, end) = record_body(table, pos)?;
    let mut c = Cursor::at(table.get(..end)?, body);
    if c.u32()? != 0 {
        return None; // not a CIE
    }
    let version = c.u8()?;
    let augmentation = c.cstr()?;
    if version == 4 {
        c.skip(2)?; // address_size, segment_selector_size
    }
    let mut chars = augmentation;
    if chars.starts_with(b"eh") {
        c.skip(8)?; // the obsolete EH data word
        chars = chars.get(2..)?;
    }
    c.uleb()?; // code alignment factor
    c.sleb()?; // data alignment factor
    if version == 1 {
        c.u8()?;
    } else {
        c.uleb()?;
    }
    let mut cie = Cie { fde_encoding: 0, lsda_encoding: DW_EH_PE_OMIT, sized_augmentation: false };
    let Some((b'z', rest)) = chars.split_first() else { return Some(cie) };
    cie.sized_augmentation = true;
    c.uleb()?; // augmentation data length
    for &ch in rest {
        match ch {
            b'R' => cie.fde_encoding = c.u8()?,
            b'L' => cie.lsda_encoding = c.u8()?,
            b'P' => {
                let encoding = c.u8()?;
                // The personality pointer is skipped, not resolved; never dereference it here.
                let field_va = table_va.wrapping_add(c.pos() as u64);
                read_encoded(b, &mut c, encoding & !DW_EH_PE_INDIRECT, field_va, datarel)?;
            }
            b'S' | b'B' | b'G' => {}
            // An unknown letter has data of unknown size; what was read so far still holds
            // because the letters are ordered and `R`/`L` are fixed by the length prefix.
            _ => break,
        }
    }
    Some(cie)
}

/// Walks the CIE/FDE records of `table` (mapped at `table_va`) and pushes one hint per FDE.
///
/// `bounded` tells whether the table length is authoritative (a section header) or just "the rest
/// of the mapping"; only in the first case does parsing continue past a zero terminator.
pub(crate) fn parse(b: &mut Builder<'_>, table: &[u8], table_va: u64, datarel: u64, bounded: bool) {
    let mut cached: Option<(usize, Cie)> = None;
    let mut pos = 0usize;
    let mut skipped = 0u32;
    while pos + 4 <= table.len() {
        let Some((body, end)) = record_body(table, pos) else {
            if read::u32(table, pos as u64) == Some(0) {
                if bounded {
                    pos += 4;
                    continue;
                }
            } else {
                b.warn(Table::Unwind, ".eh_frame record leaves the table", table_va.wrapping_add(pos as u64));
            }
            break;
        };
        let record = pos;
        pos = end;
        let Some(id) = read::u32(table, body as u64) else { break };
        if id == 0 {
            continue; // a CIE; parsed when an FDE refers to it
        }
        // The CIE pointer is the distance back from its own field.
        let Some(cie_pos) = body.checked_sub(id as usize) else {
            skipped += 1;
            continue;
        };
        let cie = match cached {
            Some((at, cie)) if at == cie_pos => Some(cie),
            _ => parse_cie(b, table, table_va, cie_pos, datarel),
        };
        let Some(cie) = cie else {
            skipped += 1;
            continue;
        };
        cached = Some((cie_pos, cie));
        if fde(b, table, table_va, record, body, end, cie, datarel).is_none() {
            skipped += 1;
        }
    }
    if skipped > 0 {
        b.warn(Table::Unwind, "unreadable .eh_frame FDEs skipped", table_va);
    }
}

#[allow(clippy::too_many_arguments)]
fn fde(
    b: &mut Builder<'_>,
    table: &[u8],
    table_va: u64,
    record: usize,
    body: usize,
    end: usize,
    cie: Cie,
    datarel: u64,
) -> Option<()> {
    let mut c = Cursor::at(table.get(..end)?, body + 4);
    let va_of = |c: &Cursor<'_>| table_va.wrapping_add(c.pos() as u64);
    let field_va = va_of(&c);
    let start = read_encoded(b, &mut c, cie.fde_encoding, field_va, datarel)?.value;
    // The range uses the value format of the encoding without its base.
    let size = read_encoded(b, &mut c, cie.fde_encoding & 0x0f, 0, datarel)?.raw;
    let mut lsda = 0;
    if cie.sized_augmentation {
        c.uleb()?;
        if cie.lsda_encoding != DW_EH_PE_OMIT {
            let field_va = va_of(&c);
            if let Some(p) = read_encoded(b, &mut c, cie.lsda_encoding, field_va, datarel)
                && p.raw != 0
            {
                lsda = p.value;
            }
        }
    }
    // A discarded function leaves an FDE with an empty or unmapped range (linker garbage
    // collection); it describes no code.
    if size == 0 || !b.t.map.is_executable(start) {
        return Some(());
    }
    let hint = FuncHint {
        start,
        end: start.saturating_add(size),
        source: HintSource::EhFrame,
        flags: HintFlags::NONE,
        unwind: crate::build::NO_INDEX,
    };
    if lsda == 0 {
        b.t.hints.push(hint);
    } else {
        let unwind = UnwindInfo {
            record: table_va.wrapping_add(record as u64),
            handler: 0,
            lsda,
            chain_root: 0,
            prolog_size: 0,
            frame_reg: None,
            frame_offset: 0,
            version: 0,
        };
        b.hint_with_unwind(FuncHint { flags: HintFlags::LSDA, ..hint }, unwind);
    }
    Some(())
}
