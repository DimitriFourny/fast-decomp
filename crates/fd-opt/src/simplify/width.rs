//! Width changes: `zext`, `sext`, `trunc`, `extract`, `insert`, `concat`.
//!
//! A lifter expands sub-register accesses into these in bulk (`insert(old, x, 0)` to write a low
//! byte, `trunc` to read 32 bits, `zext` to write them), so most of what it emits is a chain
//! that selects bits which are available more directly. The central routine is [`slice`]: "bits
//! `lo..lo + w` of this value", looked up through every operation that only moves bits.
//!
//! Canonical forms: `extract x, 0` is `trunc x`. `zext(trunc x)` stays as it is (it is how a
//! 32-bit register write reads) unless the bits it clears are known to be zero.
//!
//! [`slice`]: Simplifier::slice

use fd_ir::{Inst, InstData, Op, Sub, Ty};

use super::known::mask;
use super::{Keep, Rewrite, Simplifier};

/// What one lane of a shuffle's operand holds (see [`Simplifier::shuffle`]).
#[derive(Clone, Copy)]
enum LaneValue {
    Zero,
    Const(u64),
    /// Bits `lo..` of a scalar of at most 64 bits.
    Slice(Inst, u32),
}

impl Simplifier<'_> {
    pub(super) fn width(&mut self, inst: Inst, data: &InstData) -> Rewrite {
        if !data.lane().is_scalar() {
            return Keep;
        }
        let ty = data.ty;
        let w = ty.bits();
        let a = self.func.args(inst)[0];
        match data.op {
            Op::ZExt => {
                if let Some(x) = self.unary(a, Op::ZExt) {
                    return Self::un(Op::ZExt, ty, x);
                }
                // Truncated and extended back, but the bits cut off were zero anyway.
                if let Some(x) = self.unary(a, Op::Trunc)
                    && self.func.ty(x) == ty
                    && w <= 64
                    && self.known(x).zero | mask(self.bits(a)) == u64::MAX
                {
                    return Rewrite::Value(x);
                }
                Keep
            }
            Op::SExt => {
                if let Some(x) = self.unary(a, Op::SExt) {
                    return Self::un(Op::SExt, ty, x);
                }
                if let Some(x) = self.unary(a, Op::ZExt) {
                    return Self::un(Op::ZExt, ty, x);
                }
                let from = self.bits(a);
                if from <= 64 && self.known(a).zero & (1 << (from - 1)) != 0 {
                    return Self::un(Op::ZExt, ty, a);
                }
                Keep
            }
            Op::Trunc => match self.slice(inst, a, 0, w) {
                Keep => self.narrow_arithmetic(inst, a, ty),
                found => found,
            },
            Op::Extract => {
                let lo = data.aux();
                if let Some(rewrite) = self.high_half_of_product(inst, a, lo, ty) {
                    return rewrite;
                }
                match self.slice(inst, a, lo, w) {
                    // The top bit as a value of its own is the sign test.
                    Keep if w == 1 && lo + 1 == self.bits(a) && lo > 0 => {
                        let zero = self.make_const(inst, self.func.ty(a), 0);
                        Self::icmp(fd_ir::IntCC::Slt, a, zero)
                    }
                    found => found,
                }
            }
            Op::Insert => self.insert(inst, data, a),
            _ => self.concat(inst, data, a),
        }
    }

    /// Bits `lo..lo + w` of `source`, as a rewrite of `inst` (an `extract` or `trunc` of
    /// `source`): the same bits of a value further up the chain, a constant, or the canonical
    /// spelling of the slice itself.
    pub(super) fn slice(&mut self, inst: Inst, source: Inst, lo: u32, w: u32) -> Rewrite {
        let (mut src, mut at) = (source, lo);
        let ty = Ty::bits_of(w);
        loop {
            let data = *self.func.inst(src);
            if !data.lane().is_scalar() {
                break;
            }
            let args = self.func.args(src);
            let end = at + w;
            match data.op {
                Op::Trunc => src = args[0],
                Op::Extract => {
                    at += data.aux();
                    src = args[0];
                }
                Op::ZExt | Op::SExt => {
                    let inner = self.bits(args[0]);
                    if end <= inner {
                        src = args[0];
                    } else if at >= inner && data.op == Op::ZExt {
                        return self.zero_of(ty);
                    } else if at == 0 {
                        // The low part reaches into the extension: a narrower extension.
                        return Self::un(data.op, ty, args[0]);
                    } else {
                        break;
                    }
                }
                Op::Concat => {
                    let split = self.bits(args[1]);
                    if end <= split {
                        src = args[1];
                    } else if at >= split {
                        at -= split;
                        src = args[0];
                    } else {
                        break;
                    }
                }
                Op::Insert => {
                    let (start, len) = (data.aux(), self.bits(args[1]));
                    if at >= start && end <= start + len {
                        at -= start;
                        src = args[1];
                    } else if end <= start || at >= start + len {
                        src = args[0];
                    } else {
                        break;
                    }
                }
                Op::LShr | Op::AShr | Op::Shl => {
                    let Some(count) = self.konst(args[1]) else { break };
                    let total = self.bits(src);
                    let Ok(count) = u32::try_from(count) else { break };
                    if data.op == Op::Shl {
                        if at >= count {
                            at -= count;
                            src = args[0];
                        } else if end <= count {
                            return self.zero_of(ty);
                        } else {
                            break;
                        }
                    } else if count <= total && end <= total - count {
                        // Only bits of the operand, none of the fill.
                        at += count;
                        src = args[0];
                    } else if data.op == Op::LShr && at.saturating_add(count) >= total {
                        return self.zero_of(ty);
                    } else {
                        break;
                    }
                }
                Op::And | Op::Or | Op::Xor if self.bits(src) <= 64 => {
                    let Some(constant) = self.konst(args[1]) else { break };
                    let field = (constant >> at) & mask(w);
                    if field == 0 && data.op == Op::And {
                        return self.zero_of(ty);
                    }
                    let transparent = if data.op == Op::And { field == mask(w) } else { field == 0 };
                    if !transparent {
                        break;
                    }
                    src = args[0];
                }
                _ => break,
            }
        }
        let whole = self.bits(src);
        if (src, at) == (source, lo) {
            // Nothing above to take the bits from; only the spelling may change.
            return match self.op(inst) {
                Op::Extract if lo == 0 && w == whole => Rewrite::Value(src),
                Op::Extract if lo == 0 => Self::un(Op::Trunc, ty, src),
                _ => Keep,
            };
        }
        if at == 0 && w == whole {
            Rewrite::Value(src)
        } else if at == 0 {
            Self::un(Op::Trunc, ty, src)
        } else {
            Rewrite::Data(InstData::unary(Op::Extract, Sub::NONE, ty, src, at))
        }
    }

    /// The high half of a double-width product of two extended values is a multiply-high:
    /// `extract(zext(x) * zext(y), n)` is `mulhiu x, y`, and with sign extensions `mulhis`.
    /// One factor may be a constant the extension can produce.
    fn high_half_of_product(&mut self, inst: Inst, product: Inst, lo: u32, ty: Ty) -> Option<Rewrite> {
        let n = ty.bits();
        let (a, b) = self.binary(product, Op::Mul)?;
        if lo != n || self.bits(product) != 2 * n {
            return None;
        }
        for (extension, op) in [(Op::ZExt, Op::MulHiU), (Op::SExt, Op::MulHiS)] {
            let Some(x) = self.unary(a, extension).filter(|&x| self.func.ty(x) == ty) else { continue };
            if let Some(y) = self.unary(b, extension).filter(|&y| self.func.ty(y) == ty) {
                return Some(Self::bin(op, ty, x, y));
            }
            // A constant factor: its value must be what extending its low half gives.
            let constant = self.func.const_value(b)?;
            let low = constant.trunc(ty);
            let extended =
                if extension == Op::ZExt { low.zext(constant.ty()) } else { low.sext(constant.ty()) };
            if extended != constant {
                return None;
            }
            let data = self.func.const_data(&low);
            let y = self.make(inst, data);
            return Some(Self::bin(op, ty, x, y));
        }
        None
    }

    /// `trunc(a op b)` computed at the narrow width when both operands are available there
    /// without new instructions (an extension from exactly that width, or a constant) and the
    /// wide operation has no other use. The low bits of `add sub mul and or xor` (and of `shl` by a
    /// constant) depend only on the low bits of the operands.
    fn narrow_arithmetic(&mut self, inst: Inst, a: Inst, ty: Ty) -> Rewrite {
        let inner = *self.func.inst(a);
        let low_bits_only =
            matches!(inner.op, Op::Add | Op::Sub | Op::Mul | Op::And | Op::Or | Op::Xor | Op::Shl);
        if !inner.lane().is_scalar() || !self.single_use(a) || ty.bits() > 64 {
            return Keep;
        }
        if self.bits(a) == 128 {
            return self.narrow_vector_register(inst, a, ty);
        }
        if !low_bits_only {
            return Keep;
        }
        let args = self.func.args(a);
        let (x, y) = (args[0], args[1]);
        let narrow = |this: &Self, value: Inst| -> Option<Option<Inst>> {
            // `Some(Some(v))`: `v` is the narrow value; `Some(None)`: a constant to truncate.
            if this.konst(value).is_some() {
                return Some(None);
            }
            let data = this.func.inst(value);
            let extension = matches!(data.op, Op::ZExt | Op::SExt) && data.lane().is_scalar();
            let source = this.func.args(value).first().copied()?;
            (extension && this.func.ty(source) == ty).then_some(Some(source))
        };
        if inner.op == Op::Shl {
            // A left shift by a constant moves low bits up only.
            return match (narrow(self, x), self.konst(y)) {
                (Some(Some(nx)), Some(count)) if count < u64::from(ty.bits()) => {
                    Self::bin(Op::Shl, ty, nx, y)
                }
                _ => Keep,
            };
        }
        let (Some(nx), Some(ny)) = (narrow(self, x), narrow(self, y)) else { return Keep };
        if nx.is_none() && ny.is_none() {
            return Keep;
        }
        let operand = |this: &mut Self, value: Inst, narrowed: Option<Inst>| match narrowed {
            Some(narrow) => narrow,
            None => {
                let constant = this.konst(value).unwrap_or(0) & mask(ty.bits());
                this.make_const(inst, ty, constant)
            }
        };
        let (nx, ny) = (operand(self, x, nx), operand(self, y, ny));
        Self::bin(inner.op, ty, nx, ny)
    }

    /// The low `ty` bits of a 128-bit operation whose low bits depend only on the low bits of
    /// its operands (`add sub mul and or xor not neg`): the operation on the operands' low parts.
    /// A 128-bit scalar is a vector register used as a number (a `double` in the low lane masked
    /// with `andpd`, negated with `xorpd`); the narrow form lets its value be the number.
    fn narrow_vector_register(&mut self, inst: Inst, a: Inst, ty: Ty) -> Rewrite {
        let inner = *self.func.inst(a);
        let unary = matches!(inner.op, Op::Not | Op::Neg);
        if !unary && !matches!(inner.op, Op::Add | Op::Sub | Op::Mul | Op::And | Op::Or | Op::Xor) {
            return Keep;
        }
        let args = self.func.args(a);
        let (x, y) = (args[0], if unary { args[0] } else { args[1] });
        let low = |this: &mut Self, value: Inst| -> Inst {
            if let Some(constant) = this.func.const_value(value) {
                let bits = constant.extract(0, ty).to_u64().unwrap_or(0);
                return this.make_const(inst, ty, bits);
            }
            let data = *this.func.inst(value);
            if matches!(data.op, Op::ZExt | Op::SExt) && data.lane().is_scalar() {
                let source = this.func.args(value)[0];
                if this.func.ty(source) == ty {
                    return source;
                }
            }
            this.make(inst, InstData::unary(Op::Trunc, Sub::NONE, ty, value, 0))
        };
        let nx = low(self, x);
        if unary {
            return Self::un(inner.op, ty, nx);
        }
        let ny = low(self, y);
        Self::bin(inner.op, ty, nx, ny)
    }

    /// 128-bit block parameters that pass values only to each other and are otherwise read only
    /// as the same low part (`trunc` to at most 64 bits: a `double` or an integer carried in a
    /// vector register through merges and loops) become parameters of that width: each edge
    /// from outside the set passes the low part of its argument, and the truncations read the
    /// parameters themselves. `cfg` must be current.
    pub(super) fn narrow_vector_params(&mut self) {
        const MAX_WEB: usize = 32;
        const MAX_TRUNCS: usize = 64;
        let mut web = [Inst::NONE; MAX_WEB];
        let mut truncs = [Inst::NONE; MAX_TRUNCS];
        for i in 0..self.s.cfg.rpo().len() {
            let block = self.s.cfg.rpo()[i];
            for position in 0..self.func.num_params(block) {
                let Some(param) = self.func.block_params(block).nth(position) else { break };
                if !self.wide_param(param) {
                    continue;
                }
                let Some((ty, members, reads)) = self.param_web(param, &mut web, &mut truncs) else {
                    continue;
                };
                for &member in &web[..members] {
                    self.replace_with_data(member, InstData::nullary(Op::Param, Sub::NONE, ty, 0));
                }
                for &member in &web[..members] {
                    let Some(home) = self.func.inst_block(member) else { continue };
                    let Some(index) = self.func.block_params(home).position(|p| p == member) else {
                        continue;
                    };
                    for j in 0..self.s.cfg.preds(home).len() {
                        let (pred, edge) = (self.s.cfg.preds(home)[j], self.s.cfg.pred_edges(home)[j]);
                        let Some(terminator) = self.func.terminator(pred) else { continue };
                        let arg = self.func.edge_args(edge)[index];
                        if web[..members].contains(&arg) {
                            continue;
                        }
                        let low = self.make(terminator, InstData::unary(Op::Trunc, Sub::NONE, ty, arg, 0));
                        self.func.edge_args_mut(edge)[index] = low;
                        self.s.uses.remove_use(arg);
                        self.s.uses.add_use(low, terminator);
                        self.touch(terminator);
                        self.lost_use(arg);
                    }
                }
                for &user in &truncs[..reads] {
                    let source = self.func.args(user).first().copied();
                    if self.func.inst_block(user).is_some()
                        && let Some(source) = source
                    {
                        self.replace_with_value(user, source);
                    }
                }
                self.count(super::RuleKind::Width);
            }
        }
    }

    fn wide_param(&self, value: Inst) -> bool {
        let data = self.func.inst(value);
        data.op == Op::Param && data.ty.bits() == 128 && data.lane().is_scalar()
    }

    /// The parameters connected to `param` through edges, if each of them is read only as the
    /// same low part or passed to another of them: (that width, how many parameters, how many
    /// truncations), the parameters in `web` and the truncations in `truncs`.
    fn param_web(&self, param: Inst, web: &mut [Inst], truncs: &mut [Inst]) -> Option<(Ty, usize, usize)> {
        let func = &*self.func;
        web[0] = param;
        let (mut members, mut reads, mut next) = (1usize, 0usize, 0usize);
        let mut width: Option<Ty> = None;
        while next < members {
            let member = web[next];
            next += 1;
            let home = func.inst_block(member)?;
            let count = func.num_params(home);
            if self.s.cfg.pred_edges(home).iter().any(|&e| func.edge_args(e).len() != count) {
                return None;
            }
            for user in self.s.uses.users(member) {
                if func.inst_block(user).is_none() {
                    continue;
                }
                let data = func.inst(user);
                if func.args(user).contains(&member) {
                    // Read as a value: only its low part, all at one width.
                    let low = data.op == Op::Trunc && data.lane().is_scalar() && data.ty.bits() <= 64;
                    if !low || width.is_some_and(|w| w != data.ty) {
                        return None;
                    }
                    width = Some(data.ty);
                    if !truncs[..reads].contains(&user) {
                        *truncs.get_mut(reads)? = user;
                        reads += 1;
                    }
                    continue;
                }
                // Passed on an edge: to another such parameter.
                for edge in func.succ_edges(user) {
                    let target = func.edge_target(edge);
                    for (k, &arg) in func.edge_args(edge).iter().enumerate() {
                        if arg != member {
                            continue;
                        }
                        let next_param = func.block_params(target).nth(k)?;
                        if !self.wide_param(next_param) {
                            return None;
                        }
                        if !web[..members].contains(&next_param) {
                            *web.get_mut(members)? = next_param;
                            members += 1;
                        }
                    }
                }
            }
        }
        Some((width?, members, reads))
    }

    fn insert(&mut self, inst: Inst, data: &InstData, base: Inst) -> Rewrite {
        let ty = data.ty;
        let w = ty.bits();
        let part = self.func.args(inst)[1];
        let (lo, len) = (data.aux(), self.bits(part));
        if len == w {
            return Rewrite::Value(part);
        }
        // Putting back the bits that are already there.
        let part_data = *self.func.inst(part);
        let same_slice = match part_data.op {
            Op::Extract => part_data.aux() == lo,
            Op::Trunc => lo == 0,
            _ => false,
        };
        if same_slice && part_data.lane().is_scalar() && self.func.args(part)[0] == base {
            return Rewrite::Value(base);
        }
        // An earlier insert whose field this one overwrites entirely.
        if let Some((below, earlier)) = self.binary(base, Op::Insert) {
            let (start, earlier_len) = (self.func.inst(base).aux(), self.bits(earlier));
            if start >= lo && start + earlier_len <= lo + len {
                return Rewrite::Data(InstData::binary(Op::Insert, Sub::NONE, ty, below, part, lo));
            }
        }
        if lo == 0 {
            // Every bit above the field is zero: the insert is a zero extension.
            let zero_above = match self.unary(base, Op::ZExt) {
                Some(inner) => self.bits(inner) <= len,
                None => self.is_zero(base) || (w <= 64 && self.known(base).zero | mask(len) == u64::MAX),
            };
            if zero_above {
                return Self::un(Op::ZExt, ty, part);
            }
        } else if let Some(low) = self.unary(base, Op::ZExt)
            && self.bits(low) == lo
            && lo + len == w
        {
            // The two halves of a value: `insert(zext l, h, bits(l))`.
            return Self::bin(Op::Concat, ty, part, low);
        }
        Keep
    }

    /// A shuffle of 32- or 64-bit lanes of 128-bit values whose lanes are all slices of scalars
    /// or constants (operands that are `zext`s of scalars, `concat`s of them, constants) moves
    /// scalars: the result is the `concat` of those slices, lane by lane (`movd`, `movq` and
    /// `punpckldq` building `b:a` from two `int`s, `punpcklqdq` two pointers for one 16-byte
    /// store). A lane of a real vector value stays a shuffle.
    pub(super) fn shuffle(&mut self, inst: Inst, data: &InstData) -> Rewrite {
        let lane = data.lane().bits();
        if !matches!(lane, 32 | 64) || data.ty.bits() != 128 {
            return Keep;
        }
        let count = (128 / lane) as usize;
        let table = self.func.shuffle_table(inst);
        if table.len() != count {
            return Keep;
        }
        let mut entries = [0u8; 4];
        entries[..count].copy_from_slice(table);
        let args = self.func.args(inst);
        let (a, b) = (args[0], args[1]);
        let mut lanes = [LaneValue::Zero; 4];
        for (slot, &entry) in lanes.iter_mut().zip(&entries[..count]) {
            let entry = usize::from(entry);
            if entry >= 2 * count {
                continue;
            }
            let operand = if entry < count { a } else { b };
            let Some(value) = self.lane_value(operand, (entry % count) as u32 * lane, lane) else {
                return Keep;
            };
            *slot = value;
        }
        let lane_ty = Ty::bits_of(lane);
        let mut acc = None;
        for (index, &value) in lanes[..count].iter().enumerate() {
            let piece = match value {
                LaneValue::Zero => self.make_const(inst, lane_ty, 0),
                LaneValue::Const(c) => self.make_const(inst, lane_ty, c),
                LaneValue::Slice(source, 0) if self.bits(source) == lane => source,
                LaneValue::Slice(source, 0) => {
                    self.make(inst, InstData::unary(Op::Trunc, Sub::NONE, lane_ty, source, 0))
                }
                LaneValue::Slice(source, lo) => {
                    self.make(inst, InstData::unary(Op::Extract, Sub::NONE, lane_ty, source, lo))
                }
            };
            let width = (index as u32 + 1) * lane;
            acc = Some(match acc {
                None => piece,
                Some(low) if index + 1 == count => return Self::bin(Op::Concat, data.ty, piece, low),
                Some(low) => self
                    .make(inst, InstData::binary(Op::Concat, Sub::NONE, Ty::bits_of(width), piece, low, 0)),
            });
        }
        Keep
    }

    /// Bits `lo..lo + w` of `value` (`w` at most 64) as a slice of a scalar or a constant, looked
    /// up through `zext` and `concat`.
    fn lane_value(&self, mut value: Inst, mut lo: u32, w: u32) -> Option<LaneValue> {
        for _ in 0..8 {
            let data = self.func.inst(value);
            match data.op {
                Op::Const | Op::ConstWide => {
                    let bits = self.func.const_value(value)?.extract(lo, Ty::bits_of(w));
                    return Some(LaneValue::Const(bits.to_u64()?));
                }
                _ if !data.lane().is_scalar() => return None,
                Op::ZExt => {
                    let source = self.func.args(value)[0];
                    let inner = self.bits(source);
                    if lo >= inner {
                        return Some(LaneValue::Zero);
                    }
                    if lo + w > inner {
                        return None;
                    }
                    if inner <= 64 {
                        return Some(LaneValue::Slice(source, lo));
                    }
                    value = source;
                }
                Op::Concat => {
                    let args = self.func.args(value);
                    let (high, low) = (args[0], args[1]);
                    let split = self.bits(low);
                    if lo + w <= split {
                        value = low;
                    } else if lo >= split {
                        lo -= split;
                        value = high;
                    } else {
                        return None;
                    }
                }
                _ if self.bits(value) <= 64 && lo + w <= self.bits(value) => {
                    return Some(LaneValue::Slice(value, lo));
                }
                _ => return None,
            }
        }
        None
    }

    fn concat(&mut self, inst: Inst, data: &InstData, high: Inst) -> Rewrite {
        let ty = data.ty;
        let low = self.func.args(inst)[1];
        let (high_bits, low_bits) = (self.bits(high), self.bits(low));
        if self.is_zero(high) {
            return Self::un(Op::ZExt, ty, low);
        }
        // The high half is the sign of the low half, replicated (`cqo`, `cdq`).
        if high_bits == low_bits
            && let Some((x, count)) = self.binary_const(high, Op::AShr)
            && x == low
            && count >= u64::from(low_bits) - 1
        {
            return Self::un(Op::SExt, ty, low);
        }
        // Two adjacent slices of one value.
        let slice_of = |this: &Self, value: Inst| -> Option<(Inst, u32)> {
            let data = this.func.inst(value);
            if !data.lane().is_scalar() {
                return None;
            }
            match data.op {
                Op::Trunc => Some((this.func.args(value)[0], 0)),
                Op::Extract => Some((this.func.args(value)[0], data.aux())),
                _ => None,
            }
        };
        if let (Some((x, high_at)), Some((y, low_at))) = (slice_of(self, high), slice_of(self, low))
            && x == y
            && high_at == low_at + low_bits
        {
            let whole = self.bits(x);
            return if low_at == 0 && high_bits + low_bits == whole {
                Rewrite::Value(x)
            } else if low_at == 0 {
                Self::un(Op::Trunc, ty, x)
            } else {
                Rewrite::Data(InstData::unary(Op::Extract, Sub::NONE, ty, x, low_at))
            };
        }
        Keep
    }
}
