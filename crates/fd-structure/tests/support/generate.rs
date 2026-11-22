//! Generators of control-flow graphs for tests and benchmarks: structured programs lowered
//! from random ASTs, arbitrary random graphs, and stress shapes. Deterministic in the seed.
//!
//! Included by the integration tests and by `examples/structure_bench.rs`.

#![allow(dead_code)]

use fd_ir::test_isa::{ISA, R1};
use fd_ir::{Block, Builder, Form, Function, Inst, IntCC, Ty};

/// xorshift64*: small, fast, good enough to drive generators.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// A value in `0..n` (`n` > 0).
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    /// True with probability `percent` / 100.
    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

// ---- abstract graphs ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Term {
    /// Not lowered yet; becomes a return.
    Open,
    Return,
    Trap,
    Jump(usize),
    Branch(usize, usize),
    /// Case targets (case `i` has value `i`), then the default target.
    Switch(Vec<usize>, usize),
}

#[derive(Clone, Debug)]
pub struct GBlock {
    /// Number of stores in the block: 0 makes a block that only tests or jumps.
    pub stmts: u32,
    pub term: Term,
    /// Number of block parameters; every edge into the block passes one of two entry values
    /// per parameter, chosen by `arg_bits`.
    pub params: u32,
}

/// A control-flow graph; block 0 is the entry.
#[derive(Clone, Debug, Default)]
pub struct Graph {
    pub blocks: Vec<GBlock>,
    /// Source of the pseudo-random block arguments.
    pub arg_seed: u64,
    /// Extra pure instructions per block, to give blocks the size they have in real code.
    pub padding: u32,
}

impl Graph {
    pub fn add(&mut self) -> usize {
        self.blocks.push(GBlock { stmts: 0, term: Term::Open, params: 0 });
        self.blocks.len() - 1
    }

    fn successors(term: &Term, mut f: impl FnMut(usize)) {
        match term {
            Term::Jump(t) => f(*t),
            Term::Branch(t, e) => {
                f(*t);
                f(*e);
            }
            Term::Switch(cases, default) => {
                cases.iter().for_each(|&c| f(c));
                f(*default);
            }
            Term::Open | Term::Return | Term::Trap => {}
        }
    }

    fn map_successors(term: &mut Term, mut f: impl FnMut(usize) -> usize) {
        match term {
            Term::Jump(t) => *t = f(*t),
            Term::Branch(t, e) => {
                *t = f(*t);
                *e = f(*e);
            }
            Term::Switch(cases, default) => {
                cases.iter_mut().for_each(|c| *c = f(*c));
                *default = f(*default);
            }
            Term::Open | Term::Return | Term::Trap => {}
        }
    }

    /// Removes the blocks the entry does not reach and renumbers the rest in depth-first order.
    pub fn prune(&mut self) {
        let mut new_index = vec![usize::MAX; self.blocks.len()];
        let mut order = Vec::new();
        let mut stack = vec![0];
        while let Some(block) = stack.pop() {
            if new_index[block] != usize::MAX {
                continue;
            }
            new_index[block] = order.len();
            order.push(block);
            let mut succs = Vec::new();
            Self::successors(&self.blocks[block].term, |s| succs.push(s));
            stack.extend(succs.into_iter().rev());
        }
        let mut blocks: Vec<GBlock> = order.iter().map(|&old| self.blocks[old].clone()).collect();
        for block in &mut blocks {
            Self::map_successors(&mut block.term, |s| new_index[s]);
        }
        self.blocks = blocks;
    }

    /// What an optimiser does to a freshly lowered graph: jumps through empty blocks are
    /// threaded and straight-line chains merged.
    pub fn simplify(&mut self) {
        self.prune();
        // Thread jumps to empty forwarding blocks.
        let n = self.blocks.len();
        let forward = |blocks: &[GBlock], mut block: usize| {
            for _ in 0..n {
                match blocks[block].term {
                    Term::Jump(next) if blocks[block].stmts == 0 && next != block => block = next,
                    _ => break,
                }
            }
            block
        };
        for index in 0..n {
            let mut term = core::mem::replace(&mut self.blocks[index].term, Term::Open);
            Self::map_successors(&mut term, |s| forward(&self.blocks, s));
            self.blocks[index].term = term;
        }
        self.prune();
        // Merge a block into its only predecessor when that one just jumps to it.
        loop {
            let mut preds = vec![0u32; self.blocks.len()];
            for block in &self.blocks {
                Self::successors(&block.term, |s| preds[s] += 1);
            }
            let mut merged = false;
            for index in 0..self.blocks.len() {
                while let Term::Jump(next) = self.blocks[index].term {
                    if next == index || next == 0 || preds[next] != 1 {
                        break;
                    }
                    let tail = self.blocks[next].clone();
                    self.blocks[index].stmts += tail.stmts;
                    self.blocks[index].term = tail.term;
                    // The merged block is now unreferenced and pruned below.
                    self.blocks[next].term = Term::Return;
                    merged = true;
                }
            }
            self.prune();
            if !merged {
                break;
            }
        }
    }

    /// Builds the SSA function of this graph. Conditions compare the first argument with a
    /// constant in the block itself, so a block without stores is a pure condition block.
    pub fn build(&self, func: &mut Function) {
        func.clear();
        func.form = Form::Ssa;
        let mut rng = Rng::new(self.arg_seed);
        let mut b = Builder::new(func);
        let blocks: Vec<Block> = self.blocks.iter().map(|_| b.new_block()).collect();
        b.switch_to(blocks[0]);
        let x = b.entry_reg(R1);
        let y = b.iconst(Ty::I64, 7);
        for (index, block) in self.blocks.iter().enumerate() {
            if index != 0 {
                for _ in 0..block.params {
                    b.param(blocks[index], Ty::I64);
                }
            }
        }
        let params = |index: usize| if index == 0 { 0 } else { self.blocks[index].params };
        let mut args: Vec<Inst> = Vec::new();
        let mut pick_args = |target: usize, args: &mut Vec<Inst>| {
            args.clear();
            for _ in 0..params(target) {
                args.push(if rng.chance(70) { x } else { y });
            }
        };
        for (index, block) in self.blocks.iter().enumerate() {
            b.switch_to(blocks[index]);
            let mut padded = x;
            for _ in 0..self.padding {
                padded = b.add(padded, y);
            }
            for _ in 0..block.stmts {
                b.store(x, x);
            }
            match &block.term {
                Term::Open | Term::Return => {
                    b.ret(&[], &[]);
                }
                Term::Trap => {
                    b.trap(fd_ir::TrapKind::InvalidOpcode);
                }
                Term::Jump(target) => {
                    pick_args(*target, &mut args);
                    b.jump_args(blocks[*target], &args);
                }
                Term::Branch(taken, not_taken) => {
                    let k = b.iconst(Ty::I64, index as u64);
                    let c = b.icmp(IntCC::Eq, x, k);
                    pick_args(*taken, &mut args);
                    let mut other = Vec::new();
                    pick_args(*not_taken, &mut other);
                    b.branch_args(c, blocks[*taken], &args, blocks[*not_taken], &other);
                }
                Term::Switch(cases, default) => {
                    let pairs: Vec<(u64, Block)> =
                        cases.iter().enumerate().map(|(value, &t)| (value as u64, blocks[t])).collect();
                    let term = b.switch(x, &pairs, blocks[*default]);
                    let edges: Vec<_> = b.func().succ_edges(term).collect();
                    for (edge, &target) in edges.into_iter().zip(cases.iter().chain([default])) {
                        pick_args(target, &mut args);
                        for &arg in &args {
                            b.func_mut().edge_push_arg(edge, arg);
                        }
                    }
                }
            }
        }
    }

    pub fn to_function(&self) -> Function {
        let mut func = Function::new(&ISA);
        self.build(&mut func);
        func
    }
}

// ---- structured programs ----

#[derive(Clone, Debug)]
pub enum Cond {
    Leaf,
    Not(Box<Cond>),
    And(Box<Cond>, Box<Cond>),
    Or(Box<Cond>, Box<Cond>),
}

#[derive(Clone, Debug)]
pub enum Stmt {
    /// A store.
    Basic,
    If(Cond, Vec<Stmt>, Vec<Stmt>),
    While(Cond, Vec<Stmt>),
    DoWhile(Vec<Stmt>, Cond),
    /// `for (; cond; step)`: `continue` goes to the step.
    For(Cond, Vec<Stmt>),
    /// `for (;;)`.
    Forever(Vec<Stmt>),
    /// Cases as (number of case values, body, falls into the next case); `default_case` is the
    /// index of the case that is also the default, if any.
    Switch(Vec<(usize, Vec<Stmt>, bool)>, Option<usize>),
    Break,
    Continue,
    Return,
}

/// Knobs of [`random_program`].
#[derive(Clone, Copy, Debug)]
pub struct ProgramOptions {
    pub max_depth: usize,
    /// Percentage of `&&`/`||` operands that get a store, which keeps them out of conditions.
    pub impure_operands: usize,
    pub switches: bool,
    /// Percentage of conditions that are a long chain, `a && !(b || !(c && ..))` of 8 to 40
    /// tests: higher than `MAX_COND_DEPTH` once its `!`s are counted.
    pub long_conditions: usize,
}

impl ProgramOptions {
    pub const DEFAULT: ProgramOptions =
        ProgramOptions { max_depth: 5, impure_operands: 0, switches: true, long_conditions: 0 };
}

struct ProgramGen<'a> {
    rng: &'a mut Rng,
    options: ProgramOptions,
}

impl ProgramGen<'_> {
    fn cond(&mut self, depth: usize) -> Cond {
        // Drawn only when asked for, so that the other options keep their programs.
        if depth == 0 && self.options.long_conditions != 0 && self.rng.chance(self.options.long_conditions) {
            let length = 8 + self.rng.below(33);
            return self.chain(length);
        }
        if depth >= 3 || self.rng.chance(60) {
            return Cond::Leaf;
        }
        let a = Box::new(self.cond(depth + 1));
        match self.rng.below(5) {
            0 => Cond::Not(a),
            1 | 2 => Cond::And(a, Box::new(self.cond(depth + 1))),
            _ => Cond::Or(a, Box::new(self.cond(depth + 1))),
        }
    }

    /// `length` tests nested to the right, each operator `&&` or `||`, the rest mostly negated.
    fn chain(&mut self, length: usize) -> Cond {
        let mut cond = Cond::Leaf;
        for _ in 1..length {
            let rest = if self.rng.chance(80) { Cond::Not(Box::new(cond)) } else { cond };
            let first = Box::new(Cond::Leaf);
            cond = if self.rng.chance(50) {
                Cond::And(first, Box::new(rest))
            } else {
                Cond::Or(first, Box::new(rest))
            };
        }
        cond
    }

    /// A statement that leaves the current list: only generated last in a list.
    fn leave(&mut self, in_loop: bool, in_switch: bool) -> Option<Stmt> {
        match self.rng.below(4) {
            0 if in_loop || in_switch => Some(Stmt::Break),
            1 if in_loop => Some(Stmt::Continue),
            2 => Some(Stmt::Return),
            _ => None,
        }
    }

    fn stmts(&mut self, depth: usize, in_loop: bool, in_switch: bool) -> Vec<Stmt> {
        let count = 1 + self.rng.below(4);
        let mut list = Vec::new();
        for _ in 0..count {
            list.push(self.stmt(depth, in_loop, in_switch));
        }
        if depth > 0
            && self.rng.chance(25)
            && let Some(leave) = self.leave(in_loop, in_switch)
        {
            list.push(leave);
        }
        list
    }

    fn stmt(&mut self, depth: usize, in_loop: bool, in_switch: bool) -> Stmt {
        if depth >= self.options.max_depth {
            return Stmt::Basic;
        }
        let d = depth + 1;
        match self.rng.below(if self.options.switches { 16 } else { 14 }) {
            0..=3 => Stmt::Basic,
            4..=6 => Stmt::If(self.cond(0), self.stmts(d, in_loop, in_switch), Vec::new()),
            7..=8 => {
                Stmt::If(self.cond(0), self.stmts(d, in_loop, in_switch), self.stmts(d, in_loop, in_switch))
            }
            9 => Stmt::While(self.cond(0), self.stmts(d, true, false)),
            10 => Stmt::DoWhile(self.stmts(d, true, false), self.cond(0)),
            11 => Stmt::For(self.cond(0), self.stmts(d, true, false)),
            12 => Stmt::Forever(self.stmts(d, true, false)),
            13 => {
                // An `if` that only leaves: the usual guard.
                match self.leave(in_loop, in_switch) {
                    Some(leave) => Stmt::If(self.cond(0), vec![leave], Vec::new()),
                    None => Stmt::Basic,
                }
            }
            _ => {
                let count = 1 + self.rng.below(5);
                let mut cases = Vec::new();
                for index in 0..count {
                    let falls = index + 1 < count && self.rng.chance(25);
                    cases.push((1 + self.rng.below(3), self.stmts(d, in_loop, true), falls));
                }
                let default_case = if self.rng.chance(50) { Some(self.rng.below(count)) } else { None };
                Stmt::Switch(cases, default_case)
            }
        }
    }
}

enum Target {
    Loop { continue_to: usize, break_to: usize },
    Switch { break_to: usize },
}

struct Lowering<'a> {
    graph: Graph,
    /// Loops of the program whose body never reaches its end or a `continue`: no loop in the
    /// graph, so a `break` inside is a jump out of straight-line code.
    one_shot_loops: usize,
    /// `break`/`continue` statements directly after a loop or switch: once the empty block
    /// between is threaded away, jumps from inside that construct leave two constructs at once.
    double_exits: usize,
    /// Per block: it is the exit of a loop or switch (or a join that only forwards one).
    after_construct: Vec<bool>,
    /// Loops whose first statement is another loop: threading gives both the same header, and
    /// a graph has one natural loop per header.
    shared_headers: usize,
    /// Per block: back edges of a loop target it.
    loop_heads: Vec<usize>,
    targets: Vec<Target>,
    rng: &'a mut Rng,
    impure_operands: usize,
}

impl Lowering<'_> {
    fn operand_block(&mut self) -> usize {
        let block = self.graph.add();
        if self.rng.chance(self.impure_operands) {
            self.graph.blocks[block].stmts = 1;
        }
        block
    }

    fn cond(&mut self, cond: &Cond, at: usize, on_true: usize, on_false: usize) {
        match cond {
            Cond::Leaf => self.graph.blocks[at].term = Term::Branch(on_true, on_false),
            Cond::Not(inner) => self.cond(inner, at, on_false, on_true),
            Cond::And(a, b) => {
                let second = self.operand_block();
                self.cond(a, at, second, on_false);
                self.cond(b, second, on_true, on_false);
            }
            Cond::Or(a, b) => {
                let second = self.operand_block();
                self.cond(a, at, on_true, second);
                self.cond(b, second, on_true, on_false);
            }
        }
    }

    /// Records a loop whose continue target is reached only by the jump that enters the loop
    /// (or, for the step of a `for` and the test of a `do-while`, by nothing).
    fn note_repeat(&mut self, continue_to: usize, entry: usize) {
        let mut repeats = false;
        for (index, block) in self.graph.blocks.iter().enumerate() {
            Graph::successors(&block.term, |s| repeats |= s == continue_to && index != entry);
        }
        self.one_shot_loops += usize::from(!repeats);
    }

    /// Records a loop entered from the still empty header of the loop around it.
    fn note_loop_entry(&mut self, at: usize) {
        if self.graph.blocks[at].stmts == 0 && self.loop_heads.contains(&at) {
            self.shared_headers += 1;
        }
    }

    fn mark_exit(&mut self, block: usize) {
        if self.after_construct.len() <= block {
            self.after_construct.resize(block + 1, false);
        }
        self.after_construct[block] = true;
    }

    /// Whether `block` is still an empty block right after a loop or switch.
    fn forwards_exit(&self, block: usize) -> bool {
        self.graph.blocks[block].stmts == 0 && self.after_construct.get(block).copied().unwrap_or(false)
    }

    fn jump(&mut self, from: Option<usize>, to: usize) {
        if let Some(from) = from {
            self.graph.blocks[from].term = Term::Jump(to);
        }
    }

    /// Lowers a list starting in block `at`; returns the block where control leaves the list.
    fn stmts(&mut self, list: &[Stmt], at: usize) -> Option<usize> {
        let mut at = Some(at);
        for stmt in list {
            // Code after a statement that leaves is dead: not lowered.
            at = Some(self.stmt(stmt, at?)?);
        }
        at
    }

    fn stmt(&mut self, stmt: &Stmt, at: usize) -> Option<usize> {
        match stmt {
            Stmt::Basic => {
                self.graph.blocks[at].stmts += 1;
                Some(at)
            }
            Stmt::If(cond, then, otherwise) => {
                let then_block = self.graph.add();
                let join = self.graph.add();
                let else_block = if otherwise.is_empty() { join } else { self.graph.add() };
                self.cond(cond, at, then_block, else_block);
                let then_end = self.stmts(then, then_block);
                self.jump(then_end, join);
                let mut reached = then_end.is_some() || otherwise.is_empty();
                let mut forwards = then_end.is_some_and(|end| self.forwards_exit(end));
                if !otherwise.is_empty() {
                    let else_end = self.stmts(otherwise, else_block);
                    self.jump(else_end, join);
                    reached |= else_end.is_some();
                    forwards |= else_end.is_some_and(|end| self.forwards_exit(end));
                }
                if forwards {
                    self.mark_exit(join);
                }
                reached.then_some(join)
            }
            Stmt::While(cond, body) | Stmt::For(cond, body) => {
                self.note_loop_entry(at);
                let head = self.graph.add();
                let body_block = self.graph.add();
                let exit = self.graph.add();
                self.jump(Some(at), head);
                self.cond(cond, head, body_block, exit);
                let continue_to = if matches!(stmt, Stmt::For(..)) {
                    let step = self.graph.add();
                    self.graph.blocks[step].stmts = 1;
                    self.graph.blocks[step].term = Term::Jump(head);
                    step
                } else {
                    head
                };
                self.targets.push(Target::Loop { continue_to, break_to: exit });
                let end = self.stmts(body, body_block);
                self.targets.pop();
                self.jump(end, continue_to);
                self.note_repeat(continue_to, at);
                self.mark_exit(exit);
                Some(exit)
            }
            Stmt::DoWhile(body, cond) => {
                self.note_loop_entry(at);
                let body_block = self.graph.add();
                self.loop_heads.push(body_block);
                let test = self.graph.add();
                let exit = self.graph.add();
                self.jump(Some(at), body_block);
                self.targets.push(Target::Loop { continue_to: test, break_to: exit });
                let end = self.stmts(body, body_block);
                self.targets.pop();
                self.jump(end, test);
                self.cond(cond, test, body_block, exit);
                self.note_repeat(test, at);
                self.mark_exit(exit);
                Some(exit)
            }
            Stmt::Forever(body) => {
                self.note_loop_entry(at);
                let head = self.graph.add();
                self.loop_heads.push(head);
                let exit = self.graph.add();
                self.jump(Some(at), head);
                self.targets.push(Target::Loop { continue_to: head, break_to: exit });
                let end = self.stmts(body, head);
                self.targets.pop();
                self.jump(end, head);
                self.note_repeat(head, at);
                self.mark_exit(exit);
                Some(exit)
            }
            Stmt::Switch(cases, default_case) => {
                let exit = self.graph.add();
                let blocks: Vec<usize> = cases.iter().map(|_| self.graph.add()).collect();
                let mut targets = Vec::new();
                for (index, case) in cases.iter().enumerate() {
                    targets.extend(core::iter::repeat_n(blocks[index], case.0));
                }
                let default = default_case.map_or(exit, |index| blocks[index]);
                self.graph.blocks[at].term = Term::Switch(targets, default);
                self.targets.push(Target::Switch { break_to: exit });
                for (index, (_, body, falls)) in cases.iter().enumerate() {
                    let end = self.stmts(body, blocks[index]);
                    let next = if *falls && index + 1 < cases.len() { blocks[index + 1] } else { exit };
                    self.jump(end, next);
                }
                self.targets.pop();
                self.mark_exit(exit);
                Some(exit)
            }
            Stmt::Break => {
                let to = match self.targets.last() {
                    Some(Target::Loop { break_to, .. }) | Some(Target::Switch { break_to }) => *break_to,
                    None => return Some(at),
                };
                self.double_exits += usize::from(self.forwards_exit(at));
                self.graph.blocks[at].term = Term::Jump(to);
                None
            }
            Stmt::Continue => {
                let to = self.targets.iter().rev().find_map(|target| match target {
                    Target::Loop { continue_to, .. } => Some(*continue_to),
                    Target::Switch { .. } => None,
                });
                match to {
                    Some(to) => {
                        self.double_exits += usize::from(self.forwards_exit(at));
                        self.graph.blocks[at].term = Term::Jump(to);
                        None
                    }
                    None => Some(at),
                }
            }
            Stmt::Return => {
                self.graph.blocks[at].term = Term::Return;
                None
            }
        }
    }
}

/// A random structured program (no `goto`, C `break`/`continue` semantics) lowered to a graph.
pub struct Program {
    pub stmts: Vec<Stmt>,
    pub graph: Graph,
    /// Number of loops that can never repeat (see `Lowering::one_shot_loops`).
    pub one_shot_loops: usize,
    /// Number of `break`/`continue` statements directly after a loop or switch (see
    /// `Lowering::double_exits`).
    pub double_exits: usize,
    /// Number of loops that start the body of a `do-while` or endless loop (see
    /// `Lowering::shared_headers`).
    pub shared_headers: usize,
}

pub fn random_program(rng: &mut Rng, options: ProgramOptions) -> Program {
    let stmts = ProgramGen { rng, options }.stmts(0, false, false);
    let mut lowering = Lowering {
        graph: Graph::default(),
        one_shot_loops: 0,
        double_exits: 0,
        after_construct: Vec::new(),
        shared_headers: 0,
        loop_heads: Vec::new(),
        targets: Vec::new(),
        rng,
        impure_operands: options.impure_operands,
    };
    let entry = lowering.graph.add();
    lowering.stmts(&stmts, entry);
    let mut graph = lowering.graph;
    graph.prune();
    Program {
        stmts,
        graph,
        one_shot_loops: lowering.one_shot_loops,
        double_exits: lowering.double_exits,
        shared_headers: lowering.shared_headers,
    }
}

// ---- arbitrary graphs ----

/// A random graph of `n` blocks. With `local`, edges prefer nearby blocks, which gives nested
/// loops and joins instead of noise. Unreachable blocks and irreducible cycles are common.
pub fn random_graph(rng: &mut Rng, n: usize, local: bool, with_params: bool) -> Graph {
    let mut graph = Graph { blocks: Vec::new(), arg_seed: rng.next(), padding: 0 };
    let target = |rng: &mut Rng, from: usize| {
        if local && rng.chance(85) {
            let span = 6.min(n);
            (from + n + rng.below(2 * span + 1) - span) % n
        } else {
            rng.below(n)
        }
    };
    for index in 0..n {
        let term = match rng.below(100) {
            0..=7 => Term::Return,
            8..=9 => Term::Trap,
            10..=44 => Term::Jump(target(rng, index)),
            45..=91 => Term::Branch(target(rng, index), target(rng, index)),
            _ => {
                let cases = (0..1 + rng.below(6)).map(|_| target(rng, index)).collect();
                Term::Switch(cases, target(rng, index))
            }
        };
        let params = if with_params && rng.chance(20) { 1 + rng.below(2) as u32 } else { 0 };
        graph.blocks.push(GBlock { stmts: rng.below(2) as u32, term, params });
    }
    graph
}

// ---- stress shapes ----

/// `n` sequential `if (c) { A }` statements.
pub fn if_chain(n: usize) -> Graph {
    let mut graph = Graph::default();
    let mut at = graph.add();
    for _ in 0..n {
        let then = graph.add();
        let join = graph.add();
        graph.blocks[at].stmts = 1;
        graph.blocks[at].term = Term::Branch(then, join);
        graph.blocks[then].stmts = 1;
        graph.blocks[then].term = Term::Jump(join);
        at = join;
    }
    graph
}

/// `n` nested loops, each with a body statement and an exit test.
pub fn nested_loops(n: usize) -> Graph {
    let mut graph = Graph::default();
    let entry = graph.add();
    let heads: Vec<usize> = (0..n).map(|_| graph.add()).collect();
    let latches: Vec<usize> = (0..n).map(|_| graph.add()).collect();
    let exit = graph.add();
    graph.blocks[entry].term = Term::Jump(heads[0]);
    for i in 0..n {
        graph.blocks[heads[i]].stmts = 1;
        graph.blocks[heads[i]].term = Term::Jump(if i + 1 < n { heads[i + 1] } else { latches[i] });
        // The latch of loop `i` repeats it or goes on to the latch of the loop around it.
        let outer = if i == 0 { exit } else { latches[i - 1] };
        graph.blocks[latches[i]].term = Term::Branch(heads[i], outer);
    }
    graph
}

/// `n` nested `if`s around one statement.
pub fn nested_ifs(n: usize) -> Graph {
    let mut graph = Graph::default();
    let blocks: Vec<usize> = (0..=n).map(|_| graph.add()).collect();
    let join = graph.add();
    for i in 0..n {
        graph.blocks[blocks[i]].stmts = 1;
        graph.blocks[blocks[i]].term = Term::Branch(blocks[i + 1], join);
    }
    graph.blocks[blocks[n]].stmts = 1;
    graph.blocks[blocks[n]].term = Term::Jump(join);
    graph
}

/// A switch with `n` cases; every third case falls into the next, every fifth shares its
/// target with the previous one.
pub fn big_switch(n: usize) -> Graph {
    let mut graph = Graph::default();
    let head = graph.add();
    let exit = graph.add();
    let mut targets = Vec::new();
    let mut bodies = Vec::new();
    for index in 0..n {
        if index % 5 == 4 {
            targets.push(*targets.last().unwrap_or(&exit));
            continue;
        }
        let body = graph.add();
        graph.blocks[body].stmts = 1;
        targets.push(body);
        bodies.push(body);
    }
    for (index, &body) in bodies.iter().enumerate() {
        let falls = index % 3 == 2 && index + 1 < bodies.len();
        graph.blocks[body].term = Term::Jump(if falls { bodies[index + 1] } else { exit });
    }
    graph.blocks[head].term = Term::Switch(targets, exit);
    graph
}

/// A ladder of two-entry cycles: `n` irreducible regions in a row.
pub fn irreducible_ladder(n: usize) -> Graph {
    let mut graph = Graph::default();
    let mut at = graph.add();
    for _ in 0..n {
        let (a, b, next) = (graph.add(), graph.add(), graph.add());
        graph.blocks[at].term = Term::Branch(a, b);
        graph.blocks[a].stmts = 1;
        graph.blocks[a].term = Term::Branch(b, next);
        graph.blocks[b].stmts = 1;
        graph.blocks[b].term = Term::Jump(a);
        at = next;
    }
    graph
}
