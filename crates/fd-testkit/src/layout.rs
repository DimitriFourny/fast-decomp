//! The standard memory layout of a single-instruction test.

use crate::mem::{Memory, PAGE_SIZE, Perm};

/// Where the code page, the data region and the stack region of a test are.
///
/// The [instruction generator](crate::generate) needs all three below 2 GiB, so that absolute
/// 32-bit displacements, 32-bit addressing and RIP-relative addressing can all reach the data
/// region. The default is such a layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Read + execute. Holds the instruction under test at [`Layout::rip`].
    pub code: u64,
    pub code_len: u64,
    /// Read + write. Memory operands are steered into its middle half.
    pub data: u64,
    pub data_len: u64,
    /// Read + write. RSP starts in its middle unless an instruction uses RSP as an address.
    pub stack: u64,
    pub stack_len: u64,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            code: 0x1000_0000,
            code_len: PAGE_SIZE,
            data: 0x2000_0000,
            data_len: 4 * PAGE_SIZE,
            stack: 0x3000_0000,
            stack_len: 2 * PAGE_SIZE,
        }
    }
}

impl Layout {
    /// Address of the instruction under test: the middle of the code region, so that short
    /// backward and forward branches stay inside it.
    pub fn rip(&self) -> u64 {
        self.code + self.code_len / 2
    }

    /// The default initial stack pointer: the middle of the stack region, 16-byte aligned.
    pub fn rsp(&self) -> u64 {
        (self.stack + self.stack_len / 2) & !15
    }

    /// The middle of the data region, 64-byte aligned: a convenient address for hand-written
    /// tests.
    pub fn data_mid(&self) -> u64 {
        (self.data + self.data_len / 2) & !63
    }

    /// The three regions, zero-filled except for the code region, which is filled with `int3`
    /// and holds `instruction` at [`Layout::rip`].
    ///
    /// # Panics
    /// If the layout is invalid (unaligned or overlapping regions) or the instruction does not
    /// fit: both are mistakes in the test.
    pub fn memory(&self, instruction: &[u8]) -> Memory {
        let mut mem = Memory::new();
        let regions = [
            (self.code, self.code_len, Perm::Rx),
            (self.data, self.data_len, Perm::Rw),
            (self.stack, self.stack_len, Perm::Rw),
        ];
        for (addr, len, perm) in regions {
            if let Err(e) = mem.map(addr, len, perm) {
                panic!("invalid layout: {e}");
            }
        }
        if let Some(code) = mem.slice_mut(self.code, self.code_len as usize) {
            code.fill(0xCC);
        }
        assert!(mem.write(self.rip(), instruction), "instruction does not fit in the code region");
        mem
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_layout_builds_three_regions() {
        let l = Layout::default();
        let mem = l.memory(&[0x90]);
        assert_eq!(mem.regions().len(), 3);
        assert_eq!(mem.read(l.rip() - 1, 3), Some(&[0xCC, 0x90, 0xCC][..]));
        assert_eq!(mem.region_at(l.rsp()).map(|r| r.perm), Some(Perm::Rw));
        assert_eq!(mem.region_at(l.data_mid()).map(|r| r.addr), Some(l.data));
        assert_eq!(l.rsp() % 16, 0);
    }
}
