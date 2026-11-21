//! A loaded and discovered image, and what can be asked of it.

use std::fmt;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use fd_core::Va;
use fd_discover::{DiscoverError, FuncId, Program};
use fd_image::{Abi, Image, LoadError};
use fd_ir::AbiDesc;
use fd_libdata::Library;

use fd_analysis::stack::CanarySource;
use fd_ir::RegId;

use crate::names::{FuncName, Names};
use crate::resolver::ImportSpecs;
use crate::schedule::Schedule;
use crate::worker::{Callees, FuncOutput, IrStage, Summary, TextOptions, VerifyOptions, Work, Worker};

/// How a session is opened.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Worker threads for discovery and for runs; 0 means one per CPU.
    pub jobs: usize,
    /// Functions with more machine instructions than this are not decompiled: they get a
    /// `size-cutoff` diagnostic and state. `None` (the default): no cut-off. No stage needs one
    /// today (every stage is near-linear; discovery itself cuts at 16 M instructions).
    pub max_function_insts: Option<u32>,
}

/// Per-function processing options shared by `decompile_one` and `run`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FuncOptions {
    /// Run the checkers after every stage (slow).
    pub verify: Option<VerifyOptions>,
    pub text: TextOptions,
}

/// Why a file cannot be opened.
#[derive(Debug)]
pub enum Error {
    Load(LoadError),
    Discover(DiscoverError),
    ThreadPool(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Load(e) => e.fmt(f),
            Error::Discover(e) => e.fmt(f),
            Error::ThreadPool(e) => write!(f, "cannot start the worker threads: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// A function to look up.
#[derive(Clone, Copy, Debug)]
pub enum Selector<'a> {
    /// Exact display name (symbol, import of a thunk, or `sub_<hex>`).
    Name(&'a str),
    /// The entry address or any address inside the function's blocks.
    Address(Va),
}

/// Why a [`Selector`] matched no single function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectError {
    NotFound,
    /// Several functions have this name: their ids, by address.
    Ambiguous(Vec<FuncId>),
}

/// One row of [`Session::functions`].
#[derive(Clone, Copy, Debug)]
pub struct FuncInfo<'s> {
    pub id: FuncId,
    pub entry: Va,
    /// Bytes of code in the function's blocks.
    pub size: u64,
    pub instructions: u32,
    pub name: FuncName<'s>,
}

/// An image, its discovered program and a thread pool.
pub struct Session {
    image: Image,
    program: Program,
    abi: &'static AbiDesc,
    library: Option<&'static Library>,
    options: Options,
    pool: rayon::ThreadPool,
    pub(crate) load_time: Duration,
    pub(crate) discover_time: Duration,
    /// Call facts of the imports, and the prototypes of own functions named like library ones.
    pub(crate) imports: ImportSpecs,
    /// (function, index into `imports`' own prototypes), sorted by function.
    pub(crate) own_protos: Vec<(FuncId, u32)>,
    /// Stack-protector facts: the canary sources and the entries of the check functions (sorted).
    pub(crate) canary_sources: Vec<CanarySource>,
    pub(crate) canary_checks: Vec<Va>,
    /// The `Return` read list the lifter uses (`fd_x86::interface_return_reads`).
    pub(crate) return_reads: Vec<RegId>,
}

/// The stack-protector facts of an image: where canary values come from (System V: `fs:0x28`;
/// PE: the `__security_cookie` of the load configuration; symbols `__stack_chk_guard` and mingw's
/// `.refptr.__stack_chk_guard`), and the entries of the functions that check or fail
/// (`__stack_chk_fail`, `__security_check_cookie`, their import thunks).
fn canary_facts(image: &Image, program: &Program, abi: &AbiDesc) -> (Vec<CanarySource>, Vec<Va>) {
    let mut sources = Vec::new();
    if !abi.args_share_positions {
        sources.push(CanarySource::Tls { base: fd_x86::regs::FS_BASE, offset: 0x28 });
    }
    if let Some(cookie) = image.security_cookie() {
        sources.push(CanarySource::Global(cookie));
    }
    for symbol in image.symbols() {
        match symbol.name {
            "__stack_chk_guard" => sources.push(CanarySource::Global(symbol.va)),
            ".refptr.__stack_chk_guard" => sources.push(CanarySource::Indirect(symbol.va)),
            _ => {}
        }
    }
    sources.sort_unstable_by_key(|s| format!("{s:?}"));
    sources.dedup();
    let is_check_name = |name: &str| {
        let name = name.strip_prefix("__imp_").unwrap_or(name);
        let name = name.split('@').next().unwrap_or(name);
        matches!(name, "__stack_chk_fail" | "__security_check_cookie")
    };
    let mut checks = Vec::new();
    for f in program.functions() {
        let named = f.name().is_some_and(is_check_name)
            || f.thunk_import().and_then(|i| image.import_by_index(i)).is_some_and(|i| is_check_name(i.name));
        if named {
            checks.push(f.entry());
        }
    }
    for import in image.imports() {
        if is_check_name(import.name)
            && let Some(stub) = import.stub
        {
            checks.push(Va(stub));
        }
    }
    checks.sort_unstable();
    checks.dedup();
    (sources, checks)
}

/// Loads only the image (any supported format and architecture, no discovery).
pub fn load_image(path: impl AsRef<Path>) -> Result<Image, Error> {
    Image::open(path).map_err(Error::Load)
}

/// Loads `path`, picks the ABI from the image and discovers its functions.
pub fn open(path: impl AsRef<Path>, options: &Options) -> Result<Session, Error> {
    let clock = Instant::now();
    let image = load_image(path)?;
    Session::from_image(image, options, clock.elapsed())
}

impl Session {
    /// Discovers the functions of an image loaded by the caller.
    pub fn from_image(image: Image, options: &Options, load_time: Duration) -> Result<Session, Error> {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(options.jobs)
            .thread_name(|i| format!("fd-worker-{i}"))
            .build()
            .map_err(|e| Error::ThreadPool(e.to_string()))?;
        let (abi, library): (&'static AbiDesc, _) = match image.abi() {
            Abi::Win64 => (&fd_x86::WIN64, Some(Library::for_abi(fd_libdata::Abi::Win64))),
            Abi::SysV => (&fd_x86::SYSV, Some(Library::for_abi(fd_libdata::Abi::SysV))),
            // Discovery refuses the architecture below; no x86 ABI applies.
            Abi::Darwin => (&fd_x86::SYSV, None),
        };
        let clock = Instant::now();
        let noreturn = |name: &str, lib: Option<&str>| match library {
            Some(library) => library.is_noreturn(name, lib),
            None => fd_discover::default_noreturn_import(name, lib),
        };
        let discover_options =
            fd_discover::Options { noreturn_import: &noreturn, ..fd_discover::Options::default() };
        let program =
            pool.install(|| fd_discover::discover(&image, &discover_options)).map_err(Error::Discover)?;
        let mut imports = ImportSpecs::build(&image, library, abi);
        let own_protos = imports.own_prototypes(&program, &image, library, abi);
        let (canary_sources, canary_checks) = canary_facts(&image, &program, abi);
        let mut return_reads = Vec::new();
        fd_x86::interface_return_reads(abi, &mut return_reads);
        Ok(Session {
            image,
            program,
            abi,
            library,
            options: *options,
            pool,
            load_time,
            discover_time: clock.elapsed(),
            imports,
            own_protos,
            canary_sources,
            canary_checks,
            return_reads,
        })
    }

    /// The index of function `id`'s own prototype, if it has one.
    pub(crate) fn own_proto(&self, id: FuncId) -> Option<u32> {
        let at = self.own_protos.binary_search_by_key(&id, |p| p.0).ok()?;
        Some(self.own_protos[at].1)
    }

    pub fn image(&self) -> &Image {
        &self.image
    }

    pub fn program(&self) -> &Program {
        &self.program
    }

    /// The calling convention of the image (System V for ELF, Windows x64 for PE).
    pub fn abi(&self) -> &'static AbiDesc {
        self.abi
    }

    /// The library knowledge of the image's ABI.
    pub fn library(&self) -> Option<&'static Library> {
        self.library
    }

    pub fn options(&self) -> &Options {
        &self.options
    }

    pub fn names(&self) -> Names<'_> {
        Names::new(&self.image, &self.program)
    }

    pub fn threads(&self) -> usize {
        self.pool.current_num_threads()
    }

    pub(crate) fn pool(&self) -> &rayon::ThreadPool {
        &self.pool
    }

    pub fn load_time(&self) -> Duration {
        self.load_time
    }

    pub fn discover_time(&self) -> Duration {
        self.discover_time
    }

    /// Every function, by address.
    pub fn functions(&self) -> impl ExactSizeIterator<Item = FuncInfo<'_>> + '_ {
        let names = self.names();
        self.program.functions().map(move |f| FuncInfo {
            id: f.id(),
            entry: f.entry(),
            size: f.code_size(),
            instructions: f.num_instructions(),
            name: names.function(f.id()),
        })
    }

    /// The names of the discovery flags of function `id` (`noreturn`, `unresolved-jump`, …).
    pub fn flags(&self, id: FuncId) -> impl Iterator<Item = &'static str> {
        crate::text::flag_names(self, id)
    }

    /// Finds one function.
    pub fn select(&self, selector: Selector<'_>) -> Result<FuncId, SelectError> {
        match selector {
            Selector::Name(name) => {
                let names = self.names();
                let mut text = String::new();
                let mut found = Vec::new();
                for f in self.program.functions() {
                    use std::fmt::Write;
                    text.clear();
                    let _ = write!(text, "{}", names.function(f.id()));
                    if text == name {
                        found.push(f.id());
                    }
                }
                match found.len() {
                    0 => Err(SelectError::NotFound),
                    1 => Ok(found[0]),
                    _ => Err(SelectError::Ambiguous(found)),
                }
            }
            Selector::Address(va) => self.program.function_at(va).map_or_else(
                || {
                    self.program
                        .functions()
                        .find(|f| f.block_ranges().any(|(start, end)| start <= va && va < end))
                        .map(|f| f.id())
                        .ok_or(SelectError::NotFound)
                },
                Ok,
            ),
        }
    }

    /// A worker: the reusable state for processing functions on one thread.
    pub fn new_worker(&self) -> Worker {
        Worker::new()
    }

    /// Decompiles one function. Its callees are processed first (bottom-up, only as far as
    /// their summaries need), so the result is the one a whole-program [`run`](Session::run)
    /// gives for this function.
    pub fn decompile_one<'w>(
        &self,
        id: FuncId,
        worker: &'w mut Worker,
        options: &FuncOptions,
    ) -> FuncOutput<'w> {
        let schedule = Schedule::closure(&self.program, &[id]);
        let summaries: Vec<OnceLock<Summary>> =
            (0..self.program.num_functions()).map(|_| OnceLock::new()).collect();
        let callees = Callees { schedule: &schedule, summaries: &summaries };
        let last = schedule.num_components() as u32 - 1;
        // Components are numbered callees first; the selected function's component is the last.
        let summaries = &summaries;
        let publish = |member: FuncId| {
            move |summary| {
                let _ = summaries[member.index()].set(summary);
            }
        };
        for component in 0..=last {
            for &member in schedule.members(component).iter().filter(|&&m| m != id) {
                worker.run(self, member, Work::SummaryOnly, Some(callees), &mut publish(member));
            }
        }
        let work = Work::Full { verify: options.verify, text: options.text };
        worker.run(self, id, work, Some(callees), &mut publish(id))
    }

    /// Appends the IR of function `id` at `stage` to `out`.
    pub fn ir_text(
        &self,
        id: FuncId,
        stage: IrStage,
        options: TextOptions,
        worker: &mut Worker,
        out: &mut String,
    ) -> Result<(), String> {
        worker.ir_text(self, id, stage, options, out)
    }

    /// Appends the disassembly of function `id` to `out`, block by block with the edges.
    pub fn disassemble(&self, id: FuncId, out: &mut String) -> Result<(), String> {
        crate::text::disassemble(self, id, out)
    }
}
