//! Making signature files from programs that have names: a PE with its PDB (the library each
//! function's object came from says what is library code), or an image with symbols and the
//! static archives whose functions are the library (docs/internals/LIBID.md, section 4).

use fd_discover::{FuncId, Program};
use fd_image::Image;
use fd_names::pdb::{PdbModule, PdbModules};
use rustc_hash::FxHashSet;

use crate::file::{Builder, CALLS, Entry, NO_NAME, OWN};
use crate::hash::{Hasher, name_hash};
use crate::sig::{NO_FUNCTION, ProgramSigs};

/// What a module's object is, by the library it came from (`msvcpe.module_class`'s rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleClass {
    /// The C runtime: `libcmt`, `libucrt`, `libvcruntime`, `msvcrt` (the static part of `/MD`),
    /// other libraries of the toolset or the Windows SDK.
    Crt,
    /// The C++ standard library and the concurrency runtime: `libcpmt`, `msvcprt`, `libconcrt`.
    Cxx,
    /// An import library's thunks, `Import:` modules.
    Import,
    /// `* Linker *`.
    Linker,
    /// Any other static library (vcpkg's, a bundled dependency).
    OtherLibrary,
    /// The program's own objects.
    Own,
}

impl ModuleClass {
    pub fn name(self) -> &'static str {
        match self {
            ModuleClass::Crt => "crt",
            ModuleClass::Cxx => "cxx",
            ModuleClass::Import => "import",
            ModuleClass::Linker => "linker",
            ModuleClass::OtherLibrary => "third-party",
            ModuleClass::Own => "own",
        }
    }

    /// Runtime code: what signature files are made of.
    pub fn is_runtime(self) -> bool {
        matches!(self, ModuleClass::Crt | ModuleClass::Cxx)
    }
}

/// The runtime libraries of the MSVC toolset and the Windows SDK, by base name.
const RUNTIME_LIBS: &[(&str, ModuleClass)] = &[
    ("chkstk", ModuleClass::Crt),
    ("comsuppw", ModuleClass::Cxx),
    ("concrt", ModuleClass::Cxx),
    ("legacy_stdio_definitions", ModuleClass::Crt),
    ("legacy_stdio_wide_specifiers", ModuleClass::Crt),
    ("libcmt", ModuleClass::Crt),
    ("libcmtd", ModuleClass::Crt),
    ("libconcrt", ModuleClass::Cxx),
    ("libconcrtd", ModuleClass::Cxx),
    ("libcpmt", ModuleClass::Cxx),
    ("libcpmt1", ModuleClass::Cxx),
    ("libcpmtd", ModuleClass::Cxx),
    ("libucrt", ModuleClass::Crt),
    ("libucrtd", ModuleClass::Crt),
    ("libvcruntime", ModuleClass::Crt),
    ("libvcruntimed", ModuleClass::Crt),
    ("msvcprt", ModuleClass::Cxx),
    ("msvcprtd", ModuleClass::Cxx),
    ("msvcrt", ModuleClass::Crt),
    ("msvcrtd", ModuleClass::Crt),
    ("msvcurt", ModuleClass::Cxx),
    ("oldnames", ModuleClass::Crt),
    ("ucrt", ModuleClass::Crt),
    ("ucrtd", ModuleClass::Crt),
    ("vcruntime", ModuleClass::Crt),
    ("vcruntimed", ModuleClass::Crt),
];

/// The base name of a library path, lower case, without `.lib` (`…\libcmt.lib` → `libcmt`).
pub fn library_base(object: &str) -> Option<String> {
    let low = object.to_ascii_lowercase().replace('/', "\\");
    let file = low.rsplit('\\').next().unwrap_or(&low);
    file.strip_suffix(".lib").map(str::to_string)
}

/// The class of a module by the library its object came from.
pub fn module_class(module: &PdbModule) -> ModuleClass {
    let (name, object) = (module.name.as_str(), module.object.as_str());
    if name == "* Linker *" {
        return ModuleClass::Linker;
    }
    if name.starts_with("Import:") || name.starts_with("* CIL *") {
        return ModuleClass::Import;
    }
    let low = object.to_ascii_lowercase().replace('/', "\\");
    if low.ends_with(".lib") && object != name {
        let base = library_base(object).unwrap_or_default();
        let lname = name.to_ascii_lowercase();
        if lname.ends_with(".dll") || lname.ends_with(".exe") || lname.ends_with(".drv") {
            return ModuleClass::Import;
        }
        if let Some(&(_, class)) = RUNTIME_LIBS.iter().find(|(b, _)| *b == base) {
            return class;
        }
        if low.contains("\\windows kits\\") && low.contains("\\um\\") {
            return ModuleClass::Import;
        }
        if low.contains("\\vc\\tools\\msvc\\") || low.contains("\\windows kits\\") {
            return ModuleClass::Crt;
        }
        return ModuleClass::OtherLibrary;
    }
    ModuleClass::Own
}

/// The names a PDB gives each address (several where identical code was folded), sorted by
/// address, each address's names sorted.
pub fn names_by_address(debug: &fd_names::debug::DebugInfo) -> Vec<(u64, Vec<String>)> {
    let mut all: Vec<(u64, &str)> = debug.functions.iter().map(|f| (f.va, f.name.as_str())).collect();
    all.sort_unstable();
    all.dedup();
    let mut out: Vec<(u64, Vec<String>)> = Vec::new();
    for (va, name) in all {
        match out.last_mut() {
            Some((last, names)) if *last == va => names.push(name.to_string()),
            _ => out.push((va, vec![name.to_string()])),
        }
    }
    out
}

/// Own-code entries are kept for functions up to this many bytes: a library function that long
/// or longer and identical to a program's own code was not seen (LIBID.md, section 5).
pub const OWN_MAX: u32 = 256;

/// How each function of the program is described.
pub struct Labels<'a> {
    /// The names at each function's entry (empty: none), by function id.
    pub names: Vec<&'a [String]>,
    /// Per function: `Some(library)` for library code, `None` for the program's own.
    pub library: Vec<Option<&'a str>>,
}

/// Adds the program's entries to `out`: one per named library function, one own-code entry per
/// function of the program's own up to [`OWN_MAX`] bytes.
pub fn add_program(
    out: &mut Builder,
    image: &Image,
    program: &Program,
    sigs: &ProgramSigs,
    labels: &Labels<'_>,
) {
    let _ = image;
    for f in program.functions() {
        let id = f.id();
        if f.thunk_import().is_some() || f.funclet().is_some() {
            continue;
        }
        let Some(sig) = sigs.sigs.get(id.index()) else { continue };
        if sig.len == 0 {
            continue;
        }
        let names = labels.names.get(id.index()).copied().unwrap_or(&[]);
        let library = labels.library.get(id.index()).copied().flatten();
        let calls = calls_hash(sigs, id, |g| {
            labels.names.get(g as usize).and_then(|n| n.first()).map(String::as_str)
        });
        let base = Entry {
            code: sig.code,
            data: sig.data,
            calls: calls.unwrap_or(0),
            len: sig.len,
            name: NO_NAME,
            library: 0,
            flags: if calls.is_some() { CALLS } else { 0 },
        };
        match library {
            Some(_) if names.iter().any(|n| is_funclet_name(n)) => {}
            Some(lib) if !names.is_empty() => {
                let library = out.intern_library(lib);
                for name in names {
                    let name = out.intern_name(name);
                    out.entries.push(Entry { name, library, ..base });
                }
            }
            Some(_) => {}
            None if sig.len <= OWN_MAX => {
                let library = out.intern_library("");
                out.entries.push(Entry { library, flags: base.flags | OWN, ..base });
            }
            None => {}
        }
    }
}

/// A name MSVC gives an exception funclet (`` `f'::`1'::dtor$0 ``, `f$fin$0`): named after its
/// parent, and as generic as the cleanup it runs.
pub fn is_funclet_name(name: &str) -> bool {
    ["$fin$", "$filt$", "::dtor$", "::catch$", "::fin$", "::filt$"].iter().any(|p| name.contains(p))
}

/// The call context of function `id`: the hash of the names of the functions it calls, in
/// order (the first of a function's names, which are sorted), or `None` when one has no name.
pub fn calls_hash<'n>(sigs: &ProgramSigs, id: FuncId, name: impl Fn(u32) -> Option<&'n str>) -> Option<u64> {
    let mut h = Hasher::new(4);
    for &callee in sigs.callees_of(id) {
        if callee == NO_FUNCTION {
            return None;
        }
        h.u64(name_hash(name(callee)?));
    }
    Some(h.finish())
}

/// Labels from a PDB: names by address, library by the module of the function's entry; with
/// `whole`, every function is library code of that name (a runtime DLL's own PDB, whose
/// objects come from no library).
pub fn pdb_labels<'a>(
    program: &Program,
    names: &'a [(u64, Vec<String>)],
    modules: &'a PdbModules,
    whole: Option<&'a str>,
    bases: &'a mut Vec<String>,
) -> Labels<'a> {
    let n = program.num_functions();
    let mut out_names: Vec<&[String]> = Vec::with_capacity(n);
    let mut libs: Vec<Option<usize>> = Vec::with_capacity(n);
    for f in program.functions() {
        let va = f.entry().0;
        let at = names.binary_search_by_key(&va, |e| e.0).ok();
        out_names.push(at.map_or(&[][..], |i| names[i].1.as_slice()));
        let module = modules.module_at(va);
        let lib = match (whole, module) {
            (Some(_), Some(m)) if !matches!(module_class(m), ModuleClass::Import | ModuleClass::Linker) => {
                Some(usize::MAX)
            }
            (Some(_), None) => Some(usize::MAX),
            (None, Some(m)) if module_class(m).is_runtime() => {
                let base = library_base(&m.object).unwrap_or_default();
                Some(match bases.iter().position(|b| *b == base) {
                    Some(i) => i,
                    None => {
                        bases.push(base);
                        bases.len() - 1
                    }
                })
            }
            _ => None,
        };
        libs.push(lib);
    }
    let bases: &'a Vec<String> = bases;
    let library = libs
        .into_iter()
        .map(|l| match l {
            Some(usize::MAX) => whole,
            Some(i) => bases.get(i).map(String::as_str),
            None => None,
        })
        .collect();
    Labels { names: out_names, library }
}

/// The compiler builds (`19.38.33030`) of the runtime modules, per library (with `whole`,
/// every module, as library `whole`).
pub fn runtime_builds(modules: &PdbModules, whole: Option<&str>) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for m in &modules.modules {
        let class = module_class(m);
        let library = match whole {
            Some(w) if !matches!(class, ModuleClass::Import | ModuleClass::Linker) => w.to_string(),
            None if class.is_runtime() => library_base(&m.object).unwrap_or_default(),
            _ => continue,
        };
        let Some(c) = m.compiler.filter(|c| c[0] >= 19) else { continue };
        let build = format!("{}.{}.{}", c[0], c[1], c[2]);
        match out.iter_mut().find(|l| l.0 == library) {
            Some(l) => l.1.push(build),
            None => out.push((library, vec![build])),
        }
    }
    out
}

/// The toolset versions (`14.38`) of compiler builds (`19.38.33030`): MSVC's compiler 19.N
/// belongs to toolset 14.N.
pub fn toolsets_of(builds: &[String]) -> Vec<String> {
    let mut out: Vec<String> = builds
        .iter()
        .filter_map(|b| {
            let mut parts = b.split('.');
            let major: u32 = parts.next()?.parse().ok()?;
            let minor: u32 = parts.next()?.parse().ok()?;
            (major == 19).then(|| format!("14.{minor}"))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The global symbols an `ar` archive (a static library: `.a`, `.lib`) defines, from its symbol
/// table member (the first `/` member, in the System V / GNU and Microsoft layouts).
pub fn archive_symbols(data: &[u8]) -> Result<FxHashSet<String>, &'static str> {
    let body = data.strip_prefix(b"!<arch>\n").ok_or("not an ar archive")?;
    let header = body.get(..60).ok_or("truncated archive")?;
    let name = std::str::from_utf8(&header[..16]).map_err(|_| "bad member name")?.trim_end();
    if name != "/" {
        return Err("the archive has no symbol table (run ranlib)");
    }
    let size: usize = std::str::from_utf8(&header[48..58])
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .ok_or("bad member size")?;
    let table = body.get(60..60usize.saturating_add(size)).ok_or("truncated symbol table")?;
    let count =
        u32::from_be_bytes(table.get(..4).ok_or("truncated symbol table")?.try_into().unwrap_or([0; 4]))
            as usize;
    let strings =
        table.get(4usize.saturating_add(count.saturating_mul(4))..).ok_or("truncated symbol table")?;
    let mut out = FxHashSet::default();
    for name in strings.split(|&b| b == 0).take(count) {
        if let Ok(name) = std::str::from_utf8(name)
            && !name.is_empty()
        {
            out.insert(name.to_string());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(name: &str, object: &str) -> PdbModule {
        PdbModule { name: name.to_string(), object: object.to_string(), compiler: None }
    }

    #[test]
    fn classes() {
        let lib = r"D:\a\_work\1\s\binaries\amd64ret\lib\amd64\libcmt.lib";
        assert_eq!(module_class(&module(r"d:\a01\_work\x\obj\memcpy.obj", lib)), ModuleClass::Crt);
        assert_eq!(
            module_class(&module("x.obj", r"C:\VS\VC\Tools\MSVC\14.38\lib\x64\libcpmt.lib")),
            ModuleClass::Cxx
        );
        assert_eq!(
            module_class(&module("KERNEL32.dll", r"C:\Windows Kits\10\lib\um\x64\kernel32.lib")),
            ModuleClass::Import
        );
        assert_eq!(
            module_class(&module("a.obj", r"C:\VS\VC\Tools\MSVC\14.38\lib\x64\delayimp.lib")),
            ModuleClass::Crt
        );
        assert_eq!(
            module_class(&module("z.obj", r"C:\vcpkg\installed\lib\zlib.lib")),
            ModuleClass::OtherLibrary
        );
        assert_eq!(module_class(&module(r"C:\src\main.obj", r"C:\src\main.obj")), ModuleClass::Own);
        assert_eq!(module_class(&module("* Linker *", "")), ModuleClass::Linker);
        assert_eq!(module_class(&module("Import:KERNEL32.dll", "")), ModuleClass::Import);
    }

    #[test]
    fn toolsets() {
        let builds = vec!["19.38.33030".to_string(), "19.30.30795".to_string(), "14.0.1".to_string()];
        assert_eq!(toolsets_of(&builds), vec!["14.30", "14.38"]);
    }

    #[test]
    fn archives() {
        assert!(archive_symbols(b"").is_err());
        assert!(archive_symbols(b"!<arch>\n").is_err());
        // One symbol table member: 2 symbols.
        let mut table = Vec::new();
        table.extend_from_slice(&2u32.to_be_bytes());
        table.extend_from_slice(&[0; 8]);
        table.extend_from_slice(b"foo\0bar\0");
        let mut a = b"!<arch>\n".to_vec();
        a.extend_from_slice(format!("{:<16}{:<32}{:<10}`\n", "/", "", table.len()).as_bytes());
        a.extend_from_slice(&table);
        let s = archive_symbols(&a).unwrap();
        assert!(s.contains("foo") && s.contains("bar") && s.len() == 2);
        // Truncated tables and counts larger than the member are refused or cut, never a panic.
        for cut in 0..a.len() {
            let _ = archive_symbols(&a[..cut]);
        }
    }
}
