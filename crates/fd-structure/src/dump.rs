//! A stable text form of a region tree, for tests and debugging.
//!
//! ```text
//! b0                          a block; its jump falls through to the next node
//! b3 goto b7                  a block whose jump is a goto (also: break L0, continue L0,
//!                             break switch(b5))
//! b4 return                   a block without successor (return, tailcall, trap,
//!                             unreachable, ijump)
//! b4 return (copy)            a copy of a block that also occurs elsewhere
//! if (b5) (copy) {             a copy of an `if` (its condition's blocks occur elsewhere)
//! b7:                         b7 needs a label (`Regions::has_label`)
//! if (b1 && !b2) {            the condition names blocks: `b1` is true when b1's branch is
//!   b3                        taken
//! } else goto b9              an arm is a body, a jump, or nothing (falls through)
//! loop L0 while {             L0 is the index in `Regions::loops`; then the form
//!   ...                       (while, do-while; none for an endless loop), `continue=bN`
//! }                           when the continue target is not the header, `step=bN`
//! switch b5 {
//!   case 1, 2: {              case values; `default` for the default edge
//!     b6
//!   } fallthrough             the end of this body continues into the next case
//!   default: goto b9          a case without body: the jump of its edges, `{}` for none
//! }
//! unreachable:                the blocks the entry does not reach follow this line
//! ```

use core::fmt::Write;

use fd_ir::{Edge, Function, Op};

use crate::regions::{Cond, CondExit, CondId, LoopForm, Node, NodeId, Regions, Transfer, jump_edge};

/// Prints `regions`, the tree of `func`, in the debug text form.
pub fn dump(func: &Function, regions: &Regions) -> String {
    let mut dumper = Dumper { func, r: regions, out: String::new() };
    dumper.body(regions.root(), 0);
    if regions.unreachable_root().is_some() {
        dumper.out.push_str("unreachable:\n");
        dumper.body(regions.unreachable_root(), 0);
    }
    dumper.out
}

struct Dumper<'a> {
    func: &'a Function,
    r: &'a Regions,
    out: String,
}

impl Dumper<'_> {
    fn indent(&mut self, depth: usize) {
        for _ in 0..depth {
            self.out.push_str("  ");
        }
    }

    fn construct(&mut self, node: NodeId) {
        match self.r.node(node) {
            Node::Loop { index, .. } => write!(self.out, "L{index}"),
            Node::Switch { head, .. } => write!(self.out, "switch({head})"),
            _ => write!(self.out, "{node}"),
        }
        .unwrap_or(());
    }

    /// Prints the jump of `edge`; nothing for a fallthrough. Returns whether it printed.
    fn jump(&mut self, edge: Edge) -> bool {
        match self.r.transfer(edge) {
            Transfer::Next => return false,
            Transfer::Goto => write!(self.out, "goto {}", self.func.edge_target(edge)).unwrap_or(()),
            Transfer::Break(node) => {
                self.out.push_str("break ");
                self.construct(node);
            }
            Transfer::Continue(node) => {
                self.out.push_str("continue ");
                self.construct(node);
            }
            Transfer::Operand => self.out.push_str("operand"),
            Transfer::Unset => self.out.push_str("unset"),
        }
        true
    }

    fn cond(&mut self, cond: CondId, top: bool) {
        match self.r.cond(cond) {
            Cond::Leaf { block, negated } => {
                write!(self.out, "{}{block}", if negated { "!" } else { "" }).unwrap_or(());
            }
            Cond::Not(inner) => {
                self.out.push_str("!(");
                self.cond(inner, true);
                self.out.push(')');
            }
            Cond::And(a, b) | Cond::Or(a, b) => {
                let operator = if matches!(self.r.cond(cond), Cond::And(..)) { " && " } else { " || " };
                if !top {
                    self.out.push('(');
                }
                self.cond(a, false);
                self.out.push_str(operator);
                self.cond(b, false);
                if !top {
                    self.out.push(')');
                }
            }
        }
    }

    /// Prints an arm after its introducer: a body in braces, or the jump of `edge`.
    /// Returns whether anything other than an empty fallthrough was printed.
    fn arm(&mut self, edge: Option<Edge>, body: NodeId, depth: usize) -> bool {
        if body.is_some() {
            self.out.push_str("{\n");
            self.body(body, depth + 1);
            self.indent(depth);
            self.out.push('}');
            return true;
        }
        match edge {
            Some(edge) if self.jump(edge) => true,
            _ => {
                self.out.push_str("{}");
                false
            }
        }
    }

    fn body(&mut self, first: NodeId, depth: usize) {
        for node in self.r.body(first) {
            // A label stands in front of the original only.
            let entry = match self.r.node(node) {
                Node::Loop { .. } => None,
                _ if self.r.is_copy(node) => None,
                _ => Some(self.r.entry_block(node)),
            };
            if let Some(block) = entry.filter(|&b| self.r.has_label(b)) {
                self.indent(depth);
                writeln!(self.out, "{block}:").unwrap_or(());
            }
            self.indent(depth);
            match self.r.node(node) {
                Node::Block { block } => {
                    write!(self.out, "{block}").unwrap_or(());
                    match jump_edge(self.func, block) {
                        Some(edge) => {
                            let at = self.out.len();
                            self.out.push(' ');
                            if !self.jump(edge) {
                                self.out.truncate(at);
                            }
                        }
                        None => {
                            let name = match self.func.terminator(block).map(|t| self.func.op(t)) {
                                Some(Op::Return) => "return",
                                Some(Op::TailCall) => "tailcall",
                                Some(Op::Trap) => "trap",
                                Some(Op::Unreachable) => "unreachable",
                                Some(Op::IndirectJump) => "ijump",
                                _ => "?",
                            };
                            write!(self.out, " {name}").unwrap_or(());
                        }
                    }
                    if self.r.is_copy(node) {
                        self.out.push_str(" (copy)");
                    }
                }
                Node::If { cond, then_body, else_body, .. } => {
                    let mut arm_edge = [None, None];
                    self.r.for_each_cond_exit(self.func, cond, &mut |edge, exit| match exit {
                        CondExit::Then => arm_edge[0] = Some(edge),
                        CondExit::Else => arm_edge[1] = Some(edge),
                        CondExit::Operand(_) => {}
                    });
                    self.out.push_str("if (");
                    self.cond(cond, true);
                    self.out.push_str(if self.r.is_copy(node) { ") (copy) " } else { ") " });
                    self.arm(arm_edge[0], then_body, depth);
                    let at = self.out.len();
                    self.out.push_str(" else ");
                    if !self.arm(arm_edge[1], else_body, depth) {
                        self.out.truncate(at);
                    }
                }
                Node::Switch { head, .. } => {
                    writeln!(self.out, "switch {head} {{").unwrap_or(());
                    let default = self.func.block_succs(head).last();
                    for case in self.r.cases(node) {
                        self.indent(depth + 1);
                        let edges = self.r.case_edges(case);
                        let mut values: Vec<u64> = edges
                            .iter()
                            .filter(|&&e| Some(e) != default)
                            .map(|&e| self.func.edge(e).case)
                            .collect();
                        values.sort_unstable();
                        let mut separator = "case ";
                        for value in values {
                            write!(self.out, "{separator}{value}").unwrap_or(());
                            separator = ", ";
                        }
                        if edges.iter().any(|&e| Some(e) == default) {
                            self.out.push_str(if separator == "case " { "default" } else { ", default" });
                        }
                        self.out.push_str(": ");
                        self.arm(edges.first().copied(), case.body, depth + 1);
                        if case.falls_through {
                            self.out.push_str(" fallthrough");
                        }
                        self.out.push('\n');
                    }
                    self.indent(depth);
                    self.out.push('}');
                }
                Node::Loop { index, body } => {
                    write!(self.out, "loop L{index} ").unwrap_or(());
                    if let Some(info) = self.r.loop_info(node) {
                        match info.form {
                            LoopForm::Endless => {}
                            LoopForm::While => self.out.push_str("while "),
                            LoopForm::DoWhile => self.out.push_str("do-while "),
                        }
                        if info.continue_target != info.header {
                            write!(self.out, "continue={} ", info.continue_target).unwrap_or(());
                        }
                        if info.step.is_some() {
                            write!(self.out, "step={} ", info.step).unwrap_or(());
                        }
                    }
                    self.out.push_str("{\n");
                    self.body(body, depth + 1);
                    self.indent(depth);
                    self.out.push('}');
                }
            }
            self.out.push('\n');
        }
    }
}
