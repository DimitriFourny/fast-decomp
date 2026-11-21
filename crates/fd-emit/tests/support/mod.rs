//! Shared helpers of the integration tests: parse, structure, emit, check.

#![allow(dead_code)]

pub mod generate;
#[path = "../../../fd-structure/tests/support/generate.rs"]
pub mod structure_generate;

use fd_emit::{AstChecker, EmitInput, EmitOptions, EmitScratch, Facts, Names, NoNames};
use fd_ir::test_isa::{ABI, ISA};
use fd_ir::{AbiDesc, Cfg, DomTree, Function};
use fd_structure::{Regions, StructureScratch, structure, verify_regions};

pub const SEEDS: &[u64] = &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];

pub fn parse(text: &str) -> Function {
    let func = fd_ir::parse(text, &ISA).unwrap_or_else(|e| panic!("{e}\n{text}"));
    if let Err(violations) = fd_ir::verify(&func) {
        panic!("{violations:?}\n{text}");
    }
    func
}

/// A function with its analyses and region tree.
pub struct Prepared {
    pub func: Function,
    pub cfg: Cfg,
    pub dom: DomTree,
    pub regions: Regions,
}

pub fn prepare(func: Function) -> Prepared {
    let (mut cfg, mut dom) = (Cfg::new(), DomTree::new());
    cfg.compute(&func);
    dom.compute(&func, &cfg);
    let (mut regions, mut scratch) = (Regions::new(), StructureScratch::new());
    structure(&func, &cfg, &dom, &mut regions, &mut scratch);
    if let Err(error) = verify_regions(&func, &cfg, &regions) {
        panic!("{error}\n{}", ir_text(&func));
    }
    Prepared { func, cfg, dom, regions }
}

pub fn ir_text(func: &Function) -> String {
    let mut text = String::new();
    fd_ir::print(func, &mut text);
    text
}

impl Prepared {
    pub fn input<'a>(
        &'a self,
        abi: &'a AbiDesc,
        facts: &'a Facts<'a>,
        names: &'a dyn Names,
        options: EmitOptions,
    ) -> EmitInput<'a> {
        EmitInput {
            func: &self.func,
            cfg: &self.cfg,
            dom: &self.dom,
            regions: &self.regions,
            abi,
            facts,
            names,
            options,
        }
    }
}

/// Emits `text` (text IR for the test ISA) with the given facts, names and options, after
/// checking the lowering against the IR interpreter.
pub fn emit_with(text: &str, facts: &Facts<'_>, names: &dyn Names, options: EmitOptions) -> String {
    let prepared = prepare(parse(text));
    let input = prepared.input(&ABI, facts, names, options);
    let mut scratch = EmitScratch::new();
    if let Err(error) = AstChecker::new().check(&input, &mut scratch, SEEDS) {
        let mut out = String::new();
        fd_emit::emit(&input, &mut out, &mut scratch);
        panic!("{error}\n{text}\n{out}");
    }
    let mut out = String::new();
    fd_emit::emit(&input, &mut out, &mut scratch);
    out
}

/// Emits with no facts and no names.
pub fn emit(text: &str) -> String {
    emit_with(text, &Facts::default(), &NoNames, EmitOptions::default())
}

/// The body of an emitted function: the lines between the braces, without the declarations.
pub fn body(text: &str) -> String {
    let start = text.find("{\n").map_or(0, |at| at + 2);
    let end = text.rfind('}').unwrap_or(text.len());
    let inner = &text[start..end];
    match inner.find("\n\n") {
        Some(at) => inner[at + 2..].to_owned(),
        None => inner.to_owned(),
    }
}

/// Whether `text` is well formed as far as brackets, string literals and comments go.
pub fn balanced(text: &str) -> Result<(), String> {
    let mut stack = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => loop {
                match chars.next() {
                    Some('\\') => {
                        chars.next();
                    }
                    Some('"') => break,
                    Some('\n') | None => return Err("unterminated string".to_owned()),
                    Some(_) => {}
                }
            },
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut previous = ' ';
                loop {
                    match chars.next() {
                        Some('/') if previous == '*' => break,
                        Some(c) => previous = c,
                        None => return Err("unterminated comment".to_owned()),
                    }
                }
            }
            '(' | '[' | '{' => stack.push(c),
            ')' | ']' | '}' => {
                let open = stack.pop();
                if open
                    != Some(match c {
                        ')' => '(',
                        ']' => '[',
                        _ => '{',
                    })
                {
                    return Err(format!("unbalanced `{c}`"));
                }
            }
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err(format!("unclosed `{}`", stack[stack.len() - 1]));
    }
    for line in text.lines() {
        if line.ends_with(' ') || line.ends_with('\t') {
            return Err(format!("trailing whitespace: `{line}`"));
        }
    }
    Ok(())
}
