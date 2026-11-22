//! Virtual call sites (CLASSES.md part 2): the calls through a vtable slot the type stage found,
//! indexed by caller and by (class, vtable pointer offset, slot), so that "who can call this
//! virtual method" is a lookup. Built by the pipeline from each function's sites, in function
//! order: the index does not depend on the thread count.

/// One virtual call site.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct VcallSite {
    /// The calling function (its index in the program).
    pub function: u32,
    /// The call instruction.
    pub site: u64,
    /// The receiver's static class (`fd_classes::ClassId`), [`VcallSite::NO_CLASS`] when the type
    /// stage does not know it.
    pub class: u32,
    /// Where the vtable pointer is in the receiver (the subobject whose table is used).
    pub offset: i64,
    pub slot: u32,
    /// The one function the call reaches when the receiver's vtable was stored just before (its
    /// dynamic type proven); 0 otherwise.
    pub resolved: u64,
    /// The argument registers the text passes, as a set of argument slots (the integer
    /// argument registers in order, then the vector ones; stack arguments aside).
    pub args: u16,
}

impl VcallSite {
    pub const NO_CLASS: u32 = u32::MAX;

    pub fn class(&self) -> Option<u32> {
        (self.class != Self::NO_CLASS).then_some(self.class)
    }
}

/// Every virtual call site of a program.
#[derive(Clone, Debug, Default)]
pub struct VcallIndex {
    /// Sorted by function, then site.
    sites: Vec<VcallSite>,
    /// Indexes into `sites` of the sites with a class, sorted by (class, offset, slot, function,
    /// site).
    by_slot: Vec<u32>,
}

impl VcallIndex {
    /// The index of per-function lists (`lists[f]` the sites of function `f`, by site).
    pub fn build(lists: &[&[VcallSite]]) -> VcallIndex {
        let mut sites: Vec<VcallSite> = lists.iter().flat_map(|l| l.iter().copied()).collect();
        sites.sort_unstable_by_key(|s| (s.function, s.site));
        let mut by_slot: Vec<u32> =
            (0..sites.len() as u32).filter(|&i| sites[i as usize].class().is_some()).collect();
        by_slot.sort_unstable_by_key(|&i| {
            let s = &sites[i as usize];
            (s.class, s.offset, s.slot, s.function, s.site)
        });
        VcallIndex { sites, by_slot }
    }

    pub fn sites(&self) -> &[VcallSite] {
        &self.sites
    }

    /// The sites of one function, by address.
    pub fn of_function(&self, function: u32) -> &[VcallSite] {
        let lo = self.sites.partition_point(|s| s.function < function);
        let hi = self.sites.partition_point(|s| s.function <= function);
        &self.sites[lo..hi]
    }

    /// The sites that call through slot `slot` of the table at `offset` of an object of static
    /// class `class`, by caller.
    pub fn at_slot(&self, class: u32, offset: i64, slot: u32) -> impl Iterator<Item = &VcallSite> + '_ {
        self.slot_positions(class, offset, slot).map(|i| &self.sites[i])
    }

    /// As [`at_slot`](Self::at_slot), the sites' positions in [`sites`](Self::sites).
    pub fn slot_positions(&self, class: u32, offset: i64, slot: u32) -> impl Iterator<Item = usize> + '_ {
        let key = (class, offset, slot);
        let of = |i: &u32| {
            let s = &self.sites[*i as usize];
            (s.class, s.offset, s.slot)
        };
        let lo = self.by_slot.partition_point(|i| of(i) < key);
        let hi = self.by_slot.partition_point(|i| of(i) <= key);
        self.by_slot[lo..hi].iter().map(|&i| i as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(function: u32, site: u64, class: u32, slot: u32) -> VcallSite {
        VcallSite { function, site, class, offset: 0, slot, resolved: 0, args: 1 }
    }

    #[test]
    fn sites_are_found_by_caller_and_by_slot() {
        let a = [site(0, 0x10, 3, 5), site(0, 0x20, VcallSite::NO_CLASS, 2)];
        let b = [site(1, 0x40, 3, 5), site(1, 0x50, 3, 6)];
        // Any order of the lists' contents gives the same index.
        let index = VcallIndex::build(&[&b, &a]);
        assert_eq!(index.of_function(0).len(), 2);
        assert_eq!(index.of_function(2).len(), 0);
        let callers: Vec<u32> = index.at_slot(3, 0, 5).map(|s| s.function).collect();
        assert_eq!(callers, [0, 1]);
        assert_eq!(index.at_slot(3, 0, 6).count(), 1);
        assert_eq!(index.at_slot(3, 8, 5).count(), 0);
        assert_eq!(index.sites(), VcallIndex::build(&[&a, &b]).sites());
    }
}
