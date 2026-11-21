//! Quality counters over a region tree.

use fd_ir::{Edge, Function};

use crate::regions::{Cond, CondExit, CondId, LoopForm, Node, NodeId, Regions, Transfer, jump_edge};

/// Counters describing how well a function structured. Jumps are counted per *site*: a `Jump`,
/// one arm of an `if` (whatever the number of condition edges it stands for) or one switch case.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Metrics {
    /// Blocks in the tree, unreachable ones included; copies not counted.
    pub blocks: u32,
    /// Copies of blocks ([`Regions::is_copy`]).
    pub copies: u32,
    /// Instructions in those copies (parameters and terminators included).
    pub copied_insts: u32,
    pub unreachable_blocks: u32,
    pub nodes: u32,
    pub ifs: u32,
    pub switches: u32,
    pub cases: u32,
    /// Cases that continue into the next case.
    pub case_fallthroughs: u32,
    pub loops_endless: u32,
    pub loops_while: u32,
    pub loops_do_while: u32,
    /// `While` loops with a known step block (candidates for `for`).
    pub loops_with_step: u32,
    /// `if`s whose condition combines several blocks.
    pub short_circuit_conditions: u32,
    /// `&&` and `||` operators in those conditions.
    pub condition_operators: u32,
    pub gotos: u32,
    /// Blocks that need a label.
    pub labels: u32,
    /// `break` out of the innermost enclosing loop or switch.
    pub breaks: u32,
    /// `continue` of the innermost enclosing loop.
    pub continues: u32,
    /// `Break` of a construct that is not the innermost one: a `goto` in C.
    pub labeled_breaks: u32,
    /// `Continue` of a loop that is not the innermost one: a `goto` in C.
    pub labeled_continues: u32,
    /// Deepest nesting of a node; 0 when everything is at the top level.
    pub max_depth: u32,
}

impl Metrics {
    /// Computes the counters of `regions`, the tree of `func`.
    pub fn of(func: &Function, regions: &Regions) -> Metrics {
        let mut counter = Counter { func, r: regions, m: Metrics::default() };
        let top = Scope { depth: 0, breakable: NodeId::NONE, loop_: NodeId::NONE };
        counter.body(regions.root(), top);
        let before = counter.m.blocks;
        counter.body(regions.unreachable_root(), top);
        counter.m.unreachable_blocks = counter.m.blocks - before;
        counter.m.labels = func.blocks().filter(|&b| regions.has_label(b)).count() as u32;
        counter.m
    }

    /// Jumps a C printer has to write as `goto`: gotos plus breaks and continues that C cannot
    /// express because they skip a level.
    pub fn c_gotos(&self) -> u32 {
        self.gotos + self.labeled_breaks + self.labeled_continues
    }

    pub fn loops(&self) -> u32 {
        self.loops_endless + self.loops_while + self.loops_do_while
    }

    /// Adds the counters of another function; `max_depth` becomes the maximum.
    pub fn add(&mut self, other: &Metrics) {
        let depth = self.max_depth.max(other.max_depth);
        macro_rules! sum {
            ($($field:ident)*) => { $(self.$field += other.$field;)* };
        }
        sum!(blocks copies copied_insts unreachable_blocks nodes ifs switches cases case_fallthroughs loops_endless loops_while
             loops_do_while loops_with_step short_circuit_conditions condition_operators gotos labels breaks
             continues labeled_breaks labeled_continues);
        self.max_depth = depth;
    }
}

#[derive(Clone, Copy)]
struct Scope {
    depth: u32,
    /// Innermost enclosing loop or switch.
    breakable: NodeId,
    /// Innermost enclosing loop.
    loop_: NodeId,
}

struct Counter<'a> {
    func: &'a Function,
    r: &'a Regions,
    m: Metrics,
}

impl Counter<'_> {
    fn site(&mut self, edge: Edge, scope: Scope) {
        match self.r.transfer(edge) {
            Transfer::Goto => self.m.gotos += 1,
            Transfer::Break(node) if node == scope.breakable => self.m.breaks += 1,
            Transfer::Break(_) => self.m.labeled_breaks += 1,
            Transfer::Continue(node) if node == scope.loop_ => self.m.continues += 1,
            Transfer::Continue(_) => self.m.labeled_continues += 1,
            Transfer::Next | Transfer::Operand | Transfer::Unset => {}
        }
    }

    fn operators(&self, cond: CondId) -> u32 {
        match self.r.cond(cond) {
            Cond::Leaf { .. } => 0,
            Cond::Not(inner) => self.operators(inner),
            Cond::And(a, b) | Cond::Or(a, b) => 1 + self.operators(a) + self.operators(b),
        }
    }

    /// The instructions of the blocks a condition evaluates.
    fn cond_insts(&self, cond: CondId) -> u32 {
        match self.r.cond(cond) {
            Cond::Leaf { block, .. } => self.func.block_insts(block).count() as u32,
            Cond::Not(inner) => self.cond_insts(inner),
            Cond::And(a, b) | Cond::Or(a, b) => self.cond_insts(a) + self.cond_insts(b),
        }
    }

    fn body(&mut self, first: NodeId, scope: Scope) {
        let inner = Scope { depth: scope.depth + 1, ..scope };
        for node in self.r.body(first) {
            self.m.nodes += 1;
            self.m.max_depth = self.m.max_depth.max(scope.depth);
            match self.r.node(node) {
                Node::Block { block } => {
                    if self.r.is_copy(node) {
                        self.m.copies += 1;
                        self.m.copied_insts += self.func.block_insts(block).count() as u32;
                    } else {
                        self.m.blocks += 1;
                    }
                    if let Some(edge) = jump_edge(self.func, block) {
                        self.site(edge, scope);
                    }
                }
                Node::If { cond, then_body, else_body, .. } => {
                    self.m.ifs += 1;
                    let operators = self.operators(cond);
                    if self.r.is_copy(node) {
                        self.m.copies += operators + 1;
                        self.m.copied_insts += self.cond_insts(cond);
                    } else {
                        self.m.blocks += operators + 1;
                    }
                    self.m.condition_operators += operators;
                    self.m.short_circuit_conditions += u32::from(operators > 0);
                    // One site per arm without a body.
                    let mut arm_edge = [None, None];
                    self.r.for_each_cond_exit(self.func, cond, &mut |edge, exit| match exit {
                        CondExit::Then => arm_edge[0] = Some(edge),
                        CondExit::Else => arm_edge[1] = Some(edge),
                        CondExit::Operand(_) => {}
                    });
                    for (edge, body) in arm_edge.into_iter().zip([then_body, else_body]) {
                        if let Some(edge) = edge.filter(|_| body.is_none()) {
                            self.site(edge, scope);
                        }
                    }
                    self.body(then_body, inner);
                    self.body(else_body, inner);
                }
                Node::Switch { .. } => {
                    self.m.switches += 1;
                    self.m.blocks += 1;
                    let in_switch = Scope { breakable: node, ..scope };
                    let in_case = Scope { breakable: node, ..inner };
                    for case in self.r.cases(node) {
                        self.m.cases += 1;
                        self.m.case_fallthroughs += u32::from(case.falls_through);
                        match self.r.case_edges(case).first() {
                            Some(&edge) if case.body.is_none() => self.site(edge, in_switch),
                            _ => self.body(case.body, in_case),
                        }
                    }
                }
                Node::Loop { body, .. } => {
                    if let Some(info) = self.r.loop_info(node) {
                        match info.form {
                            LoopForm::Endless => self.m.loops_endless += 1,
                            LoopForm::While => self.m.loops_while += 1,
                            LoopForm::DoWhile => self.m.loops_do_while += 1,
                        }
                        self.m.loops_with_step += u32::from(info.step.is_some());
                    }
                    self.body(body, Scope { breakable: node, loop_: node, ..inner });
                }
            }
        }
    }
}
