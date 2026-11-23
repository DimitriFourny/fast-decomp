//! MSVC exception-handling data behind PE unwind records: which language-specific handler each
//! record names, recognised by the data it is given, and the *funclets* that data lists (catch
//! blocks, unwind actions, SEH filters and `__finally` blocks: code the handler calls with the
//! parent function's frame in `rdx`). See docs/internals/MSVC.md.
//!
//! The handlers are statically linked functions without a name, so a handler is classified by
//! its data: every record that names it must parse as one format, with every address it holds
//! in executable memory and every table inside the file.
//!
//! - C++ `__CxxFrameHandler3` (and `__GSHandlerCheck_EH`): the data starts with the RVA of a
//!   `FuncInfo` whose first word is the magic `0x19930520..=0x19930522`.
//! - C++ `__CxxFrameHandler4` (and `__GSHandlerCheck_EH4`): the RVA of a compressed `FuncInfo4`
//!   in read-only data (`/d2FH4`, the default since Visual Studio 2019).
//! - SEH `__C_specific_handler` (and `__GSHandlerCheck_SEH`): a scope table, a count and
//!   `(begin, end, handler, target)` RVAs.
//!
//! `__GSHandlerCheck` alone (a cookie offset) matches none of them and lists no funclet.

use std::cell::Cell;

use crate::build::Builder;
use crate::types::{ExceptionHandler, Funclet, FuncletKind, HandlerKind};

/// Largest count accepted in any table (states, try blocks, handlers, scopes).
const MAX_ENTRIES: u32 = 1 << 16;

/// One record with a handler: function start and the address of the handler's data.
pub(crate) struct Record {
    pub start: u64,
    pub handler: u64,
    pub data: u64,
}

/// Classifies the handlers of `records` and collects the funclets their data lists.
pub(crate) fn analyse(b: &mut Builder<'_>, records: &mut [Record]) {
    records.sort_unstable_by_key(|r| (r.handler, r.start));
    let mut funclets = Vec::new();
    let mut handlers = Vec::new();
    // Every field read costs one unit: records of a hostile file may all name one huge table.
    let budget = Cell::new(4 * b.data.len() as u64 + 4096);
    let mut at = 0;
    while at < records.len() {
        let handler = records[at].handler;
        let end = at + records[at..].iter().take_while(|r| r.handler == handler).count();
        let group = &records[at..end];
        at = end;
        let reader = Reader { b, budget: &budget };
        let kind = [HandlerKind::CxxFh3, HandlerKind::CxxFh4, HandlerKind::Seh]
            .into_iter()
            .find(|&kind| group.iter().all(|r| reader.parse(kind, r, &mut |_| {}).is_some()));
        let Some(kind) = kind else { continue };
        for r in group {
            reader
                .parse(kind, r, &mut |(start, kind)| funclets.push(Funclet { start, parent: r.start, kind }));
        }
        handlers.push(ExceptionHandler { va: handler, kind, functions: group.len() as u32 });
    }
    funclets.sort_unstable_by_key(|f| (f.start, f.parent, f.kind));
    funclets.dedup();
    b.t.exception_handlers = handlers;
    b.t.funclets = funclets;
}

/// Bounds-checked reads through the address map, within a budget.
struct Reader<'b, 'd> {
    b: &'b Builder<'d>,
    budget: &'b Cell<u64>,
}

impl Reader<'_, '_> {
    fn base(&self) -> u64 {
        self.b.t.image_base
    }

    fn spend(&self) -> Option<()> {
        let left = self.budget.get().checked_sub(1)?;
        self.budget.set(left);
        Some(())
    }

    fn u32(&self, va: u64) -> Option<u32> {
        self.spend()?;
        self.b.va_u32(va)
    }

    fn u8(&self, va: u64) -> Option<u8> {
        self.spend()?;
        self.b.va_slice(va, 1).map(|s| s[0])
    }

    /// An RVA that must name executable memory.
    fn code(&self, rva: u32) -> Option<u64> {
        let va = self.base().checked_add(u64::from(rva))?;
        self.b.t.map.is_executable(va).then_some(va)
    }

    /// An RVA that must name read-only, non-executable file-backed data.
    fn table(&self, rva: u32) -> Option<u64> {
        let va = self.base().checked_add(u64::from(rva))?;
        let perm = self.b.t.map.perm(va);
        let ok =
            perm.readable() && !perm.writable() && !perm.executable() && self.b.va_slice(va, 1).is_some();
        ok.then_some(va)
    }

    /// FH4's compressed unsigned integer: the low bits of the first byte give the length.
    fn compressed(&self, at: &mut u64) -> Option<u32> {
        const LENGTH: [u8; 16] = [1, 2, 1, 3, 1, 2, 1, 4, 1, 2, 1, 3, 1, 2, 1, 5];
        let first = self.u8(*at)?;
        let len = LENGTH[usize::from(first & 15)];
        let value = if len == 5 {
            self.u32(at.checked_add(1)?)?
        } else {
            let bytes = self.b.va_slice(*at, u64::from(len))?;
            let raw = bytes.iter().rev().fold(0u32, |v, &byte| v << 8 | u32::from(byte));
            raw >> len
        };
        *at = at.checked_add(u64::from(len))?;
        Some(value)
    }

    fn int(&self, at: &mut u64) -> Option<u32> {
        let value = self.u32(*at)?;
        *at = at.checked_add(4)?;
        Some(value)
    }

    fn count(&self, at: &mut u64) -> Option<u32> {
        self.compressed(at).filter(|&n| n <= MAX_ENTRIES)
    }

    /// Parses the data of `record` as `kind`, reporting each funclet; `None` when it does not
    /// parse.
    fn parse(&self, kind: HandlerKind, r: &Record, found: &mut dyn FnMut((u64, FuncletKind))) -> Option<()> {
        match kind {
            HandlerKind::CxxFh3 => self.fh3(self.table(self.u32(r.data)?)?, found),
            HandlerKind::CxxFh4 => self.fh4(self.table(self.u32(r.data)?)?, found),
            HandlerKind::Seh => self.scopes(r.data, found),
        }
    }

    fn fh3(&self, info: u64, found: &mut dyn FnMut((u64, FuncletKind))) -> Option<()> {
        let field = |i: u64| self.u32(info.checked_add(4 * i)?);
        if !(0x1993_0520..=0x1993_0522).contains(&field(0)?) {
            return None;
        }
        let (states, unwind_map, tries, try_map) = (field(1)?, field(2)?, field(3)?, field(4)?);
        if states > MAX_ENTRIES || tries > MAX_ENTRIES {
            return None;
        }
        if states > 0 {
            let map = self.table(unwind_map)?;
            for i in 0..u64::from(states) {
                // { toState, action }
                let action = self.u32(map.checked_add(8 * i + 4)?)?;
                if action != 0 {
                    found((self.code(action)?, FuncletKind::Unwind));
                }
            }
        }
        if tries > 0 {
            let map = self.table(try_map)?;
            for i in 0..u64::from(tries) {
                // { tryLow, tryHigh, catchHigh, nCatches, dispHandlerArray }
                let entry = map.checked_add(20 * i)?;
                let (catches, array) = (self.u32(entry.checked_add(12)?)?, self.u32(entry.checked_add(16)?)?);
                if catches > MAX_ENTRIES {
                    return None;
                }
                let array = self.table(array)?;
                for k in 0..u64::from(catches) {
                    // { adjectives, dispType, dispCatchObj, dispOfHandler, dispFrame }
                    let handler = self.u32(array.checked_add(20 * k + 12)?)?;
                    found((self.code(handler)?, FuncletKind::Catch));
                }
            }
        }
        Some(())
    }

    fn fh4(&self, info: u64, found: &mut dyn FnMut((u64, FuncletKind))) -> Option<()> {
        const IS_CATCH: u8 = 1;
        const SEPARATED: u8 = 2;
        const BBT: u8 = 4;
        const UNWIND_MAP: u8 = 8;
        const TRY_BLOCK_MAP: u8 = 16;
        const RESERVED: u8 = 0x80;
        let header = self.u8(info)?;
        if header & RESERVED != 0 {
            return None;
        }
        let mut at = info.checked_add(1)?;
        if header & BBT != 0 {
            self.compressed(&mut at)?;
        }
        let unwind_map = if header & UNWIND_MAP != 0 { Some(self.int(&mut at)?) } else { None };
        let try_map = if header & TRY_BLOCK_MAP != 0 { Some(self.int(&mut at)?) } else { None };
        let ip_map = self.int(&mut at)?;
        if header & IS_CATCH != 0 {
            self.compressed(&mut at)?;
        }
        let mut states = 0;
        if let Some(map) = unwind_map {
            let mut at = self.table(map)?;
            states = self.count(&mut at)?;
            for _ in 0..states {
                let next_and_type = self.compressed(&mut at)?;
                match next_and_type & 3 {
                    // A destructor called with the object's frame offset (or a pointer to it).
                    1 | 2 => {
                        self.code(self.int(&mut at)?)?;
                        self.compressed(&mut at)?;
                    }
                    3 => found((self.code(self.int(&mut at)?)?, FuncletKind::Unwind)),
                    _ => {}
                }
            }
        }
        if let Some(map) = try_map {
            let mut at = self.table(map)?;
            for _ in 0..self.count(&mut at)? {
                for _ in 0..3 {
                    self.compressed(&mut at)?; // tryLow, tryHigh, catchHigh
                }
                let mut handlers = self.table(self.int(&mut at)?)?;
                for _ in 0..self.count(&mut handlers)? {
                    self.fh4_handler(&mut handlers, found)?;
                }
            }
        }
        if header & SEPARATED != 0 {
            // One IP-to-state map per separated part: `(part start, map)` RVAs.
            let mut at = self.table(ip_map)?;
            for _ in 0..self.count(&mut at)? {
                self.code(self.int(&mut at)?)?;
                self.ip_to_state(self.int(&mut at)?, states, unwind_map.is_some())?;
            }
            return Some(());
        }
        self.ip_to_state(ip_map, states, unwind_map.is_some())
    }

    /// An IP-to-state map: offsets, and states (stored plus one) within the unwind map.
    fn ip_to_state(&self, map: u32, states: u32, check_states: bool) -> Option<()> {
        let mut at = self.table(map)?;
        for _ in 0..self.count(&mut at)? {
            self.compressed(&mut at)?;
            let state = self.compressed(&mut at)?;
            if check_states && state > states {
                return None;
            }
        }
        Some(())
    }

    fn fh4_handler(&self, at: &mut u64, found: &mut dyn FnMut((u64, FuncletKind))) -> Option<()> {
        const ADJECTIVES: u8 = 1;
        const TYPE: u8 = 2;
        const CATCH_OBJECT: u8 = 4;
        const CONTINUATION_IS_RVA: u8 = 8;
        let header = self.u8(*at)?;
        *at = at.checked_add(1)?;
        let continuations = (header >> 4) & 3;
        if header & 0xc0 != 0 || continuations == 3 {
            return None;
        }
        if header & ADJECTIVES != 0 {
            self.compressed(at)?;
        }
        if header & TYPE != 0 {
            self.int(at)?;
        }
        if header & CATCH_OBJECT != 0 {
            self.compressed(at)?;
        }
        found((self.code(self.int(at)?)?, FuncletKind::Catch));
        for _ in 0..continuations {
            if header & CONTINUATION_IS_RVA != 0 {
                self.code(self.int(at)?)?;
            } else {
                self.compressed(at)?;
            }
        }
        Some(())
    }

    /// `__C_specific_handler`'s scope table: a filter funclet (or the constant 1) with the
    /// `__except` body as its target, or a `__finally` funclet without a target.
    fn scopes(&self, data: u64, found: &mut dyn FnMut((u64, FuncletKind))) -> Option<()> {
        let count = self.u32(data)?;
        if count == 0 || count > MAX_ENTRIES {
            return None;
        }
        for i in 0..u64::from(count) {
            let entry = data.checked_add(4 + 16 * i)?;
            let field = |k: u64| self.u32(entry.checked_add(4 * k)?);
            let (begin, end, handler, target) = (field(0)?, field(1)?, field(2)?, field(3)?);
            if begin >= end {
                return None;
            }
            self.code(begin)?;
            self.code(end - 1)?;
            match (handler, target) {
                (1, 0) => return None,
                (1, target) => {
                    self.code(target)?;
                }
                (handler, 0) => found((self.code(handler)?, FuncletKind::SehFinally)),
                (handler, target) => {
                    self.code(target)?;
                    found((self.code(handler)?, FuncletKind::SehFilter));
                }
            }
        }
        Some(())
    }
}
